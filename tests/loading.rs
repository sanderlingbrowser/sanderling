//! Checks what a page shows and does while it loads. All in one test, because a process can have
//! only one Servo.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    DeviceIntPoint, DeviceIntRect, DeviceIntSize, JSValue, LoadStatus, Preferences, RenderingContext, Servo,
    ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

/// GitHub's Macs with Intel processors have no graphics card for OpenGL, and can need seconds to draw.
/// What a picture has to come before takes longer there, or nobody would see that it came in time.
const SLOWER: u64 = if cfg!(all(target_os = "macos", target_arch = "x86_64")) { 5 } else { 1 };

const TIMEOUT: Duration = Duration::from_secs(20 * SLOWER);

/// The server sends the rest of a page only when the test allows it.
const PAUSE: &str = "<!-- pause -->";

/// The browser looks at the first 1445 bytes before it does anything, so there have to be more.
fn slow_page() -> String {
    format!(
        "<!DOCTYPE html><body style='margin: 0'>
        <img src='/red.svg' width=100 height=100 style='display: block'>
        {}{PAUSE}<p>The rest</p>",
        "<p>Some text</p>".repeat(200)
    )
}

/// The image arrives while the first script runs, and has to show before the second one ends.
const BUSY_PAGE: &str = "<!DOCTYPE html><body style='margin: 0'>
<img src='/slow-red.bmp' width=100 height=100 style='display: block'>
<script>
    function wait(time) { const end = Date.now() + time; while (Date.now() < end); }
    wait(1000);
</script>
<script>wait(2000 * SLOWER); fetch('/scripts-done')</script>";

/// The image arrives during a layout that takes long, and twenty tasks wait already. It has to show
/// before these are done.
const QUEUE_PAGE: &str = "<!DOCTYPE html><body style='margin: 0'>
<img width=100 height=100 style='display: block'>
<div id=text></div>
<script>
    let left = 20;
    onmessage = () => {
        const end = Date.now() + 100 * SLOWER;
        while (Date.now() < end);
        if (!--left) fetch('/tasks-done');
    };
    setTimeout(() => {
        document.querySelector('img').src = '/red.bmp';
        text.innerHTML = '<p>Some text</p>'.repeat(20000);
        for (let i = 0; i < 20; i++) postMessage('', '*');
    }, 500);
</script>";

fn for_this_machine(page: &str) -> Vec<u8> {
    page.replace("SLOWER", &SLOWER.to_string()).into_bytes()
}

const RED: &[u8] = b"<svg xmlns='http://www.w3.org/2000/svg' width='100' height='100'>\
    <rect width='100' height='100' fill='red'/></svg>";

/// A bitmap of one red pixel. An SVG file would not do for the busy page, as it is drawn on another
/// thread once the layout knows its size.
fn red_pixel() -> Vec<u8> {
    let mut file = vec![0; 58];
    file[..2].copy_from_slice(b"BM");
    // The sizes of the file, its headers and the second header, then width, height, planes and
    // bits per pixel, and at the end the pixel in the order blue, green, red.
    for (position, value) in [
        (2, 58),
        (10, 54),
        (14, 40),
        (18, 1),
        (22, 1),
        (26, 1),
        (28, 24),
    ] {
        file[position] = value;
    }
    file[56] = 255;
    file
}

/// Long enough to be compiled on another thread.
fn long(script: &str) -> String {
    format!("{script}\n{}", "// Nothing to see here.\n".repeat(4000))
}

fn page_of_scripts() -> String {
    format!(
        "<!DOCTYPE html><body>
        <script>
            const log = [];
            onerror = (message, file, line) => log.push(`${{message}} in line ${{line}}`);
            onload = () => log.push('load');
            addEventListener('DOMContentLoaded', () => log.push('ready'));
        </script>
        <script>{}</script><script>log.push(!!document.querySelector('#written'))</script>
        <p></p>
        <script src='/long.js'></script><script>log.push('after the file')</script>
        <script>{}</script><script>log.push('after the error')</script>
        <img src='/red.svg' onload='log.push(`image ${{this.complete}} ${{this.naturalWidth}}`)'>",
        long(
            "log.push('long', document.querySelectorAll('p').length, document.currentScript.nextSibling);
            document.write('<i id=written></i>');"
        ),
        long("}} mistake"),
    )
}

#[derive(Default)]
struct Page;
impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
}

#[derive(Default)]
struct Site {
    asked: Vec<String>,
    may_go_on: bool,
}

type Shared = Arc<Mutex<Site>>;

fn serve(site: Shared) -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let site = site.clone();
            thread::spawn(move || answer(stream.unwrap(), &site));
        }
    });
    Url::parse(&url).unwrap()
}

/// Fails when the browser has closed the connection.
fn answer(mut stream: TcpStream, site: &Shared) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    let Some(path) = first.split(' ').nth(1) else {
        return Ok(());
    };
    site.lock().unwrap().asked.push(path.to_owned());
    let (kind, body) = match path {
        "/slow" => ("text/html", slow_page().into_bytes()),
        "/busy" => ("text/html", for_this_machine(BUSY_PAGE)),
        "/queue" => ("text/html", for_this_machine(QUEUE_PAGE)),
        "/scripts" => ("text/html", page_of_scripts().into_bytes()),
        "/long.js" => ("text/javascript", long("log.push('file')").into_bytes()),
        "/red.svg" => ("image/svg+xml", RED.to_vec()),
        "/red.bmp" => ("image/bmp", red_pixel()),
        "/slow-red.bmp" => {
            thread::sleep(Duration::from_millis(300));
            ("image/bmp", red_pixel())
        }
        _ => ("text/plain", vec![]),
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )?;
    let pause = body
        .windows(PAUSE.len())
        .position(|part| part == PAUSE.as_bytes());
    let (start, rest) = body.split_at(pause.unwrap_or(body.len()));
    stream.write_all(start)?;
    while !rest.is_empty() && !site.lock().unwrap().may_go_on {
        thread::sleep(Duration::from_millis(5));
    }
    stream.write_all(rest)
}

fn wait_until(servo: &Servo, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
}

fn evaluate(servo: &Servo, webview: &WebView, script: &str) -> Option<JSValue> {
    let result = Rc::new(RefCell::new(None));
    let sink = result.clone();
    webview.evaluate_javascript(script, move |value| *sink.borrow_mut() = Some(value));
    wait_until(servo, script, || result.borrow().is_some());
    result.take().unwrap().ok()
}

#[test]
fn pages_show_and_run_while_they_load() {
    let site = Shared::default();
    let url = serve(site.clone());
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(200, 200)).unwrap());
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            network_https_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .build();
    let open = |path: &str| {
        WebViewBuilder::new(&servo, context.clone())
            .delegate(Rc::new(Page))
            .url(url.join(path).unwrap())
            .build()
    };
    let is_red = || {
        // A smaller area would count from the bottom.
        let size = DeviceIntSize::new(200, 200);
        let area = DeviceIntRect::from_origin_and_size(DeviceIntPoint::zero(), size);
        let image = context.read_to_image(area).unwrap();
        image.get_pixel(50, 50).0 == [255, 0, 0, 255]
    };
    let has_asked = |path: &str| site.lock().unwrap().asked.iter().any(|asked| asked == path);

    // The start of a page shows although the rest does not arrive.
    let webview = open("/slow");
    wait_until(&servo, "the image of a page that is not complete", is_red);
    site.lock().unwrap().may_go_on = true;
    drop(webview);

    // An image that arrived while a script was busy shows before the next script is done.
    let webview = open("/busy");
    wait_until(&servo, "an empty page", || !is_red());
    wait_until(&servo, "the image between two scripts", is_red);
    assert!(!has_asked("/scripts-done"), "The image came late");
    drop(webview);

    // It also does not wait for all the tasks that came before it.
    let webview = open("/queue");
    wait_until(&servo, "an empty page", || !is_red());
    wait_until(&servo, "the image between two tasks", is_red);
    assert!(!has_asked("/tasks-done"), "The image waited for the tasks");
    drop(webview);

    // Long scripts compile on another thread. They still run in order, and nothing passes them.
    let webview = open("/scripts");
    wait_until(&servo, "the page", || {
        evaluate(&servo, &webview, "log.at(-1) === 'load'") == Some(JSValue::Boolean(true))
    });
    let Some(JSValue::String(log)) = evaluate(&servo, &webview, "log.join('\\n')") else {
        panic!("No log");
    };
    let mut log: Vec<_> = log.lines().collect();
    // This one comes at any time.
    let image = log
        .iter()
        .position(|entry| entry.starts_with("image"))
        .unwrap();
    assert_eq!(log.remove(image), "image true 100");
    assert_eq!(
        log,
        [
            "long",
            "0",
            "",
            "true",
            "file",
            "after the file",
            "Unexpected token in line 4013",
            "after the error",
            "ready",
            "load",
        ]
    );
    // A body that a script makes later does not make it look as if the page loaded again.
    let is_complete = || webview.load_status() == LoadStatus::Complete;
    wait_until(&servo, "the end of loading", is_complete);
    let script = "document.implementation.createHTMLDocument(''); \
        new DOMParser().parseFromString('<body>', 'text/html'); \
        document.body = document.createElement('body')";
    evaluate(&servo, &webview, script);
    evaluate(&servo, &webview, "1");
    assert!(is_complete());
}
