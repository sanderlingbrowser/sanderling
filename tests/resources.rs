//! Checks that a page fetches what it needs, once and in a good order, and nothing else. All in one
//! test, because a process can have only one Servo.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Preferences, Servo, ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder,
    WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

const PAGE: &str = r#"<!DOCTYPE html><title>page</title>
<link rel="icon" sizes="16x16" href="/icon-16.png">
<link rel="icon" sizes="32x32" href="/icon-32.png">
<link rel="icon" sizes="512x512" href="/icon-512.png">
<link rel="stylesheet" href="/style.css">
<script nomodule src="/for-old-browsers.js"></script>
<body>
<p>Text</p>
<img src="/first.png"><img src="/second.png"><img src="/third.png"><img src="/third.png">
<picture><source type="image/webp" srcset="/choice.webp"><img src="/choice.png"></picture>
<picture><source media="(max-width: 1px)" srcset="/phone.png"><img src="/computer.png"></picture>
<img srcset="/large.png 2000w, /small.png 500w" sizes="400px">
<div style="height: 5000px"></div>
<img id="lazy" loading="lazy" src="/lazy.png" width="10" height="10">
"#;

/// The first font is for the text. The others are for bold text, for other characters, and for a
/// class that no element has.
const STYLE: &str = r#"
@font-face { font-family: Used; src: url(/used.woff2); unicode-range: U+0-FF; }
@font-face { font-family: Used; src: url(/greek.woff2); unicode-range: U+370-3FF; }
@font-face { font-family: Used; src: url(/bold.woff2); font-weight: bold; }
@font-face { font-family: Unused; src: url(/unused.woff2); }
p { font-family: Used, sans-serif }
.unused { font-family: Unused }
"#;

/// One transparent pixel.
const IMAGE: &[u8] = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff!\xf9\x04\x01\0\0\0\0,\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;";

#[derive(Default)]
struct Page;
impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
}

/// What was asked for, and an entry ending in ` sent` once the stylesheet was sent.
type Log = Arc<Mutex<Vec<String>>>;

fn serve(log: Log) -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let log = log.clone();
            thread::spawn(move || answer(stream.unwrap(), &log));
        }
    });
    Url::parse(&url).unwrap()
}

/// Fails when the browser has closed the connection.
fn answer(mut stream: TcpStream, log: &Log) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    let Some(path) = first.split(' ').nth(1) else {
        return Ok(());
    };
    log.lock().unwrap().push(path.to_owned());
    let (kind, body) = match path {
        "/" => ("text/html", PAGE.as_bytes()),
        "/style.css" => {
            thread::sleep(Duration::from_millis(400));
            log.lock().unwrap().push(format!("{path} sent"));
            ("text/css", STYLE.as_bytes())
        }
        // Never arrives, so that the browser does not look for another one.
        _ if path.ends_with(".woff2") => {
            thread::sleep(2 * TIMEOUT);
            ("font/woff2", &b""[..])
        }
        _ => {
            thread::sleep(Duration::from_millis(100));
            ("image/gif", IMAGE)
        }
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)
}

fn run_for(servo: &Servo, time: Duration) {
    let end = Instant::now() + time;
    while Instant::now() < end {
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
}

fn wait_for(servo: &Servo, log: &Log, path: &str) {
    let deadline = Instant::now() + TIMEOUT;
    while !log.lock().unwrap().iter().any(|entry| entry == path) {
        assert!(Instant::now() < deadline, "{path}: {log:?}");
        run_for(servo, Duration::from_millis(5));
    }
}

#[test]
fn pages_fetch_what_they_need_once() {
    let log = Log::default();
    let site = serve(log.clone());
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(800, 600)).unwrap());
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            network_https_proxy_uri: String::new(),
            dom_intersection_observer_enabled: true,
            dom_fontface_enabled: true,
            ..Preferences::default()
        })
        .build();
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(Rc::new(Page))
        .url(site)
        .build();
    wait_for(&servo, &log, "/used.woff2");
    wait_for(&servo, &log, "/small.png");
    run_for(&servo, Duration::from_secs(1));

    let entries = log.lock().unwrap().clone();
    let mut sorted = entries.clone();
    sorted.sort();
    assert_eq!(
        sorted,
        [
            "/",
            "/choice.webp",
            "/computer.png",
            "/first.png",
            "/icon-32.png",
            "/second.png",
            "/small.png",
            "/style.css",
            "/style.css sent",
            "/third.png",
            "/used.woff2",
        ]
    );

    // All but the first two images wait for the stylesheet.
    let position = |path: &str| entries.iter().position(|entry| entry == path).unwrap();
    for image in ["/third.png", "/choice.webp", "/computer.png", "/small.png"] {
        assert!(position(image) > position("/style.css sent"), "{entries:?}");
    }

    // The rest is fetched once it is needed.
    webview.evaluate_javascript("lazy.scrollIntoView()", |_| {});
    wait_for(&servo, &log, "/lazy.png");
    webview.evaluate_javascript("document.querySelector('p').append('\u{3b1}')", |_| {});
    wait_for(&servo, &log, "/greek.woff2");
    webview.evaluate_javascript("document.fonts.load('bold 10px Used', 'a')", |_| {});
    wait_for(&servo, &log, "/bold.woff2");
    webview.evaluate_javascript("document.querySelector('p').className = 'unused'", |_| {});
    wait_for(&servo, &log, "/unused.woff2");
}
