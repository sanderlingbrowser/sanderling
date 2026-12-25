//! Checks that going somewhere else works while a slow server has not answered yet. All in one
//! test, because a process can have only one Servo.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(10);

/// The title is the path. `slow` never gets an answer.
const LINKS: &str = r#"<a id="slow" href="/slow">a</a><a id="other" href="/other">b</a>"#;

#[derive(Default)]
struct Page {
    titles: RefCell<Vec<String>>,
}

impl WebViewDelegate for Page {
    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        self.titles.borrow_mut().extend(title);
    }
}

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

/// Fails when the browser has closed the connection, which is part of the test.
fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    let path = first.split(' ').nth(1).unwrap_or_default().to_owned();
    if path == "/slow" {
        thread::sleep(3 * TIMEOUT);
    }
    let page = format!("<!DOCTYPE html><title>{path}</title>{LINKS}");
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{page}",
        page.len()
    )
}

fn wait_for(servo: &Servo, page: &Page, title: &str) {
    let deadline = Instant::now() + TIMEOUT;
    while page.titles.borrow().last().is_none_or(|last| last != title) {
        assert!(Instant::now() < deadline, "{title}: {:?}", page.titles);
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
}

/// Long enough for a request to be on its way.
fn wait_a_little(servo: &Servo) {
    let end = Instant::now() + Duration::from_millis(300);
    while Instant::now() < end {
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn the_latest_navigation_wins() {
    let site = serve();
    let at = |path: &str| site.join(path).unwrap();
    let rendering_context =
        Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(500, 500)).unwrap());
    rendering_context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            network_https_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .build();
    let page = Rc::new(Page::default());
    let webview = WebViewBuilder::new(&servo, rendering_context)
        .delegate(page.clone())
        .url(at("start"))
        .build();

    // Links.
    wait_for(&servo, &page, "/start");
    webview.evaluate_javascript("slow.click()", |_| {});
    wait_a_little(&servo);
    webview.evaluate_javascript("other.click()", |_| {});
    wait_for(&servo, &page, "/other");

    // An address that is typed in.
    webview.evaluate_javascript("slow.click()", |_| {});
    wait_a_little(&servo);
    webview.load(at("typed"));
    wait_for(&servo, &page, "/typed");
    webview.load(at("slow"));
    wait_a_little(&servo);
    webview.load(at("again"));
    wait_for(&servo, &page, "/again");
    // The page can have said its title before the browser hears of the new address.
    let deadline = Instant::now() + TIMEOUT;
    while webview.url() != Some(at("again")) {
        assert!(Instant::now() < deadline, "{:?}", webview.url());
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
    assert!(webview.can_go_back());

    // Several at once: the last one counts.
    for path in ["one", "two", "three"] {
        webview.load(at(path));
    }
    wait_for(&servo, &page, "/three");
    wait_a_little(&servo);
    wait_for(&servo, &page, "/three");
}
