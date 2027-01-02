//! Checks the locks that the pages, frames and workers of a site share (`navigator.locks`).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::thread;
use std::time::Duration;

use sanderling::bench;

/// How long the page takes to load at least: longer than its script takes.
const LATE: Duration = Duration::from_secs(8);

/// Holds a lock for as long as it is there.
const FRAME: &str = "<script>
    window.ready = new Promise((resolve) => navigator.locks.request('f', () => {
        resolve();
        return new Promise(() => {});
    }));
</script>";

#[test]
fn a_site_shares_its_locks() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let mut request = [0; 4096];
                let length = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..length]);
                let body = match request.split(' ').nth(1) {
                    Some("/") => include_str!("pages/web_locks.html"),
                    Some("/frame") => FRAME,
                    Some("/late") => {
                        thread::sleep(LATE);
                        ""
                    }
                    _ => "",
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
    let title = bench::measure(browser, &url).unwrap().title;
    assert_eq!(title.as_deref(), Some("locks work"));
}
