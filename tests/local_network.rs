//! Checks that a page from elsewhere cannot reach this computer, and that a local page can. No test
//! can come from the internet, so the page is a `data:` one, which counts as from elsewhere.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use sanderling::extensions::Extensions;
use servo::{
    Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

/// Tries everything with `SITE`, and then has the title "done".
const PAGE: &str = r#"<!DOCTYPE html><title>loading</title><body><script>
const attempt = (element, address) => new Promise(done => {
    element.onload = element.onerror = done;
    element.src = "SITE" + address;
    document.body.append(element);
});
addEventListener("load", async () => {
    await attempt(new Image(), "picture");
    await attempt(document.createElement("script"), "script");
    await fetch("SITE" + "fetch", { mode: "no-cors", method: "POST" }).catch(() => {});
    await new Promise(done => {
        const socket = new WebSocket("SITE".replace("http", "ws") + "socket");
        socket.onopen = socket.onerror = done;
    });
    document.body.append(Object.assign(document.createElement("iframe"), { src: "SITE" + "frame" }));
    setTimeout(() => document.title = "done", 1000);
});
</script>"#;

#[derive(Default)]
struct Page {
    title: RefCell<Option<String>>,
}

impl WebViewDelegate for Page {
    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        self.title.replace(title);
    }
}

type Paths = Arc<Mutex<Vec<String>>>;

fn answer(mut stream: TcpStream, site: &str, paths: &Paths) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    let path = first.split(' ').nth(1).unwrap_or_default().to_owned();
    let page = if path == "/page" { PAGE.replace("SITE", site) } else { String::new() };
    // The icon is asked for whenever the engine likes.
    if !path.is_empty() && path != "/favicon.ico" {
        paths.lock().unwrap().push(path);
    }
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n{page}",
        page.len()
    )
}

fn wait_until_done(servo: &Servo, page: &Page) {
    let deadline = Instant::now() + TIMEOUT;
    while page.title.borrow().as_deref() != Some("done") {
        assert!(Instant::now() < deadline, "{:?}", page.title);
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
    page.title.take();
}

#[test]
fn only_local_pages_reach_this_computer() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let site = format!("http://{}/", listener.local_addr().unwrap());
    let paths = Paths::default();
    thread::spawn({
        let (site, paths) = (site.clone(), paths.clone());
        move || {
            for stream in listener.incoming() {
                // Fails when the browser closes the connection early.
                let _ = answer(stream.unwrap(), &site, &paths);
            }
        }
    });

    let rendering_context =
        Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(500, 500)).unwrap());
    rendering_context.make_current().unwrap();
    let folder = std::env::temp_dir().join(format!("sanderling-local-{}", std::process::id()));
    let extensions = Extensions::new(folder, "en-US".to_owned());
    extensions.set_local_network(&[], &[]);
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            network_https_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .build();
    let page = Rc::new(Page::default());
    let mut elsewhere = Url::parse("data:text/html,").unwrap();
    elsewhere.set_path(&format!(
        "text/html,{}",
        percent_encoding::utf8_percent_encode(
            &PAGE.replace("SITE", &site),
            percent_encoding::NON_ALPHANUMERIC
        )
    ));
    let webview = WebViewBuilder::new(&servo, rendering_context)
        .delegate(page.clone())
        .url(elsewhere)
        .build();
    wait_until_done(&servo, &page);
    assert_eq!(*paths.lock().unwrap(), Vec::<String>::new());

    // It can still lead there as a whole page.
    webview.evaluate_javascript(format!("location = '{site}page'"), |_| {});
    wait_until_done(&servo, &page);
    let mut paths = paths.lock().unwrap().clone();
    paths.sort();
    paths.dedup();
    assert_eq!(
        paths,
        ["/fetch", "/frame", "/page", "/picture", "/script", "/socket"]
    );
}
