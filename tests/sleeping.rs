//! Checks that a page which was let go to save memory comes back as it was, and that forms are not
//! sent twice for it. All in one test, because a process can have only one Servo.

use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    DeviceIntPoint, DeviceIntRect, DeviceIntSize, JSValue, LoadStatus, Preferences,
    RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

/// Only so that it ends. Macs without a graphics card for OpenGL take long for the first pictures.
const TIMEOUT: Duration = Duration::from_secs(60);
/// As in src/tabs.rs.
const ASLEEP: &str = "about:blank#sanderling-asleep";

#[derive(Default)]
struct Page {
    title: RefCell<Option<String>>,
    is_painted: Cell<bool>,
}

impl WebViewDelegate for Page {
    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        self.title.replace(title);
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
        self.is_painted.set(true);
    }
}

type Requests = Arc<Mutex<Vec<String>>>;

fn serve(requests: Requests) -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            // Fails when the browser has closed the connection.
            let _ = answer(stream.unwrap(), &requests);
        }
    });
    Url::parse(&url).unwrap()
}

/// The title is the path. The page is green.
fn answer(mut stream: TcpStream, requests: &Requests) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
        if line.trim().is_empty() {
            break;
        }
    }
    reader.read_exact(&mut vec![0; length])?;
    let mut words = first.split(' ');
    let (method, path) = (
        words.next().unwrap_or_default(),
        words.next().unwrap_or_default(),
    );
    requests.lock().unwrap().push(format!("{method} {path}"));
    let page = format!(
        "<!DOCTYPE html><title>{path}</title><style>html {{ background: #00ff00 }}</style>\
         <form id=form method=post action=/sent><input name=a value=b></form>"
    );
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nCache-Control: no-store\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{page}",
        page.len()
    )
}

struct Browser {
    servo: Servo,
    page: Rc<Page>,
    webview: WebView,
    requests: Requests,
}

impl Browser {
    fn wait_until(&self, what: &str, is_done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !is_done() {
            assert!(Instant::now() < deadline, "{what}: {:?}", self.page.title);
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn wait_for(&self, title: &str) {
        self.wait_until(title, || self.page.title.borrow().as_deref() == Some(title));
    }

    fn wait_a_little(&self) {
        let end = Instant::now() + Duration::from_millis(500);
        self.wait_until("time", || Instant::now() > end);
    }

    fn run(&self, script: &str) -> JSValue {
        let answer = Rc::new(RefCell::new(None));
        let place = answer.clone();
        self.webview
            .evaluate_javascript(script, move |result| *place.borrow_mut() = Some(result));
        self.wait_until(script, || answer.borrow().is_some());
        let answer = answer.borrow_mut().take().unwrap();
        answer.unwrap()
    }

    fn count(&self, request: &str) -> usize {
        let requests = self.requests.lock().unwrap();
        requests.iter().filter(|other| *other == request).count()
    }

    fn sleep(&self) {
        self.webview.hide();
        self.webview.load(Url::parse(ASLEEP).unwrap());
        self.wait_until("asleep", || {
            self.webview.url().is_some_and(|url| url.as_str() == ASLEEP)
        });
        self.wait_a_little();
    }

    fn wake(&self) {
        self.webview.go_back(1);
        self.webview.show();
    }
}

#[test]
fn pages_come_back() {
    let requests = Requests::default();
    let site = serve(requests.clone());
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(200, 200)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            network_https_proxy_uri: String::new(),
            session_history_max_length: 2,
            ..Preferences::default()
        })
        .build();
    let page = Rc::new(Page::default());
    let webview = WebViewBuilder::new(&servo, context.clone())
        .delegate(page.clone())
        .url(site.join("start").unwrap())
        .build();
    let browser = Browser {
        servo,
        page,
        webview,
        requests,
    };
    browser.wait_for("/start");
    // The title can be here before the browser knows the page well enough to run scripts in it.
    browser.wait_until("loaded", || {
        browser.webview.load_status() == LoadStatus::Complete
    });
    browser.run("sessionStorage.setItem('kept', 'yes')");

    // Sleeping lets the page go, and waking loads it again, with its data.
    browser.sleep();
    browser.wake();
    browser.wait_until("loaded again", || browser.count("GET /start") == 2);
    browser.wait_until("the address", || {
        browser.webview.url().as_ref() == Some(&site.join("start").unwrap())
    });
    browser.wait_a_little();
    assert_eq!(
        browser.run("sessionStorage.getItem('kept')"),
        JSValue::String("yes".into())
    );

    // The pictures of a page are there again after they have been let go.
    let is_green = || {
        let area = DeviceIntRect::from_origin_and_size(
            DeviceIntPoint::zero(),
            DeviceIntSize::new(200, 200),
        );
        let picture = context.read_to_image(area).unwrap();
        picture.get_pixel(100, 100).0[..3] == [0, 255, 0]
    };
    browser.wait_until("green", is_green);
    browser.page.is_painted.set(false);
    browser.servo.release_memory();
    browser.wait_until("painted", || browser.page.is_painted.get());
    browser.wait_a_little();
    browser.webview.paint();
    assert!(is_green());

    // The answer to a form stays, because getting it again would send the form again.
    browser.run("form.submit()");
    browser.wait_for("/sent");
    browser.sleep();
    browser.wake();
    browser.wait_until("the answer", || {
        browser.webview.url().as_ref() == Some(&site.join("sent").unwrap())
    });
    browser.wait_a_little();
    assert_eq!(browser.count("POST /sent"), 1);
    assert_eq!(browser.count("GET /sent"), 0);

    // Only the last two pages stay in memory, and the ones before can still be gone back to.
    for path in ["one", "two", "three", "four"] {
        browser.webview.load(site.join(path).unwrap());
        browser.wait_for(&format!("/{path}"));
        browser.wait_a_little();
    }
    for path in ["three", "two", "one"] {
        browser.webview.go_back(1);
        browser.wait_until(path, || {
            browser.webview.url().as_ref() == Some(&site.join(path).unwrap())
        });
        browser.wait_a_little();
    }
    assert_eq!(browser.count("GET /three"), 1);
    assert_eq!(browser.count("GET /two"), 1);
    assert_eq!(browser.count("GET /one"), 2);
}
