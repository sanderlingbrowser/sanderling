//! Streams of canvases, of oscillators and of films: shown, heard, recorded and photographed. All
//! in one test, because a process can have only one Servo.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    DeviceIntPoint, DeviceIntRect, DeviceIntSize, DevicePoint, InputEvent, JSValue, MouseButton,
    MouseButtonAction, MouseButtonEvent, Preferences, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(40);
const SIZE: u32 = 400;

fn serve() -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            thread::spawn(move || answer(stream.unwrap()));
        }
    });
    Url::parse(&url).unwrap()
}

/// Fails when the browser has closed the connection.
fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    let mut start = 0;
    let mut is_part = false;
    while let Some(line) = lines.next() {
        let line = line?.to_ascii_lowercase();
        if line.is_empty() {
            break;
        }
        if let Some(range) = line.strip_prefix("range: bytes=") {
            is_part = true;
            start = range.split('-').next().and_then(|start| start.parse().ok()).unwrap_or(0);
        }
    }
    let (kind, body): (_, &[u8]) = match first.split(' ').nth(1) {
        Some("/") => ("text/html", include_bytes!("pages/live_streams.html")),
        Some("/index-first.mp4") => {
            ("video/mp4", include_bytes!("../media/tests/files/index-first.mp4"))
        },
        _ => {
            let answer = "HTTP/1.1 404 No\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
            return stream.write_all(answer.as_bytes());
        },
    };
    let from = start.min(body.len());
    let (status, range) = match is_part {
        true => (
            "206 Partial Content",
            format!("Content-Range: bytes {from}-{}/{}\r\n", body.len() - 1, body.len()),
        ),
        false => ("200 OK", String::new()),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: {kind}\r\n{range}\
         Content-Length: {}\r\n\r\n",
        body.len() - from
    )?;
    stream.write_all(&body[from..])
}

struct Page;

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
}

struct Browser {
    servo: Servo,
    webview: WebView,
    context: Rc<SoftwareRenderingContext>,
}

impl Browser {
    fn title(&self) -> String {
        self.webview.page_title().unwrap_or_default()
    }

    fn turn(&self) {
        self.servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }

    fn wait(&self, is_it: impl Fn(&str) -> bool) -> String {
        let start = Instant::now();
        loop {
            let title = self.title();
            if is_it(&title) {
                return title;
            }
            assert!(start.elapsed() < TIMEOUT, "the title stays {title}");
            self.turn();
        }
    }

    fn run(&self, test: &str) {
        println!("{test}");
        let script = format!("document.title = 'running'; run('{test}')");
        self.webview.evaluate_javascript(script, |_| {});
        let title = self.wait(|title| title.starts_with("passed") || title.starts_with("failed"));
        assert_eq!(title, "passed", "{test}");
        self.webview.evaluate_javascript("document.title = 'streams'", |_| {});
        self.wait(|title| title == "streams");
    }

    /// Sound takes one. The first may come before the page is drawn, and hit nothing.
    fn click(&self) {
        let start = Instant::now();
        while self.title() != "clicked" {
            assert!(start.elapsed() < TIMEOUT, "no click arrives");
            for action in [MouseButtonAction::Down, MouseButtonAction::Up] {
                let point = DevicePoint::new(300.0, 300.0).into();
                let event = MouseButtonEvent::new(action, MouseButton::Primary, point);
                self.webview.notify_input_event(InputEvent::MouseButton(event));
            }
            let end = Instant::now() + Duration::from_millis(200);
            while Instant::now() < end {
                self.turn();
            }
        }
    }

    fn check_screen(&self) {
        let size = SIZE as i32;
        let area = DeviceIntRect::from_origin_and_size(
            DeviceIntPoint::zero(),
            DeviceIntSize::new(size, size),
        );
        let image = self.context.read_to_image(area).unwrap();
        for (x, expected) in [(80, [255, 0, 0]), (240, [0, 0, 255])] {
            let color = image.get_pixel(x, 90);
            assert!(
                (0..3).all(|part| color[part].abs_diff(expected[part]) <= 16),
                "{color:?} instead of {expected:?} at {x}"
            );
        }
    }

    /// Writes the recording to this path, for a look with other programs.
    fn keep_recording(&self, path: &str) {
        let answer = Rc::new(RefCell::new(None));
        let result = answer.clone();
        self.webview.evaluate_javascript("window.recorded", move |value| {
            *result.borrow_mut() = Some(value);
        });
        while answer.borrow().is_none() {
            self.turn();
        }
        let Some(Ok(JSValue::String(text))) = answer.take() else {
            panic!("no recording");
        };
        let byte = |at| u8::from_str_radix(&text[at..at + 2], 16).unwrap();
        let bytes: Vec<u8> = (0..text.len()).step_by(2).map(byte).collect();
        std::fs::write(path, bytes).unwrap();
    }
}

#[test]
fn streams_live() {
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(SIZE, SIZE)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .preferences(Preferences { dom_webrtc_enabled: true, ..Preferences::default() })
        .build();
    let webview = WebViewBuilder::new(&servo, context.clone())
        .delegate(Rc::new(Page))
        .url(serve())
        .build();
    let browser = Browser { servo, webview, context };
    browser.wait(|title| title == "streams");
    let has_h264 = sanderling_media::Type::parse("video/mp4; codecs=avc1.64001e").can_append();
    let only = std::env::var("SANDERLING_STREAMS_ONLY").ok();
    let run = |test: &str| {
        let is_wanted = only.as_ref().is_none_or(|only| only == test);
        if is_wanted {
            browser.run(test);
        }
        is_wanted
    };
    run("canvasInVideo");
    run("emptyStream");
    run("onRequest");
    run("webgl");
    browser.click();
    run("sound");
    run("forgotten");
    if run("recorder")
        && let Ok(path) = std::env::var("SANDERLING_KEEP_RECORDING")
    {
        browser.keep_recording(&path);
    }
    run("imageCapture");
    if has_h264 {
        run("ofElement");
        run("frameCallbacks");
    }
    if run("onScreen") {
        browser.check_screen();
    }
}
