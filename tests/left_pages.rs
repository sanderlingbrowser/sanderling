//! Checks that the memory of pages is freed after they were left, whatever they had open. What is
//! left here are first frames, one after the other, as they go away in the same way and at once,
//! and then pages of a tab.

use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use sanderling::engine;
use servo::{
    RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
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

/// One of 15 pages of 60 MiB that follow each other in the tab. Each has a frame from another site, and
/// gives the window functions of its own until it is gone, which must not be the next page's window.
/// A view transition leads to the next one, and a signal waits for a time that never comes.
const TAB: &str = r#"<!DOCTYPE html><style>@view-transition { navigation: auto }</style><body>Text<script>
const data = new Array(8000000).fill(1.5);
const number = Number(location.search.slice(1));
const touch = () => window.addEventListener("something", () => data.length);
setInterval(touch, 1);
const signal = AbortSignal.timeout(1e8);
signal.onabort = () => data.length;
let hidden = 0;
addEventListener("pagehide", () => {
    hidden++;
    touch();
});
addEventListener("pageshow", event => {
    if (event.persisted) {
        setTimeout(() => document.title = `back in ${number} after ${hidden}`, 50);
    }
});
const frame = document.createElement("iframe");
frame.src = `http://localhost:${location.port}/other`;
frame.onload = () => setTimeout(() => {
    if (number === 14) {
        document.title = "last";
    } else {
        location.href = "/tab?" + (number + 1);
    }
}, 100);
document.body.append(frame);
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
        .preferences(engine::preferences(false))
        .build();
    let page = Rc::new(Page::default());
    let url = serve();
    let webview = WebViewBuilder::new(&servo, context)
        .url(url.clone())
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

    webview.load(url.join("/tab?0").unwrap());
    let most = Cell::new(0);
    wait(&servo, "all pages were there", || {
        most.set(most.get().max(servo_allocator::process_memory().unwrap()));
        has_title("last")
    });
    // They follow each other too fast to be tidied up in between, but not all may be there at
    // once: one is loading, one is kept, and the garbage of a few more waits.
    let most = most.get().saturating_sub(before) / MIB;
    assert!(most < 700, "the pages took {most} MiB");
    // The last page is still there, and the one before it for going back.
    wait(&servo, "the memory of the other pages is freed", || {
        servo_allocator::process_memory().unwrap() < before + 300 * MIB
    });

    // The page that was stopped goes on, and was told once that it was left.
    webview.go_back(1);
    wait(&servo, "the page before is back", || has_title("back in 13 after 1"));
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
                let request = &request[..length];
                let body = if request.starts_with(b"GET /frame") {
                    FRAME
                } else if request.starts_with(b"GET /tab") {
                    TAB
                } else if request.starts_with(b"GET /other") {
                    "<!DOCTYPE html>"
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
