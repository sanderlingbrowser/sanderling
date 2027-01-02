//! Checks animations whose keyframes depend on the rest of the style, while that changes. The page
//! compares its values with those of Chromium.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::thread;
use std::time::Duration;

use sanderling::bench;

/// How long the picture of the page takes: until its animations have ended.
const LATE: Duration = Duration::from_millis(2500);

#[test]
fn keyframes_follow_the_style() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let mut request = [0; 4096];
                let length = stream.read(&mut request).unwrap_or(0);
                let body = match &request[..length] {
                    [b'G', b'E', b'T', b' ', b'/', b' ', ..] => {
                        include_str!("pages/keyframes_base.html")
                    }
                    _ => {
                        thread::sleep(LATE);
                        ""
                    }
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });

    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let url = format!("http://127.0.0.1:{port}/");
    let title = bench::measure(browser, &url).unwrap().title;
    assert_eq!(title.as_deref(), Some("right"));
}
