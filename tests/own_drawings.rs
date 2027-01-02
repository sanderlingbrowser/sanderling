//! A page process may only draw its own pages and change its own pictures and fonts, see
//! `check_paint_message` in `engine/servo-constellation/gateway.rs`. This checks that nothing which
//! pages do is taken for more than that, also when frames move between processes.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use image::{ImageFormat, Rgb, RgbImage};
use servo::{
    DeviceIntRect, DeviceIntSize, Opts, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(40);
const FONT: &[u8] = include_bytes!("../engine/fontsan/tests/data/FiraSans-Regular.ttf");

/// Eight boxes in a row. `OTHER` is another site.
const PAGE: &str = r#"<!DOCTYPE html><style>
    @font-face { font-family: own; src: url(/font) }
    body { margin: 0; background: white; width: 400px }
    body > * { float: left; width: 50px; height: 50px; border: 0; overflow: hidden }
    #text { font: 90px/50px own; text-indent: -20px }
    #moved div { height: 50px } #moved :last-child { background: rgb(0, 128, 128) }
    </style><body>
    <img src="/picture/255,0,0">
    <canvas id=drawn width=50 height=50></canvas>
    <canvas id=worker width=50 height=50></canvas>
    <canvas id=given width=50 height=50></canvas>
    <div id=text>MMM</div>
    <iframe id=same src="/frame/255,255,0"></iframe>
    <iframe id=other src="OTHER/frame/255,0,255"></iframe>
    <div id=moved><div></div><div></div></div>
    <script>
    const draw = (canvas, color) => {
        const context = canvas.getContext("2d");
        context.fillStyle = `rgb(${color})`;
        context.fillRect(0, 0, 50, 50);
    };
    requestAnimationFrame(() => draw(drawn, "0,255,0"));
    const script = `onmessage = ({ data }) => {
        const draw = ${draw};
        draw(data, "0,0,255");
    }`;
    const thread = new Worker(URL.createObjectURL(new Blob([script])));
    const first = worker.transferControlToOffscreen();
    thread.postMessage(first, [first]);
    onload = () => {
        moved.scrollTop = 50;
        const second = given.transferControlToOffscreen();
        other.contentWindow.postMessage(second, "*", [second]);
    };
    </script>"#;
const FRAME: &str = r#"<!DOCTYPE html><body style="margin: 0">
    <img src="/picture/COLOR" width=50 height=50 style="display: block">
    <script>
    onmessage = ({ data }) => {
        const context = data.getContext("2d");
        context.fillStyle = "rgb(0, 255, 255)";
        context.fillRect(0, 0, 50, 50);
    };
    </script>"#;

const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const CYAN: [u8; 3] = [0, 255, 255];
const BLACK: [u8; 3] = [0, 0, 0];
const YELLOW: [u8; 3] = [255, 255, 0];
const PINK: [u8; 3] = [255, 0, 255];
const TEAL: [u8; 3] = [0, 128, 128];

static REFUSED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Keeps what the browser says when it refuses a message.
struct Refusals;

impl log::Log for Refusals {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Warn
    }

    fn log(&self, record: &log::Record) {
        let message = record.args().to_string();
        if message.contains("may not ask for this") || message.starts_with("A process has ") {
            REFUSED.lock().unwrap().push(message);
        }
    }

    fn flush(&self) {}
}

fn answer(mut stream: TcpStream, port: u16) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let request = lines.next().transpose()?.unwrap_or_default();
    while lines.next().transpose()?.is_some_and(|line| !line.is_empty()) {}
    let path = request.split(' ').nth(1).unwrap_or_default();
    let (kind, body) = if let Some(color) = path.strip_prefix("/picture/") {
        let color: Vec<u8> = color.split(',').map(|part| part.parse().unwrap()).collect();
        let picture = RgbImage::from_pixel(50, 50, Rgb(color.try_into().unwrap()));
        let mut file = std::io::Cursor::new(Vec::new());
        picture.write_to(&mut file, ImageFormat::Png).unwrap();
        ("image/png", file.into_inner())
    } else if let Some(color) = path.strip_prefix("/frame/") {
        ("text/html", FRAME.replace("COLOR", color).into_bytes())
    } else if path == "/font" {
        ("font/ttf", FONT.to_vec())
    } else {
        let other = format!("http://127.0.0.2:{port}");
        ("text/html", PAGE.replace("OTHER", &other).into_bytes())
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)
}

fn serve() -> u16 {
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || answer(stream, port));
        }
    });
    port
}

#[derive(Default)]
struct Page(RefCell<Vec<String>>);

impl WebViewDelegate for Page {
    fn show_console_message(&self, _: WebView, _: servo::ConsoleLogLevel, message: String) {
        self.0.borrow_mut().push(message);
    }
}

fn expect(
    servo: &Servo,
    context: &SoftwareRenderingContext,
    (view, page): (&WebView, &Page),
    colors: [[u8; 3]; 8],
    what: &str,
) {
    // All of it, as a part would be counted from below.
    let area = DeviceIntRect::from_size(DeviceIntSize::new(400, 300));
    let deadline = Instant::now() + TIMEOUT;
    loop {
        servo.spin_event_loop();
        view.paint();
        let image = context.read_to_image(area).unwrap();
        let mut found = [[0; 3]; 8];
        for (number, color) in (0..).zip(&mut found) {
            let [red, green, blue, _] = image.get_pixel(50 * number + 25, 25).0;
            *color = [red, green, blue];
        }
        // Of the text, any part will do.
        let is_text = |x: u32, y: u32| image.get_pixel(200 + x, y).0[..3] == BLACK;
        found[4] = if (0..50).any(|x| (0..50).any(|y| is_text(x, y))) { BLACK } else { [255; 3] };
        if found == colors {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{what}: {found:?}, not {colors:?}\nrefused: {:?}\nconsole: {:?}",
            REFUSED.lock().unwrap(),
            page.0.borrow(),
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn pages_draw_all_that_is_theirs() {
    log::set_logger(&Refusals).unwrap();
    log::set_max_level(log::LevelFilter::Warn);
    // SAFETY: no other thread is running yet that reads it.
    unsafe {
        std::env::set_var("SANDERLING_CONTENT_PROGRAM", env!("CARGO_BIN_EXE_sanderling"));
    }
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(400, 300)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .opts(Opts { hard_fail: false, multiprocess: true, ..Opts::default() })
        .build();
    let port = serve();
    let page = Rc::new(Page::default());
    let view = WebViewBuilder::new(&servo, context.clone())
        .delegate(page.clone())
        .url(Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap())
        .build();
    let mut colors = [RED, GREEN, BLUE, CYAN, BLACK, YELLOW, PINK, TEAL];
    expect(&servo, &context, (&view, &page), colors, "the page");

    // Each frame goes to the process of the other, and back again.
    let load = |frame: &str, host: &str, [red, green, blue]: [u8; 3]| {
        let url = format!("http://{host}:{port}/frame/{red},{green},{blue}");
        view.evaluate_javascript(format!("document.getElementById('{frame}').src = '{url}'"), |_| ());
    };
    for (same, other, [first, second]) in
        [("127.0.0.2", "127.0.0.1", [GREEN, RED]), ("127.0.0.1", "127.0.0.2", [PINK, YELLOW])]
    {
        load("same", same, first);
        load("other", other, second);
        (colors[5], colors[6]) = (first, second);
        expect(&servo, &context, (&view, &page), colors, "the frames have moved");
    }

    // A frame that is new, and one that is gone.
    view.evaluate_javascript("same.remove(); document.body.insertBefore(document.createElement('iframe'), other).src = '/frame/0,0,255'", |_| ());
    colors[5] = BLUE;
    expect(&servo, &context, (&view, &page), colors, "another frame");

    // Another page of the site, and the one before.
    view.load(Url::parse(&format!("http://127.0.0.1:{port}/again")).unwrap());
    expect(
        &servo,
        &context,
        (&view, &page),
        [RED, GREEN, BLUE, CYAN, BLACK, YELLOW, PINK, TEAL],
        "the next page",
    );
    view.go_back(1);
    expect(&servo, &context, (&view, &page), colors, "the page before");
    drop(view);
    let end = Instant::now() + Duration::from_secs(1);
    while Instant::now() < end {
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(5));
    }
    assert!(REFUSED.lock().unwrap().is_empty(), "{:?}", REFUSED.lock().unwrap());
}
