//! Checks things that broke on popular sites, on a page whose server only lets styles with a nonce
//! through.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use sanderling::bench;

const POLICY: &str = "style-src 'nonce-abc_D-1' 'unsafe-inline'; script-src 'self'";

/// How long the page may take. After that, its title says where it stands.
const LONGEST: Duration = Duration::from_secs(30);

#[test]
fn shows_what_popular_sites_need() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let finished = Arc::new((Mutex::new(false), Condvar::new()));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let finished = finished.clone();
            thread::spawn(move || {
                let mut request = [0; 4096];
                let length = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..length]);
                let (status, kind, body): (_, _, &[u8]) = match request.split(' ').nth(1) {
                    Some("/") => ("200 OK", "text/html", include_bytes!("pages/popular.html")),
                    Some("/popular.js") => {
                        ("200 OK", "text/javascript", include_bytes!("pages/popular.js"))
                    }
                    Some("/linked.css") => ("200 OK", "text/css", b"body { margin: 7px }"),
                    Some("/finished") => {
                        *finished.0.lock().unwrap() = true;
                        finished.1.notify_all();
                        ("200 OK", "text/plain", b"")
                    }
                    // The page is not loaded before this is answered.
                    Some("/held.png") => {
                        let is_finished = finished.0.lock().unwrap();
                        let _ = finished
                            .1
                            .wait_timeout_while(is_finished, LONGEST, |is_finished| !*is_finished);
                        ("404 Not Found", "text/plain", b"")
                    }
                    _ => ("404 Not Found", "text/plain", b""),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
                     Content-Security-Policy: {POLICY}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(body);
            });
        }
    });

    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, &url).unwrap();
    assert_eq!(result.title.as_deref(), Some("popular ready"));
}
