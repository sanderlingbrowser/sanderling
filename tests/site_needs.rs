//! Checks what the most visited sites need and what was missing (see tools/sites). In a file of its
//! own, because a process can have only one Servo.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Code, DevicePoint, InputEvent, JSValue, Key, KeyState, KeyboardEvent, Location, Modifiers,
    Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewDelegate, WheelDelta, WheelEvent, WheelMode,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(90);
const PAGE: &str = include_str!("site_needs.html");

struct Page;

impl WebViewDelegate for Page {
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
}

/// Starts a server for the page, or for scripts of another address if `other` is none.
fn serve(other: Option<Url>) -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let page = other.map(|other| PAGE.replace("OTHER", other.as_str().trim_end_matches('/')));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let page = page.clone();
            thread::spawn(move || answer(stream.unwrap(), page));
        }
    });
    Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap()
}

fn answer(mut stream: TcpStream, page: Option<String>) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let request = lines.next().unwrap_or(Ok(String::new()))?;
    let mut allowed = String::new();
    loop {
        let line = lines.next().unwrap_or(Ok(String::new()))?;
        if line.is_empty() {
            break;
        }
        if let Some((name, origin)) = line.split_once(": ")
            && name.eq_ignore_ascii_case("origin")
        {
            // Without `Vary`, like the servers that this is about.
            allowed = format!("Access-Control-Allow-Origin: {origin}\r\n");
        }
    }
    let path = request.split(' ').nth(1).unwrap_or_default();
    if path == "/silent" {
        thread::sleep(Duration::from_secs(60));
        return Ok(());
    }
    if path == "/empty" {
        return write!(
            stream,
            "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n"
        );
    }
    let (kind, body) = match page {
        Some(page) => ("text/html", page),
        None => {
            let name = path.trim_start_matches('/').trim_end_matches(".js");
            ("text/javascript", format!("loaded.push({name:?});"))
        }
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nCache-Control: max-age=600\r\n{allowed}Content-Type: {kind}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

fn evaluate(servo: &Servo, webview: &WebView, script: &str) -> JSValue {
    let result = Rc::new(RefCell::new(None));
    let slot = result.clone();
    webview.evaluate_javascript(script, move |value| *slot.borrow_mut() = Some(value));
    while result.borrow().is_none() {
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
    let value = result.borrow_mut().take().unwrap();
    value.unwrap_or(JSValue::Undefined)
}

#[test]
fn sites_find_what_they_need() {
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(800, 600)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            dom_fontface_enabled: true,
            network_http_proxy_uri: String::new(),
            network_https_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .build();
    let webview = WebViewBuilder::new(&servo, context)
        .delegate(Rc::new(Page))
        .url(serve(Some(serve(None))))
        .build();
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let result = evaluate(
            &servo,
            &webview,
            "typeof window.result === 'string' ? window.result : ''",
        );
        if result != JSValue::String(String::new()) && result != JSValue::Undefined {
            assert_eq!(result, JSValue::String("ok".into()));
            break;
        }
        if Instant::now() > deadline {
            let state = "`${document.readyState}, ${loaded}, ${missing}`";
            panic!(
                "the page did not finish: {:?}",
                evaluate(&servo, &webview, state)
            );
        }
        thread::sleep(Duration::from_millis(20));
    }
    for letter in ["b", "i", "r", "d", "s"] {
        for state in [KeyState::Down, KeyState::Up] {
            webview.notify_input_event(InputEvent::Keyboard(KeyboardEvent::new_without_event(
                state,
                Key::Character(letter.into()),
                Code::Unidentified,
                Location::Standard,
                Modifiers::empty(),
                false,
                false,
            )));
        }
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut typed = JSValue::Undefined;
    while typed != JSValue::String("birds".into()) && Instant::now() < deadline {
        typed = evaluate(&servo, &webview, "document.getElementById('field').value");
    }
    assert_eq!(typed, JSValue::String("birds".into()));

    let down = WheelDelta {
        x: 0.,
        y: -200.,
        z: 0.,
        mode: WheelMode::DeltaPixel,
    };
    let point = DevicePoint::new(400., 500.).into();
    webview.notify_input_event(InputEvent::Wheel(WheelEvent::new(
        down,
        point,
        Default::default(),
    )));
    let deadline = Instant::now() + Duration::from_secs(5);
    while evaluate(&servo, &webview, "scrollY > 0") != JSValue::Boolean(true) {
        assert!(Instant::now() < deadline, "the page did not scroll");
        thread::sleep(Duration::from_millis(20));
    }
}
