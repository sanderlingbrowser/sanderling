//! Checks what the engine passes on for saving, and that the page stays. All in one test, because
//! a process can have only one Servo.

use std::cell::Cell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use net::download::{Download, DownloadHandler, Sink, set_download_handler};
use servo::{
    LoadStatus, Preferences, RenderingContext, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);
const LARGE: usize = 20_000_000;

/// Has a link for everything.
const PAGE: &str = r#"<!DOCTYPE html><title>Page</title>
<a id="attachment" href="/attachment">a</a>
<a id="binary" href="/binary">b</a>
<a id="named" href="/text" download="a b/é.txt">c</a>
<a id="data" href="data:text/plain,hello" download>d</a>
<a id="blob" download="blob.txt">e</a>
<a id="large" href="/large">f</a>
<a id="broken" href="/broken">g</a>
<a id="stopped" href="/endless">h</a>
<a id="empty" href="/empty">i</a>
<a id="shown" href="/text">j</a>
<script>
    blob.href = URL.createObjectURL(new Blob(["blob"]));
    // The link must work all the same, as sites do this right after the click.
    blob.addEventListener("click", () => setTimeout(() => URL.revokeObjectURL(blob.href)));
</script>"#;

#[derive(Default)]
struct Saved {
    path: String,
    name: Option<String>,
    disposition: Option<Vec<u8>>,
    mime_type: Option<String>,
    length: Option<u64>,
    has_webview: bool,
    bytes: Vec<u8>,
    result: Option<Result<(), String>>,
    is_dropped: bool,
}

#[derive(Clone, Default)]
struct Folder(Arc<Mutex<Saved>>);

impl DownloadHandler for Folder {
    fn start(&self, download: Download) -> Option<Box<dyn Sink>> {
        assert!(!download.is_in_frame);
        *self.0.lock().unwrap() = Saved {
            path: download.url.path().to_owned(),
            name: download.name,
            disposition: download.disposition,
            mime_type: download.mime_type,
            length: download.length,
            has_webview: download.webview.is_some(),
            ..Saved::default()
        };
        Some(Box::new(File(self.clone())))
    }
}

struct File(Folder);

impl Sink for File {
    fn write(&mut self, bytes: &[u8]) -> bool {
        self.0.0.lock().unwrap().bytes.extend(bytes);
        self.is_wanted()
    }

    fn is_wanted(&self) -> bool {
        // Enough of the one that never ends.
        let saved = self.0.0.lock().unwrap();
        saved.path != "/endless" || saved.bytes.len() < 100
    }

    fn finish(self: Box<Self>, result: Result<(), String>) {
        self.0.0.lock().unwrap().result = Some(result);
    }
}

impl Drop for File {
    fn drop(&mut self) {
        self.0.0.lock().unwrap().is_dropped = true;
    }
}

#[derive(Default)]
struct Page {
    is_loaded: Cell<bool>,
}

impl WebViewDelegate for Page {
    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        self.is_loaded.set(status == LoadStatus::Complete);
    }
}

fn serve(requests: Arc<Mutex<Vec<String>>>) -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let requests = requests.clone();
            thread::spawn(move || answer(stream.unwrap(), &requests));
        }
    });
    Url::parse(&url).unwrap()
}

/// Fails when the browser has closed the connection, which is part of the test.
fn answer(mut stream: TcpStream, requests: &Mutex<Vec<String>>) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    let path = first.split(' ').nth(1).unwrap_or_default().to_owned();
    while lines
        .next()
        .transpose()?
        .is_some_and(|line| !line.is_empty())
    {}
    requests.lock().unwrap().push(path.clone());
    let mut send = |status, headers: &str, length: usize, body: &[u8]| {
        write!(
            stream,
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {length}\r\n{headers}\r\n\r\n"
        )?;
        stream.write_all(body)
    };
    match path.as_str() {
        "/" => send(
            "200 OK",
            "Content-Type: text/html; charset=utf-8",
            PAGE.len(),
            PAGE.as_bytes(),
        ),
        "/attachment" => {
            let headers = "Content-Type: text/html\r\nContent-Disposition: attachment; filename=a";
            send("200 OK", headers, 4, b"<h1>")
        }
        "/binary" => send(
            "200 OK",
            "Content-Type: application/octet-stream",
            3,
            &[0, 1, 2],
        ),
        "/text" => send("200 OK", "Content-Type: text/plain", 4, b"text"),
        "/large" => send(
            "200 OK",
            "Content-Type: application/zip",
            LARGE,
            &vec![7; LARGE],
        ),
        "/broken" => send("200 OK", "Content-Type: application/zip", 1000, b"part"),
        "/endless" => {
            send("200 OK", "Content-Type: application/zip", LARGE, b"")?;
            loop {
                stream.write_all(&[1; 50])?;
                thread::sleep(Duration::from_millis(10));
            }
        }
        "/empty" => send("204 No Content", "Content-Type: application/zip", 0, b""),
        _ => send("404 Not Found", "Content-Type: text/plain", 0, b""),
    }
}

#[test]
fn files_are_passed_on() {
    let folder = Folder::default();
    set_download_handler(Some(Arc::new(folder.clone())));
    let requests = Arc::default();
    let site = serve(Arc::clone(&requests));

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
        .url(site.clone())
        .build();
    let wait_until = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    };
    wait_until("the page", &|| page.is_loaded.get());

    let click = |id: &str| webview.evaluate_javascript(format!("{id}.click()"), |_| {});
    let save = |id: &str| {
        *folder.0.lock().unwrap() = Saved::default();
        click(id);
        wait_until(id, &|| folder.0.lock().unwrap().is_dropped);
        std::mem::take(&mut *folder.0.lock().unwrap())
    };

    let saved = save("attachment");
    assert_eq!(saved.path, "/attachment");
    assert_eq!(saved.disposition.unwrap(), b"attachment; filename=a");
    assert_eq!(saved.mime_type.as_deref(), Some("text/html"));
    assert_eq!((saved.length, saved.bytes), (Some(4), b"<h1>".to_vec()));
    assert_eq!(saved.result, Some(Ok(())));
    assert!(saved.has_webview);

    let saved = save("binary");
    assert_eq!((saved.name, saved.disposition), (None, None));
    assert_eq!(saved.bytes, [0, 1, 2]);

    let saved = save("named");
    assert_eq!(saved.name.as_deref(), Some("a b/é.txt"));
    assert_eq!(saved.bytes, b"text");

    let saved = save("data");
    assert_eq!((saved.name, saved.bytes), (None, b"hello".to_vec()));
    assert_eq!(saved.result, Some(Ok(())));

    let saved = save("blob");
    assert_eq!(saved.name.as_deref(), Some("blob.txt"));
    assert_eq!(saved.bytes, b"blob");
    assert_eq!(saved.result, Some(Ok(())));

    let saved = save("large");
    assert_eq!(saved.bytes.len(), LARGE);
    assert_eq!(saved.result, Some(Ok(())));

    let saved = save("broken");
    assert_eq!((saved.length, saved.bytes), (Some(1000), b"part".to_vec()));
    assert!(matches!(saved.result, Some(Err(_))));

    // It hears nothing more once it wants nothing more.
    let saved = save("stopped");
    assert!(saved.bytes.len() < 10_000);
    assert_eq!(saved.result, None);

    // Nothing to save, and nothing to show either.
    click("empty");
    wait_until("nothing", &|| {
        requests.lock().unwrap().iter().any(|path| path == "/empty")
    });

    // All that did not touch the page, which can still go elsewhere.
    assert_eq!(webview.url(), Some(site.clone()));
    assert_eq!(webview.page_title().as_deref(), Some("Page"));
    click("shown");
    let text = site.join("text").unwrap();
    wait_until("the text", &|| webview.url().as_ref() == Some(&text));
    assert!(folder.0.lock().unwrap().path.is_empty());

    // Every file was asked for only once. The text was also shown, as the last thing.
    let mut requests = requests.lock().unwrap().clone();
    requests.retain(|path| path != "/favicon.ico" && path != "/text");
    let expected = [
        "/",
        "/attachment",
        "/binary",
        "/large",
        "/broken",
        "/endless",
        "/empty",
    ];
    assert_eq!(requests, expected);
}
