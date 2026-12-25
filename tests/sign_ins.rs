//! Checks which cookies go where, and the ways in which sites sign people in with another site.
//! All in one test, because a process can have only one Servo.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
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

/// One of each kind. The last is for the tabs of the site that it is set in.
const COOKIES: [&str; 6] = [
    "default=1",
    "lax=1; SameSite=Lax",
    "strict=1; SameSite=Strict",
    "none=1; SameSite=None; Secure",
    "hidden=1; HttpOnly",
    "part=1; SameSite=None; Secure; Partitioned",
];

/// Sends its form to the address, as Apple does after a sign-in.
const SEND: &str = "<form method=post action='ADDRESS'><input name=code value=42></form>\
    <script>document.forms[0].submit()</script>";

/// The end of a sign-in in a window.
const DONE: &str = "<script>opener.postMessage('signed in', '*'); window.close()</script>";

/// What a server was asked for.
#[derive(Clone, Debug, Default)]
struct Request {
    host: String,
    path: String,
    /// The names, in alphabetical order.
    cookies: String,
    origin: String,
    body: String,
}

type Requests = Arc<Mutex<Vec<Request>>>;

/// Answers according to the path:
///
/// - `/set/...` sets the cookies.
/// - `/to/ADDRESS` sets a cookie and redirects.
/// - `/send/ADDRESS` sends a form there.
/// - `/frame/ADDRESS` shows it in a frame.
/// - `/done...` ends a sign-in in a window.
/// - Everything else is an empty page.
fn answer(mut stream: TcpStream, requests: &Requests) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
    let mut request = Request {
        path: path.clone(),
        ..Request::default()
    };
    let mut length = 0;
    loop {
        line.clear();
        reader.read_line(&mut line)?;
        let Some((name, value)) = line.trim().split_once(": ") else {
            break;
        };
        match name.to_ascii_lowercase().as_str() {
            "host" => request.host = value.split(':').next().unwrap().to_owned(),
            "origin" => request.origin = value.to_owned(),
            "cookie" => request.cookies = names(value),
            "content-length" => length = value.parse().unwrap(),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    request.body = String::from_utf8_lossy(&body).into_owned();
    requests.lock().unwrap().push(request);

    let mut status = "200 OK";
    let mut headers = String::new();
    let mut page = String::new();
    if path.starts_with("/set/") {
        for cookie in COOKIES {
            headers += &format!("Set-Cookie: {cookie}; Path=/\r\n");
        }
    } else if let Some(address) = path.strip_prefix("/to/") {
        status = "302 Found";
        headers = format!("Set-Cookie: session=1; Path=/\r\nLocation: {address}\r\n");
    } else if let Some(address) = path.strip_prefix("/send/") {
        page = SEND.replace("ADDRESS", address);
    } else if let Some(address) = path.strip_prefix("/frame/") {
        page = format!("<iframe src='{address}'></iframe>");
    } else if path.starts_with("/done") {
        page = DONE.to_owned();
    }
    write!(
        stream,
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: text/html\r\n{headers}Content-Length: {}\r\n\r\n<!DOCTYPE html>{page}",
        page.len() + "<!DOCTYPE html>".len()
    )
}

fn names(cookies: &str) -> String {
    let mut names: Vec<_> = cookies
        .split("; ")
        .map(|cookie| cookie.split('=').next().unwrap())
        .collect();
    names.sort_unstable();
    names.join(" ")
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
        result.take().unwrap().unwrap()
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
            requests.iter().find(|request| request.path == path).cloned()
        };
        self.wait_until(path, || find().is_some());
        find().unwrap()
    }
}

#[test]
fn cookies_and_sign_ins() {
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
            // Off in the browser so far, but it reaches the same cookies.
            dom_cookiestore_enabled: true,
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
    let cookies = |path: &str| browser.request(path).cookies;
    const NAMES: &str = "document.cookie.split('; ').map(c => c.split('=')[0]).sort().join(' ')";

    // On the site itself.
    let view = browser.open(&format!("{bank}/set/first"));
    browser.wait_for(&view, NAMES, "default lax none part strict");
    browser.run(&view, "void fetch('/own')");
    assert_eq!(cookies("/own"), "default hidden lax none part strict");
    // Dates as scripts write them. This one is over, so nothing is left.
    let left = browser.run(
        &view,
        "document.cookie = 'dated=1; expires=' + new Date(0); document.cookie.includes('dated')",
    );
    assert_eq!(left, JSValue::Boolean(false));
    // Each change shows at once, although a page keeps what it has read for a while.
    let seen = browser.run(
        &view,
        "const seen = () => document.cookie.includes('stored'); \
            [seen(), cookieStore.set('stored', '1') && seen(), \
                cookieStore.delete('stored') && seen()].join()",
    );
    assert_eq!(seen, JSValue::String("false,true,false".to_owned()));

    // What other sites ask for by themselves.
    let view = browser.open(&format!("{shop}/set/second"));
    browser.run(
        &view,
        &format!(
            "void fetch('{bank}/fetched', {{ credentials: 'include', mode: 'no-cors' }});
            new Image().src = '{bank}/image';
            void new WebSocket('{bank}/socket'.replace('http', 'ws'))"
        ),
    );
    assert_eq!(cookies("/fetched"), "none");
    assert_eq!(cookies("/image"), "none");
    let socket = browser.request("/socket");
    assert_eq!((socket.cookies, socket.origin), ("none".to_owned(), shop.clone()));

    // Frames get those that are for frames, and keep others for this site.
    browser.run(
        &view,
        &format!(
            "const frame = document.createElement('iframe'); frame.src = '{bank}/set/frame'; \
                document.documentElement.append(frame); undefined"
        ),
    );
    assert_eq!(cookies("/set/frame"), "none");
    let again = |path: &str| {
        browser.run(&view, &format!("frame.src = '{bank}{path}'; undefined"));
        cookies(path)
    };
    // Its own one of the two that are called "part".
    assert_eq!(again("/frame-again"), "none part");

    // A page and a frame with the same address, with another site in between. One script reads both.
    let view = browser.open(&format!("{shop}/frame/{bank}/frame/{shop}/inner"));
    browser.run(&view, "history.replaceState(null, '', '/inner')");
    browser.wait_for(
        &view,
        &format!(
            "[document, frames[0].frames[0].document].map(document => {{ return {NAMES} }}).join()"
        ),
        "default lax none part strict,none",
    );

    // Links carry all but the strict ones, forms only new ones.
    let view = browser.open(&format!("{shop}/start"));
    browser.run(&view, &format!("void (location.href = '{bank}/linked')"));
    assert_eq!(cookies("/linked"), "default hidden lax none part");
    let view = browser.open(&format!("{shop}/send/{bank}/form"));
    let form = browser.request("/form");
    assert_eq!(form.body, "code=42");
    assert_eq!(form.origin, shop);
    assert_eq!(form.cookies, "default hidden none part");
    drop(view);
    // From the address field.
    let _view = browser.open(&format!("{bank}/typed"));
    assert_eq!(cookies("/typed"), "default hidden lax none part strict");

    // A sign-in in a window: the shop opens the bank, which asks for the password, and goes back
    // to the shop, which tells its page.
    let view = browser.open(&format!("{shop}/sign-in"));
    browser.run(
        &view,
        &format!(
            "onmessage = event => window.said = event.origin + ' ' + event.data; \
                window.other = window.open('{bank}/send//to/{shop}/done', '', 'width=400'); \
                undefined"
        ),
    );
    assert_eq!(browser.request("/done").host, "127.0.0.1");
    browser.wait_for(&view, "String(window.said)", &format!("{shop} signed in"));
    browser.wait_for(&view, "String(window.other.closed)", "true");
    browser.wait_until("the window to close", || browser.page.windows.borrow().is_empty());
    let _view = browser.open(&format!("{bank}/signed-in"));
    assert!(cookies("/signed-in").contains("session"));

    // The shop sees when someone closes the window at the bank, and can close it itself.
    for path in ["/given-up", "/unwanted"] {
        browser.run(
            &view,
            &format!("window.other = window.open('{bank}{path}'); undefined"),
        );
        browser.request(path);
        let windows = &browser.page.windows;
        browser.wait_until("the page in the window", || {
            windows.borrow()[0].url().is_some_and(|url| url.path() == path)
                && windows.borrow()[0].load_status() == LoadStatus::Complete
        });
        assert_eq!(browser.run(&view, "other.closed"), JSValue::Boolean(false));
        if path == "/given-up" {
            windows.borrow_mut().clear();
        } else {
            browser.run(&view, "other.close()");
        }
        browser.wait_for(&view, &format!("String(other.closed) /* {path} */"), "true");
        browser.wait_until("no windows", || windows.borrow().is_empty());
    }

    // As Apple does it: the answer is a form from the other site, in a window.
    browser.run(
        &view,
        &format!(
            "window.said = ''; \
                window.other = window.open('{bank}/send/{shop}/done-form'); undefined"
        ),
    );
    let done = browser.request("/done-form");
    assert_eq!((done.origin, done.body.as_str()), (bank.clone(), "code=42"));
    assert_eq!(done.cookies, "default hidden none part");
    browser.wait_for(&view, "String(window.said)", &format!("{shop} signed in"));
}
