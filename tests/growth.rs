//! Checks that a page which keeps replacing its workers, frames and pictures, as advertisements do,
//! does not keep the memory of the old ones.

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

const TIMEOUT: Duration = Duration::from_secs(60);
const MIB: usize = 1024 * 1024;
/// In pixels, both ways. Takes 2.4 MiB as a file, and 3.2 when it is decoded.
const PICTURE: usize = 912;

const PAGE: &str = r#"<!DOCTYPE html><title>started</title><div id=box></div><script>
const worker = URL.createObjectURL(new Blob(["postMessage(1)"]));
let done = 0;
const step = () => {
    if (done == 150) { document.title = "done"; setInterval(() => box.hidden = !box.hidden, 100); return; }
    done += 1;
    const picture = new Image();
    const frame = document.createElement("iframe");
    frame.srcdoc = "<script>const data = new Array(20000).fill(1)<" + "/script><p>frame";
    const wait = [
        new Promise(next => { picture.onload = next; }),
        new Promise(next => { frame.onload = next; }),
        new Promise(next => {
            const w = new Worker(worker);
            w.onmessage = () => { w.terminate(); next(); };
        }),
    ];
    picture.src = "picture?" + done;
    box.replaceChildren(picture, frame);
    Promise.all(wait).then(() => setTimeout(step, 10));
};
step();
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

fn serve() -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let stream = stream.unwrap();
            // Fails when the browser has closed the connection.
            thread::spawn(move || answer(stream));
        }
    });
    Url::parse(&url).unwrap()
}

fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    for line in lines {
        if line?.is_empty() {
            break;
        }
    }
    let (kind, body) = if first.contains("/picture") {
        ("image/bmp", picture())
    } else {
        ("text/html", PAGE.as_bytes().to_vec())
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Cache-Control: max-age=600\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)
}

/// A grey bitmap.
fn picture() -> Vec<u8> {
    const HEADERS: usize = 54;
    let size = HEADERS + PICTURE * PICTURE * 3;
    let mut file = Vec::with_capacity(size);
    file.extend(b"BM");
    file.extend((size as u32).to_le_bytes());
    file.extend([0; 4]);
    file.extend((HEADERS as u32).to_le_bytes());
    file.extend(40_u32.to_le_bytes());
    file.extend((PICTURE as i32).to_le_bytes());
    file.extend((PICTURE as i32).to_le_bytes());
    file.extend(1_u16.to_le_bytes());
    file.extend(24_u16.to_le_bytes());
    file.extend([0; 24]);
    file.resize(size, 128);
    file
}

fn wait(servo: &Servo, what: &str, is_done: impl Fn() -> bool) {
    let start = Instant::now();
    while !is_done() {
        assert!(start.elapsed() < TIMEOUT, "timed out: {what}");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn replaced_content_is_freed() {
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
    wait(&servo, "the page starts", || page.title.borrow().is_some());
    // Not every system tells.
    let Some(before) = servo_allocator::process_memory() else {
        return;
    };
    wait(&servo, "everything is replaced", || {
        page.title.borrow().as_deref() == Some("done")
    });
    // The pictures alone take 840 MiB as files and unpacked, and the workers 200. Some of the
    // latest are kept on purpose.
    wait(&servo, "the memory is freed", || {
        servo_allocator::process_memory().unwrap() < before + 400 * MIB
    });
}
