//! Checks Global Privacy Control: which requests say `Sec-GPC: 1`, and that scripts always see the
//! same. All in one test, because a process can have only one Servo.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    CreateNewWebViewRequest, JSValue, LoadStatus, Preferences, RenderingContext, Servo,
    ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

/// Answers messages with what it sees, and asks for the address in them.
const WORKER: &str = "onmessage = event => { fetch(event.data); \
    (event.source ?? self).postMessage(String(navigator.globalPrivacyControl)); }";

/// What a server was asked for, and what the header said, if it was there.
#[derive(Clone, Debug)]
struct Request {
    path: String,
    signal: Option<String>,
}

type Requests = Arc<Mutex<Vec<Request>>>;

/// `/to/ADDRESS` redirects, `/worker...` is a script, and everything else is an empty page.
fn answer(mut stream: TcpStream, requests: &Requests) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    let path = first.split(' ').nth(1).unwrap_or_default().to_owned();
    let mut signal = None;
    for line in lines {
        let line = line?;
        let Some((name, value)) = line.split_once(": ") else {
            break;
        };
        if name.eq_ignore_ascii_case("sec-gpc") {
            signal = Some(value.to_owned());
        }
    }
    requests.lock().unwrap().push(Request {
        path: path.clone(),
        signal,
    });
    let (status, kind, body) = if let Some(address) = path.strip_prefix("/to/") {
        (format!("302 Found\r\nLocation: {address}"), "text/html", "")
    } else if path.starts_with("/worker") {
        ("200 OK".to_owned(), "text/javascript", WORKER)
    } else {
        ("200 OK".to_owned(), "text/html", "<!DOCTYPE html>")
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nConnection: close\r\nCache-Control: no-store\r\n\
            Content-Type: {kind}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

#[derive(Default)]
struct Page {
    context: RefCell<Option<Rc<dyn RenderingContext>>>,
    windows: RefCell<Vec<WebView>>,
}

impl WebViewDelegate for Page {
    fn request_create_new(&self, parent: WebView, request: CreateNewWebViewRequest) {
        let context = self.context.borrow().clone().unwrap();
        let window = request.builder(context).delegate(parent.delegate()).build();
        self.windows.borrow_mut().push(window);
    }

    fn notify_closed(&self, window: WebView) {
        self.windows.borrow_mut().retain(|other| *other != window);
    }
}

struct Browser {
    servo: Servo,
    page: Rc<Page>,
    context: Rc<dyn RenderingContext>,
    requests: Requests,
}

impl Browser {
    fn wait_until(&self, what: &str, is_done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !is_done() {
            assert!(
                Instant::now() < deadline,
                "waiting for {what}: {:#?}",
                self.requests.lock().unwrap()
            );
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn open(&self, address: &str) -> WebView {
        let view = WebViewBuilder::new(&self.servo, self.context.clone())
            .delegate(self.page.clone())
            .url(Url::parse(address).unwrap())
            .build();
        self.wait_until(address, || view.load_status() == LoadStatus::Complete);
        view
    }

    fn run(&self, view: &WebView, script: &str) -> JSValue {
        let result = Rc::new(RefCell::new(None));
        let setter = result.clone();
        view.evaluate_javascript(script, move |value| *setter.borrow_mut() = Some(value));
        self.wait_until(script, || result.borrow().is_some());
        let result = result.take().unwrap();
        result.unwrap_or_else(|error| panic!("{script}: {error:?}"))
    }

    /// Runs the script until it gives this text.
    fn wait_for(&self, view: &WebView, script: &str, text: &str) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let value = self.run(view, script);
            if value == JSValue::String(text.to_owned()) {
                return;
            }
            assert!(Instant::now() < deadline, "{script}: {value:?}, not {text}");
        }
    }

    /// The first request for the path. Each path is used once.
    fn request(&self, path: &str) -> Request {
        let find = || {
            let requests = self.requests.lock().unwrap();
            requests
                .iter()
                .find(|request| request.path == path)
                .cloned()
        };
        self.wait_until(path, || find().is_some());
        find().unwrap()
    }
}

const SEEN: &str = "String(navigator.globalPrivacyControl)";

#[test]
fn sites_hear_of_the_choice() {
    // The two names are different sites, and both count as secure.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let shop = format!("http://127.0.0.1:{port}");
    let bank = format!("http://localhost:{port}");
    let requests = Requests::default();
    let log = requests.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let log = log.clone();
            thread::spawn(move || answer(stream.unwrap(), &log));
        }
    });
    let context: Rc<dyn RenderingContext> =
        Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap());
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            dom_serviceworker_enabled: true,
            ..Preferences::default()
        })
        .build();
    let page = Rc::new(Page::default());
    *page.context.borrow_mut() = Some(context.clone());
    let browser = Browser {
        servo,
        page,
        context,
        requests,
    };
    let signal = |path: &str| browser.request(path).signal;
    let on = Some("1".to_owned());

    // Without the choice there is none, and a page cannot pretend.
    let open = browser.open(&format!("{shop}/before"));
    assert_eq!(signal("/before"), None);
    browser.wait_for(&open, SEEN, "false");
    browser.run(
        &open,
        "void fetch('/forged', { headers: { 'Sec-GPC': '1' } })",
    );
    assert_eq!(signal("/forged"), None);

    // A page that is open stays as it is, with its frames, until it is loaded again.
    browser.servo.turn_privacy_control(true);
    let frame = |view: &WebView, address: &str| {
        let script = format!(
            "window.frame = document.createElement('iframe'); frame.src = '{address}'; \
                document.documentElement.append(frame); undefined"
        );
        browser.run(view, &script);
    };
    browser.run(&open, "void fetch('/still')");
    assert_eq!(signal("/still"), None);
    frame(&open, &format!("{bank}/still-framed"));
    assert_eq!(signal("/still-framed"), None);
    browser.wait_for(&open, SEEN, "false");
    browser.run(&open, "void (location.href = '/to//after')");
    assert_eq!(signal("/to//after"), on);
    assert_eq!(signal("/after"), on);
    browser.wait_for(&open, &format!("location.pathname + {SEEN}"), "/aftertrue");

    // All kinds of requests, also to other sites.
    let view = browser.open(&format!("{shop}/first"));
    assert_eq!(signal("/first"), on);
    browser.wait_for(&view, SEEN, "true");
    browser.run(
        &view,
        &format!(
            "void fetch('/own');
            void fetch('{bank}/fetched', {{ mode: 'no-cors' }});
            navigator.sendBeacon('{bank}/beacon', 'left');
            new Image().src = '{bank}/image';
            void new WebSocket('{bank}/socket'.replace('http', 'ws'))"
        ),
    );
    for path in ["/own", "/fetched", "/beacon", "/image", "/socket"] {
        assert_eq!(signal(path), on, "{path}");
    }

    // Frames, from their first, empty page on, and windows.
    frame(&view, &format!("{shop}/framed"));
    browser.wait_for(
        &view,
        "String(frame.contentWindow.navigator.globalPrivacyControl)",
        "true",
    );
    assert_eq!(signal("/framed"), on);
    frame(&view, &format!("{bank}/framed-elsewhere"));
    assert_eq!(signal("/framed-elsewhere"), on);
    browser.run(
        &view,
        "window.other = window.open('about:blank'); undefined",
    );
    browser.wait_for(
        &view,
        "String(other.navigator.globalPrivacyControl)",
        "true",
    );
    browser.run(
        &view,
        &format!("other.location = '{shop}/window'; undefined"),
    );
    assert_eq!(signal("/window"), on);

    // Workers.
    browser.run(
        &view,
        "const worker = new Worker('/worker'); \
            worker.onmessage = event => window.said = event.data; \
            worker.postMessage('/from-worker'); undefined",
    );
    browser.wait_for(&view, "String(window.said)", "true");
    assert_eq!(signal("/worker"), on);
    assert_eq!(signal("/from-worker"), on);

    // A service worker, which outlives its pages, starts anew once the choice has changed.
    browser.run(
        &view,
        "const container = navigator.serviceWorker; \
            container.onmessage = event => window.heard = event.data; \
            container.startMessages(); \
            const ask = path => { window.heard = ''; \
                container.ready.then(({ active }) => active.postMessage(path)); }; \
            void container.register('/worker-of-site')",
    );
    browser.run(&view, "ask('/from-service-worker')");
    browser.wait_for(&view, "String(window.heard)", "true");
    assert_eq!(signal("/worker-of-site"), on);
    assert_eq!(signal("/from-service-worker"), on);
    // It may be busy for a moment after it has answered.
    thread::sleep(Duration::from_millis(500));
    browser.run(&view, "1");
    browser.servo.turn_privacy_control(false);
    browser.run(&view, "ask('/from-service-worker-later')");
    browser.wait_for(&view, "String(window.heard)", "false");
    assert_eq!(signal("/from-service-worker-later"), None);

    // The page itself is as before, and the next one is not.
    browser.run(&view, "void fetch('/as-before')");
    assert_eq!(signal("/as-before"), on);
    browser.wait_for(&view, SEEN, "true");
    let view = browser.open(&format!("{shop}/last"));
    assert_eq!(signal("/last"), None);
    browser.wait_for(&view, SEEN, "false");
}
