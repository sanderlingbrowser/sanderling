//! Checks IndexedDB, on a page that needs a web server because files have no origin.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::thread;

use sanderling::bench;

#[test]
fn keeps_records_in_databases() {
    let url = serve();
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    // It has no folder, so the databases are in memory, as in private windows.
    let result = bench::measure(browser, &url).unwrap();
    assert_eq!(result.title.as_deref(), Some("database ready"));

    // This one has a folder of its own.
    let output = Command::new(browser)
        .args(["--read", &url])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("database ready"), "{text}");
}

fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let _ = stream.read(&mut [0; 4096]);
                let body = include_bytes!("pages/database.html");
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(body);
            });
        }
    });
    url
}
