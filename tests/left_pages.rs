//! Checks that the memory of pages is freed after they were left, whatever they had open. What is
//! left here are frames, one after the other, as they go away in the same way and at once.

use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(90);
const MIB: usize = 1024 * 1024;

/// Opens eight frames that hold 60 MiB each. It changes nothing after the last one, since that
/// could free what an observer keeps.
const PAGE: &str = r#"<!DOCTYPE html><title>started</title><body><script>
let left = 0;
function next() {
    if (left === 8) {
        document.title = "left";
        return;
    }
    const frame = document.createElement("iframe");
    frame.src = "/frame?" + left;
    onmessage = () => {
        frame.remove();
        left++;
        setTimeout(next, 100);
    };
    document.body.append(frame);
}
setTimeout(() => {
    document.title = "quiet";
    setTimeout(next, 500);
}, 5000);
</script>"#;

const FRAME: &str = r#"<!DOCTYPE html><body><script>
const data = new Array(8000000).fill(1.5);
new MutationObserver(() => data.length).observe(document, { childList: true, subtree: true });
const request = indexedDB.open("left");
request.onsuccess = () => {
    request.result.onversionchange = () => data.length;
    parent.postMessage(data.length, "*");
};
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

fn wait(servo: &Servo, what: &str, is_done: impl Fn() -> bool) {
    let start = Instant::now();
    while !is_done() {
        assert!(
            start.elapsed() < TIMEOUT,
            "timed out: {what}, with {:?} MiB",
            servo_allocator::process_memory().map(|memory| memory / MIB)
        );
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn left_pages_are_freed() {
    if std::env::var_os("SANDERLING_CONTENT_PROGRAM").is_some() {
        // The memory is that of another process, which this does not see.
        return;
    }
    let context: Rc<dyn RenderingContext> =
        Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(800, 600)).unwrap());
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            dom_indexeddb_enabled: true,
            ..Preferences::default()
        })
        .build();
    let page = Rc::new(Page::default());
    let _webview = WebViewBuilder::new(&servo, context)
        .url(serve())
        .delegate(page.clone())
        .build();
    let has_title = |title: &str| page.title.borrow().as_deref() == Some(title);
    wait(&servo, "the page is quiet", || has_title("quiet"));
    // Not every system tells.
    let Some(before) = servo_allocator::process_memory() else {
        return;
    };
    wait(&servo, "all frames were there", || has_title("left"));
    wait(&servo, "their memory is freed", || {
        servo_allocator::process_memory().unwrap() < before + 150 * MIB
    });
}

fn serve() -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let mut request = [0; 4096];
                let length = stream.read(&mut request).unwrap_or(0);
                let body = if request[..length].starts_with(b"GET /frame") {
                    FRAME
                } else {
                    PAGE
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    Url::parse(&url).unwrap()
}
