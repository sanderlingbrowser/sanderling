//! Checks things that Acid3 found missing, on a page that needs a web server.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::thread;

use sanderling::bench;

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
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let mut request = [0; 4096];
                let length = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..length]);
                let path = request.split(' ').nth(1).unwrap_or_default();
                let (status, kind, body) = answer(path);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(body);
            });
        }
    });

    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, &url).unwrap();
    assert_eq!(result.title.as_deref(), Some("standards ready"));
}
