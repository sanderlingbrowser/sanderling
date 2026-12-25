//! Checks that a worker which waits for its page does not keep its garbage.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Preferences, RenderingContext, ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder,
    WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

/// The worker makes garbage and keeps one array. The page asks for both after a few seconds,
/// because asking a `WeakRef` too often could keep what it refers to.
const PAGE: &str = r#"<!DOCTYPE html><title>started</title><script>
const source = `
    let garbage, kept;
    onmessage = event => {
        if (event.data == "work") {
            kept = new Uint8Array(1000);
            garbage = [new WeakRef(new Uint8Array(1000)), new WeakRef(kept)];
        } else {
            postMessage(garbage.map(ref => ref.deref() ? "there" : "gone").join(", "));
        }
    };`;
const worker = new Worker(URL.createObjectURL(new Blob([source])));
worker.onmessage = event => { document.title = event.data; };
worker.postMessage("work");
setTimeout(() => worker.postMessage("ask"), 4000);
</script>"#;

#[derive(Default)]
struct Page {
    title: RefCell<Option<String>>,
}

impl WebViewDelegate for Page {
    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        self.title.replace(title);
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
}

/// A page from a file may not start a worker from a blob.
fn serve() -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            // Fails when the browser has closed the connection.
            let _ = answer(stream.unwrap());
        }
    });
    Url::parse(&url).unwrap()
}

fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    for line in BufReader::new(stream.try_clone()?).lines() {
        if line?.is_empty() {
            break;
        }
    }
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{PAGE}",
        PAGE.len()
    )
}

#[test]
fn an_idle_worker_frees_garbage() {
    let context: Rc<dyn RenderingContext> =
        Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(800, 600)).unwrap());
    let servo = ServoBuilder::default()
        .preferences(Preferences::default())
        .build();
    let page = Rc::new(Page::default());
    let _webview = WebViewBuilder::new(&servo, context)
        .url(serve())
        .delegate(page.clone())
        .build();
    let start = Instant::now();
    // The title is empty for a moment before it gets its text.
    let is_waiting = || matches!(page.title.borrow().as_deref(), None | Some("" | "started"));
    while is_waiting() && start.elapsed() < TIMEOUT {
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(page.title.borrow().as_deref(), Some("gone, there"));
}
