//! The screen stays on while a page that can be seen shows a film or a call, or asks for it.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    JSValue, Opts, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder,
};
use url::Url;
use winit::dpi::PhysicalSize;

fn wait_until(servo: &Servo, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(5));
    }
}

fn text(servo: &Servo, view: &WebView, script: &str) -> String {
    let answer = Rc::new(RefCell::new(None));
    let result = answer.clone();
    view.evaluate_javascript(script, move |value| *result.borrow_mut() = Some(value));
    wait_until(servo, script, || answer.borrow().is_some());
    match answer.take() {
        Some(Ok(JSValue::String(text))) => text,
        other => format!("{other:?}"),
    }
}

/// A canvas draws what the video shows, as if it came from a call.
const PAGE: &str = r#"<!doctype html><video muted></video><canvas width=20 height=20></canvas><script>
const video = document.querySelector("video"), canvas = document.querySelector("canvas");
const context = canvas.getContext("2d");
setInterval(() => { context.fillStyle = Date.now() % 2 ? "red" : "blue"; context.fillRect(0, 0, 20, 20); }, 30);
let lock, log = "";
const asked = async () => {
  lock = await navigator.wakeLock.request();
  lock.onrelease = () => log += "released ";
  log += `${lock.type} ${lock.released} `;
};
</script>"#;

static IS_KEPT: AtomicBool = AtomicBool::new(false);

#[test]
fn films_calls_and_locks_keep_the_screen_on() {
    let _ = servo::KEEP_SCREEN_ON.set(|is_kept| IS_KEPT.store(is_kept, Ordering::Relaxed));
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(60, 80)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .opts(Opts { hard_fail: false, ..Opts::default() })
        .preferences(sanderling::engine::preferences(true))
        .build();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        use std::io::{Read, Write};
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            _ = stream.read(&mut [0; 4096]);
            _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\n\
                 Content-Length: {}\r\n\r\n{PAGE}",
                PAGE.len()
            );
        }
    });
    let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let view = WebViewBuilder::new(&servo, context.clone()).url(url).build();
    let until = |what: &str, wanted: bool| {
        wait_until(&servo, what, || {
            view.paint();
            IS_KEPT.load(Ordering::Relaxed) == wanted
        });
    };
    let run = |script: &str| text(&servo, &view, script);
    wait_until(&servo, "the page", || run("typeof asked") == "function");
    assert!(!IS_KEPT.load(Ordering::Relaxed));

    run("video.srcObject = canvas.captureStream(); video.play(); ''");
    until("a call keeps it on", true);
    run("video.pause(); ''");
    until("a stopped call does not", false);

    run("asked(); ''");
    until("a lock keeps it on", true);
    run("lock.release(); ''");
    until("a released lock does not", false);
    run("asked(); ''");
    until("the next lock keeps it on", true);
    view.hide();
    until("a hidden page does not", false);
    view.show();
    assert_eq!(run("log"), "screen false released screen false released ");

    run("video.play(); ''");
    until("the call goes on", true);
    view.load(Url::parse("about:blank").unwrap());
    until("a page that is gone does not", false);
}
