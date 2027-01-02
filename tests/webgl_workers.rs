//! Workers draw with WebGL into canvases of their page, as Zoom does with the pictures of a call.
#![cfg(feature = "webgl")]

use std::cell::RefCell;
use std::rc::Rc;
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

const PAGE: &str = include_str!("pages/webgl_workers.html");

#[test]
fn workers_draw_with_webgl() {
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
    let view = WebViewBuilder::new(&servo, context.clone())
        .url(url)
        .build();
    let mut state = String::new();
    wait_until(&servo, "what the worker says", || {
        view.paint();
        state = text(&servo, &view, "state ?? ''");
        !state.is_empty()
    });
    assert_eq!(
        state,
        "WebGLRenderingContext,corner,true,true,WebGL2RenderingContext,corner,true,true 0,0,255,255 0,0"
    );

    // The page does nothing any more, and still the last pictures have to come.
    let whole = servo::DeviceIntRect::from_size(servo::DeviceIntSize::new(60, 80));
    let wanted = [[255, 0, 0, 255], [255, 0, 255, 255], [0, 255, 0, 255], [255, 0, 255, 255]];
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        view.paint();
        servo.spin_event_loop();
        let picture = context.read_to_image(whole).unwrap();
        let seen = [(10, 20), (50, 20), (10, 60), (50, 60)].map(|(x, y)| picture.get_pixel(x, y).0);
        if seen == wanted {
            break;
        }
        assert!(Instant::now() < deadline, "the page shows {seen:?}");
        thread::sleep(Duration::from_millis(5));
    }
}
