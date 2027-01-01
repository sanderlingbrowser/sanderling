//! Checks things that Acid3 found missing, on a page that needs a web server.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use sanderling::bench;

/// Whether the page is done with its checks.
static DONE: AtomicBool = AtomicBool::new(false);

/// What was asked for and answered, for people who look into a failure.
static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The page's last picture comes when its checks are done, or when they take too long.
const PATIENCE: Duration = Duration::from_secs(20);

/// Answers with the status, type and body that the path stands for.
fn answer(path: &str) -> (&'static str, &'static str, &'static [u8]) {
    match path {
        "/" => (
            "200 OK",
            "text/html; charset=utf-8",
            include_bytes!("pages/standards.html"),
        ),
        "/drawing.svg" => (
            "200 OK",
            "image/svg+xml",
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="60"><text>four</text></svg>"#,
        ),
        "/page.html" => ("200 OK", "text/html", b"<title>inner</title><p>text</p>"),
        "/pixel.gif" => (
            "200 OK",
            "image/gif",
            b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff,\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;",
        ),
        "/film.mp4" => ("200 OK", "video/mp4", b"film"),
        "/sound.mp3" => ("200 OK", "audio/mpeg", b"sound"),
        "/document.pdf" => ("200 OK", "application/pdf", b"%PDF-1.4"),
        "/good.xml" => ("200 OK", "application/xml", "<a>\u{e9}</a>".as_bytes()),
        "/latin.xml" => ("200 OK", "application/xml; charset=utf-8", b"<a>\xe9</a>"),
        _ => ("404 Not Found", "text/html", b"<p>missing</p>"),
    }
}

#[test]
fn follows_the_standards() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let started = Instant::now();
    let say = move |what: String| {
        let time = started.elapsed().as_millis();
        SAID.lock().unwrap().push(format!("{time} ms: {what}"));
    };
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let mut request = String::new();
                for line in BufReader::new(&stream).lines() {
                    match line {
                        Ok(line) if line.is_empty() => break,
                        Ok(line) => request.extend([&line, "\n"]),
                        Err(error) => {
                            say(format!("no request: {error}"));
                            return;
                        }
                    }
                }
                let Some(path) = request.split(' ').nth(1) else {
                    return say("a connection without a request".into());
                };
                say(format!("asked for {path}"));
                if path == "/done" {
                    DONE.store(true, Ordering::Relaxed);
                }
                let asked = Instant::now();
                while path == "/last.gif"
                    && !DONE.load(Ordering::Relaxed)
                    && asked.elapsed() < PATIENCE
                {
                    thread::sleep(Duration::from_millis(10));
                }
                let (status, kind, body) = answer(path);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let sent = stream.write_all(body);
                say(format!("answered {path}: {status}, {sent:?}"));
            });
        }
    });

    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, &url).unwrap();
    let said = SAID.lock().unwrap();
    assert_eq!(result.title.as_deref(), Some("standards ready"), "{result:?}, {said:#?}");
}
