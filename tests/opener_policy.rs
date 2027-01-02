//! Checks `Cross-Origin-Opener-Policy`: which windows still know of each other, that a page which
//! keeps away from others gets a process of its own, and that its server is asked only once. All in
//! one test, because a process can have only one Servo.

use std::cell::RefCell;
#[cfg(target_os = "linux")]
use std::fs;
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

/// Says in its title where it is, and what it knows of others.
const PAGE: &str = "<!DOCTYPE html><title>loading</title><script>
    let heard = '', w;
    onmessage = (event) => heard += event.data;
    opener?.postMessage('hello', '*');
    document.title = [location.hostname + location.pathname, opener ? 'opened' : 'alone',
        window.name || 'no name', 'REQUEST'].join(' ');
</script>";

type Requests = Arc<Mutex<Vec<String>>>;

/// Answers according to the address: `coop=` and `coep=` say what the page asks for, `to=` where it
/// leads.
fn answer(mut stream: TcpStream, requests: &Requests) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut words = line.split(' ').map(str::to_owned);
    let method = words.next().unwrap_or_default();
    let path = words.next().unwrap_or_default();
    let mut length = 0;
    loop {
        line.clear();
        reader.read_line(&mut line)?;
        let Some((name, value)) = line.trim().split_once(": ") else {
            break;
        };
        if name.eq_ignore_ascii_case("content-length") {
            length = value.parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let request = format!("{method} {}", String::from_utf8_lossy(&body));
    let request = request.trim();
    let base = Url::parse("http://host/").unwrap();
    let url = base.join(&path).unwrap();
    requests.lock().unwrap().push(url.path().to_owned());

    let mut status = "200 OK";
    let mut headers = String::new();
    for (name, value) in url.query_pairs() {
        match &*name {
            "coop" => headers += &format!("Cross-Origin-Opener-Policy: {value}\r\n"),
            "coep" => headers += &format!("Cross-Origin-Embedder-Policy: {value}\r\n"),
            "to" => {
                status = "302 Found";
                headers += &format!("Location: {value}\r\n");
            }
            _ => {}
        }
    }
    let page = PAGE.replace("REQUEST", request);
    write!(
        stream,
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: text/html\r\n{headers}Content-Length: {}\r\n\r\n{page}",
        page.len()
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
}

struct Browser {
    servo: Servo,
    page: Rc<Page>,
    context: Rc<dyn RenderingContext>,
    requests: Requests,
    port: u16,
}

impl Browser {
    fn wait_until(&self, what: &str, is_done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !is_done() {
            assert!(Instant::now() < deadline, "waiting for {what}");
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn at(&self, host: &str, rest: &str) -> String {
        format!("http://{host}:{}{rest}", self.port)
    }

    /// From the address bar.
    fn open(&self, host: &str, rest: &str) -> WebView {
        WebViewBuilder::new(&self.servo, self.context.clone())
            .delegate(self.page.clone())
            .url(Url::parse(&self.at(host, rest)).unwrap())
            .build()
    }

    fn run(&self, view: &WebView, script: &str) -> String {
        let answer = Rc::new(RefCell::new(None));
        let result = answer.clone();
        view.evaluate_javascript(script, move |value| *result.borrow_mut() = Some(value));
        self.wait_until(script, || answer.borrow().is_some());
        match answer.take().unwrap() {
            Ok(JSValue::String(text)) => text,
            other => format!("{other:?}"),
        }
    }

    /// Until the page is there. While one loads, going elsewhere would take its place in the history.
    fn wait_for(&self, view: &WebView, title: &str) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let now = view.page_title().unwrap_or_default();
            if now == title && view.load_status() == LoadStatus::Complete {
                break;
            }
            assert!(Instant::now() < deadline, "{title:?} expected, but {now:?}");
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
        // The page counts as loaded a moment later, once its load event is over.
        while self.run(view, "String(performance.getEntriesByType('navigation').length > 0)") != "true" {
            assert!(Instant::now() < deadline, "{title:?} does not finish");
        }
    }

    /// Has a page open a window, and returns both.
    fn opened(&self, opener: &str, window: &str) -> (WebView, WebView) {
        let view = self.open("127.0.0.1", opener);
        let path = opener.split('?').next().unwrap();
        self.wait_for(&view, &format!("127.0.0.1{path} alone no name GET"));
        self.run(&view, &format!("w = open('{window}', 'named'); ''"));
        self.wait_until("a window", || !self.page.windows.borrow().is_empty());
        let window = self.page.windows.borrow_mut().pop().unwrap();
        (view, window)
    }

    fn count(&self, path: &str) -> usize {
        let requests = self.requests.lock().unwrap();
        requests.iter().filter(|request| *request == path).count()
    }
}

/// There is also one that talks to servers.
#[cfg(target_os = "linux")]
fn is_for_pages(process: &str) -> bool {
    let arguments = fs::read(format!("/proc/{process}/cmdline")).unwrap_or_default();
    String::from_utf8_lossy(&arguments).contains("--content-process")
}

/// How many processes this one has started.
#[cfg(target_os = "linux")]
fn page_processes() -> usize {
    fs::read_dir("/proc/self/task")
        .unwrap()
        .filter_map(|thread| fs::read_to_string(thread.ok()?.path().join("children")).ok())
        .map(|children| children.split_whitespace().filter(|one| is_for_pages(one)).count())
        .sum()
}

#[test]
fn windows_keep_apart() {
    // SAFETY: no other thread is running yet that reads it.
    unsafe {
        std::env::set_var(
            "SANDERLING_CONTENT_PROGRAM",
            env!("CARGO_BIN_EXE_sanderling"),
        );
    }
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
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
        port,
    };

    going_to_a_page_that_keeps_apart(&browser);
    windows_that_know_each_other(&browser);
    windows_that_do_not(&browser);
}

fn going_to_a_page_that_keeps_apart(browser: &Browser) {
    // It stays in the process that was started for it.
    let view = browser.open("127.0.0.1", "/first?coop=same-origin");
    browser.wait_for(&view, "127.0.0.1/first alone no name GET");
    #[cfg(target_os = "linux")]
    assert_eq!(page_processes(), 1);
    assert_eq!(browser.count("/first"), 1);

    // From a page of the same site, whose process it must not share. The answer to a form comes
    // only once.
    browser.run(&view, "location = '/plain'; ''");
    browser.wait_for(&view, "127.0.0.1/plain alone no name GET");
    #[cfg(target_os = "linux")]
    assert_eq!(page_processes(), 2);
    let send = "document.body.innerHTML = `<form method=post \
        action='/form?coop=same-origin&coep=require-corp'><input name=a value=1></form>`; \
        document.forms[0].submit(); ''";
    browser.run(&view, send);
    browser.wait_for(&view, "127.0.0.1/form alone no name POST a=1");
    assert_eq!(browser.count("/form"), 1);
    #[cfg(target_os = "linux")]
    assert_eq!(page_processes(), 3);

    // The same policy, and the same origin.
    browser.run(
        &view,
        "location = '/next?coop=same-origin&coep=credentialless'; ''",
    );
    browser.wait_for(&view, "127.0.0.1/next alone no name GET");
    #[cfg(target_os = "linux")]
    assert_eq!(page_processes(), 3);
    assert_eq!(browser.run(&view, "String(history.length)"), "4");

    // Back over all of them, and forward again. They have been kept.
    for path in ["/form", "/plain", "/first", "/plain", "/form"] {
        let is_forward = browser.run(&view, "location.pathname") == "/first"
            || (path == "/form" && browser.run(&view, "location.pathname") == "/plain");
        if is_forward {
            view.go_forward(1);
        } else {
            view.go_back(1);
        }
        browser.wait_until(path, || view.url().is_some_and(|url| url.path() == path));
        browser.wait_until(path, || browser.run(&view, "location.pathname") == path);
        assert_eq!(browser.run(&view, "String(closed)"), "false");
    }
    for path in ["/first", "/plain", "/form", "/next"] {
        assert_eq!(browser.count(path), 1, "{path}");
    }

    // A site that cannot be reached does not change with whom the next page is.
    browser.run(&view, "location = 'http://127.0.0.1:1/'; ''");
    browser.wait_until("an error", || {
        view.url().is_some_and(|url| url.port() == Some(1))
    });
    view.load(Url::parse(&browser.at("127.0.0.1", "/after")).unwrap());
    browser.wait_for(&view, "127.0.0.1/after alone no name GET");
    assert_eq!(browser.count("/after"), 1);
}

fn windows_that_know_each_other(browser: &Browser) {
    for (opener, window) in [
        ("/a", "/b"),
        ("/a?coop=same-origin", "/b?coop=same-origin"),
        ("/a?coop=same-origin-allow-popups", "/b"),
        ("/a?coop=noopener-allow-popups", "/b"),
        ("/a?coop=unsafe-none", "/b?coop=wrong"),
        (
            "/a?coop=same-origin&coep=require-corp",
            "/b?coop=same-origin&coep=credentialless",
        ),
    ] {
        let (view, window) = browser.opened(opener, window);
        browser.wait_for(&window, "127.0.0.1/b opened named GET");
        browser.wait_until("a message", || browser.run(&view, "heard") == "hello");
        assert_eq!(browser.run(&view, "String(w.closed)"), "false", "{opener}");
    }
    // Another site. Going there, Servo forgets the name of a window.
    let other = browser.at("localhost", "/b");
    let (view, window) = browser.opened("/a?coop=same-origin-allow-popups", &other);
    browser.wait_for(&window, "localhost/b opened no name GET");
    browser.wait_until("a message", || browser.run(&view, "heard") == "hello");
    assert_eq!(browser.run(&view, "String(w.closed)"), "false");
}

fn windows_that_do_not(browser: &Browser) {
    let other = browser.at("localhost", "/b");
    let other_apart = browser.at("localhost", "/b?coop=same-origin");
    let over_another = browser.at("localhost", "/c?coop=same-origin&to=/b");
    let plain = browser.at("127.0.0.1", "/b");
    let over_two = browser.at("localhost", &format!("/c?coop=same-origin&to={plain}"));
    for (opener, window) in [
        ("/a", "/b?coop=same-origin"),
        ("/a", "/b?coop=same-origin-allow-popups"),
        ("/a", "/b?coop=noopener-allow-popups"),
        ("/a?coop=same-origin", "/b"),
        (
            "/a?coop=same-origin",
            "/b?coop=same-origin&coep=require-corp",
        ),
        ("/a?coop=same-origin", &other),
        ("/a?coop=same-origin", &other_apart),
        ("/a?coop=same-origin-allow-popups", &other_apart),
        // An address on the way counts too, also if it is of another site than where it leads.
        ("/a", "/c?coop=same-origin&to=/b"),
        ("/a", &over_another),
        ("/a", &over_two),
    ] {
        let host = match window.contains("localhost") && window != over_two {
            true => "localhost",
            false => "127.0.0.1",
        };
        let asked = browser.count("/b");
        let (view, window) = browser.opened(opener, window);
        browser.wait_for(&window, &format!("{host}/b alone no name GET"));
        assert_eq!(browser.count("/b"), asked + 1, "{opener}");
        browser.wait_until("the news", || {
            browser.run(&view, "String(w.closed)") == "true"
        });
        // Nothing gets through.
        let post = "w.postMessage('hello', '*'); w.close(); ''";
        browser.run(&view, post);
        assert_eq!(browser.run(&window, "heard"), "");
        assert_eq!(browser.run(&view, "heard"), "");
        // The name leads to a new window.
        browser.run(&view, "open('/d', 'named'); ''");
        browser.wait_until("a window", || !browser.page.windows.borrow().is_empty());
        browser.page.windows.borrow_mut().clear();
    }
}
