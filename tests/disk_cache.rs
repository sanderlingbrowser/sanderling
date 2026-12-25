//! Checks that files kept on disk are used again after a restart, and again after another one. Each
//! run is a process of its own, because a process can have only one Servo.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use servo::{Preferences, ServoBuilder, SoftwareRenderingContext, WebViewBuilder};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);
const PAGE: &str = "SANDERLING_TEST_PAGE";
const CACHE: &str = "SANDERLING_TEST_CACHE";

type Log = Arc<Mutex<Vec<String>>>;

/// Three scripts, of which the page has to wait for the last.
fn answer(mut stream: TcpStream, log: &Log) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    let Some(path) = first.split(' ').nth(1) else {
        return Ok(());
    };
    log.lock().unwrap().push(path.to_owned());
    let (kind, control, body) = match path {
        "/" => (
            "text/html",
            "no-store",
            "<script src=1.js></script><script src=2.js></script><script src=3.js></script>"
                .to_owned(),
        ),
        _ => (
            "text/javascript",
            "max-age=3600",
            format!(
                "globalThis.count = (globalThis.count ?? 0) + 1; document.title = count; /*{}*/",
                "x".repeat(100_000)
            ),
        ),
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {kind}\r\nCache-Control: {control}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// What the other processes do: open the page and close the browser.
fn open_page(page: &str, cache: &str) {
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(100, 100)).unwrap());
    let servo = ServoBuilder::default()
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            network_https_proxy_uri: String::new(),
            network_http_disk_cache: cache.to_owned(),
            network_http_disk_cache_size: 1 << 20,
            ..Preferences::default()
        })
        .build();
    let webview = WebViewBuilder::new(&servo, context)
        .url(Url::parse(page).unwrap())
        .build();
    let deadline = Instant::now() + TIMEOUT;
    while webview.page_title().as_deref() != Some("3") {
        assert!(Instant::now() < deadline, "{:?}", webview.page_title());
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
    // As the browser does before it closes.
    servo.network_manager().store_http_cache_to_disk();
}

fn run(page: &str, cache: &Path) {
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["files_are_used_again", "--exact"])
        .env(PAGE, page)
        .env(CACHE, cache)
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn files_are_used_again() {
    if let (Ok(page), Ok(cache)) = (std::env::var(PAGE), std::env::var(CACHE)) {
        return open_page(&page, &cache);
    }
    let log = Log::default();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let page = format!("http://{}/", listener.local_addr().unwrap());
    let server_log = log.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let log = server_log.clone();
            thread::spawn(move || answer(stream.unwrap(), &log));
        }
    });
    let folder = std::env::temp_dir().join(format!("sanderling-disk-cache-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let cache = folder.join("cache.sqlite3");
    let asked = || {
        let mut log = std::mem::take(&mut *log.lock().unwrap());
        log.retain(|path| path != "/favicon.ico");
        log.sort();
        log
    };

    run(&page, &cache);
    assert_eq!(asked(), ["/", "/1.js", "/2.js", "/3.js"]);
    // The files go to memory and back.
    for _ in 0..2 {
        run(&page, &cache);
        assert_eq!(asked(), ["/"]);
    }
    std::fs::remove_dir_all(&folder).unwrap();
}
