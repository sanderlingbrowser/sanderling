//! Checks that a page sees each change of its cookies at once, although their last state is kept for
//! the rest of a task.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::thread;

use sanderling::bench;

/// The server sets the cookie `answer` to the name of the file that is asked for.
const PAGE: &str = r#"<!DOCTYPE html><title>loading</title><body><script>
const failures = [];
const expect = (what, expected) => {
    // Twice, because the second answer is a kept one.
    for (const cookies of [document.cookie, document.cookie]) {
        if (cookies.split("; ").sort().join() !== expected) failures.push(`${what}: ${cookies}`);
    }
};
addEventListener("load", async () => {
    expect("start", "answer=page");
    document.cookie = "own=1";
    expect("set", "answer=page,own=1");
    document.cookie = "own=2";
    expect("changed", "answer=page,own=2");
    document.cookie = "own=; max-age=0";
    expect("removed", "answer=page");

    const request = new XMLHttpRequest();
    request.open("GET", "/waited", false);
    request.send();
    expect("waited for a response", "answer=waited");
    await fetch("/fetched");
    expect("fetched", "answer=fetched");

    const frame = document.createElement("iframe");
    frame.src = "/frame";
    await new Promise(done => {
        frame.onload = done;
        document.body.append(frame);
    });
    expect("loaded a frame", "answer=frame");
    frame.contentDocument.cookie = "framed=1; path=/";
    expect("set by a frame", "answer=frame,framed=1");

    history.replaceState(null, "", "/folder/page");
    document.cookie = "deep=1; path=/folder";
    expect("other address", "answer=frame,deep=1,framed=1");
    history.replaceState(null, "", "/page");
    expect("first address", "answer=frame,framed=1");
    document.title = failures.join(" | ") || "cookies ready";
});
</script>"#;

fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    let first = lines.next().unwrap_or(Ok(String::new()))?;
    for line in lines {
        if line?.is_empty() {
            break;
        }
    }
    let name = first
        .split(' ')
        .nth(1)
        .unwrap_or_default()
        .trim_start_matches('/');
    // The icon is asked for whenever the engine likes.
    let cookie = match name {
        "favicon.ico" => String::new(),
        _ => format!("Set-Cookie: answer={name}; path=/\r\n"),
    };
    let page = if name == "page" { PAGE } else { "" };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\n{cookie}Content-Length: {}\r\n\r\n{page}",
        page.len()
    )
}

#[test]
fn pages_see_their_cookies_at_once() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/page", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            // Fails when the browser closes the connection early.
            thread::spawn(move || stream.and_then(answer));
        }
    });
    let browser = Path::new(env!("CARGO_BIN_EXE_sanderling"));
    let result = bench::measure(browser, &url).unwrap();
    assert_eq!(result.title.as_deref(), Some("cookies ready"));
}
