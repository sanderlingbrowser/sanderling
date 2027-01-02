//! Checks which element has the focus once a page with `autofocus` has loaded.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::thread;
use std::time::Duration;

use sanderling::bench;

/// How long each page takes to load at least: until it has been drawn.
const LATE: Duration = Duration::from_millis(1500);

/// How long the frame of another site takes at least. On Windows it is late by itself.
const SLOW: Duration = Duration::from_millis(1000);

/// Goes in front of each page. The title says what has the focus just before the page has loaded.
const START: &str = "<!DOCTYPE html><title>-</title><img src=late><script>
const focused = (frame) => (frame ? frame.contentDocument : document).activeElement.id || 'nothing';
setTimeout(() => document.title = window.answer ? answer() : focused(), 1000);
</script>";

/// The address, the page and what gets the focus.
const PAGES: [(&str, &str, &str); 9] = [
    (
        "first",
        "<input id=no><input id=a autofocus><input id=b autofocus>",
        "a",
    ),
    (
        "possible",
        "<input id=a autofocus disabled><input id=b autofocus hidden><button id=c autofocus>c</button>",
        "c",
    ),
    (
        "other-element",
        "<div id=a autofocus>a</div><div id=b autofocus tabindex=0>b</div>",
        "b",
    ),
    (
        "by-script",
        "<div id=box></div><script>box.innerHTML = '<textarea id=a autofocus></textarea>'</script>",
        "a",
    ),
    // What a script has given the focus keeps it.
    (
        "focused",
        "<input id=a><script>a.focus()</script><input id=b autofocus>",
        "a",
    ),
    // Nor does it move once the page has been seen.
    (
        "later",
        "<input id=a autofocus><div id=box></div>
        <script>setTimeout(() => box.innerHTML = '<input id=b autofocus>', 500)</script>",
        "a",
    ),
    // An address that leads to a place in the page.
    (
        "place#part",
        "<input id=a autofocus><p id=part>part</p>",
        "nothing",
    ),
    // A frame of the same site may, and one of another may not.
    (
        "frame",
        "<iframe src=field></iframe><script>answer = () => focused(document.querySelector('iframe'))</script>",
        "field",
    ),
    (
        "other-frame",
        "<iframe></iframe><script>let heard; onmessage = (event) => document.title = heard = event.data;
        answer = () => heard || 'no answer from the frame';
        document.querySelector('iframe').src = `http://localhost:${location.port}/slow-field`;</script>",
        "nothing",
    ),
];

/// In a frame. Its picture holds up the page around it until the answer is there.
const FIELD: &str = "<!DOCTYPE html><img src=late><input id=field autofocus><script>
setTimeout(() => parent.postMessage(document.activeElement.id || 'nothing', '*'), 500)</script>";

#[test]
fn fields_get_the_focus() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let mut request = [0; 4096];
                let length = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..length]);
                let path = request.split(' ').nth(1).unwrap_or("/").to_owned();
                let page = PAGES
                    .iter()
                    .find(|(address, ..)| address.split('#').next() == path.strip_prefix('/'));
                let body = match (page, path.as_str()) {
                    (Some((_, page, _)), _) => format!("{START}{page}"),
                    (None, "/field") => FIELD.to_owned(),
                    (None, "/slow-field") => {
                        thread::sleep(SLOW);
                        FIELD.to_owned()
                    }
                    (None, "/late") => {
                        thread::sleep(LATE);
                        String::new()
                    }
                    _ => String::new(),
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
    for (address, _, expected) in PAGES {
        let url = format!("http://127.0.0.1:{port}/{address}");
        let title = bench::measure(browser, &url).unwrap().title;
        assert_eq!(title.as_deref(), Some(expected), "{address}");
    }
}
