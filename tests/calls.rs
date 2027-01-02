//! Calls (WebRTC) in the real browser: two sides in one page and in two tabs, and with Chromium if
//! Playwright is there (`SANDERLING_CHROMIUM_CALLS=1`).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(90);

/// Shows the pages, passes on what the sides of a call say to each other, and takes the results.
struct Site {
    address: String,
    results: Receiver<Value>,
}

#[derive(Default)]
struct Messages {
    said: Mutex<HashMap<String, Vec<String>>>,
    news: Condvar,
}

fn serve() -> Site {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (sender, results) = mpsc::channel();
    let messages = Arc::new(Messages::default());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let (messages, sender) = (messages.clone(), sender.clone());
            // Fails when the browser has closed the connection.
            thread::spawn(move || answer(stream.unwrap(), &messages, &sender));
        }
    });
    Site { address, results }
}

fn answer(
    mut stream: TcpStream,
    messages: &Messages,
    results: &Sender<Value>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? <= 2 {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let path = first.split(' ').nth(1).unwrap_or_default();
    let path = path.split('?').next().unwrap();
    let mut parts = path.trim_start_matches('/').split('/');
    let (kind, body) = match (parts.next().unwrap(), parts.next(), parts.next()) {
        ("calls", ..) => ("text/html; charset=utf-8", include_str!("pages/calls.html").to_owned()),
        ("peer", ..) => ("text/html; charset=utf-8", include_str!("pages/call_peer.html").to_owned()),
        ("result", ..) => {
            _ = results.send(serde_json::from_slice(&body).unwrap());
            ("text/plain", String::new())
        }
        ("send", Some(to), _) => {
            let mut said = messages.said.lock().unwrap();
            said.entry(to.to_owned()).or_default().push(String::from_utf8(body).unwrap());
            messages.news.notify_all();
            ("text/plain", String::new())
        }
        ("receive", Some(who), Some(from)) => {
            let from: usize = from.parse().unwrap();
            let count = |said: &HashMap<String, Vec<String>>| said.get(who).map_or(0, Vec::len);
            let said = messages.said.lock().unwrap();
            let (said, _) = messages
                .news
                .wait_timeout_while(said, Duration::from_secs(20), |said| count(said) <= from)
                .unwrap();
            let new = said.get(who).map_or(&[][..], |said| &said[from.min(said.len())..]);
            ("application/json", format!("[{}]", new.join(",")))
        }
        _ => ("text/plain", String::new()),
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// The real program, as an agent uses it. It stops with this.
struct Browser {
    program: Child,
    input: ChildStdin,
    answers: Receiver<Value>,
    last: u64,
}

impl Browser {
    fn start() -> Browser {
        // The machine may have a proxy, and calls do not go around one.
        Browser::start_with("127.0.0.1,192.0.2.1")
    }

    fn start_with(direct: &str) -> Browser {
        let mut program = Command::new(env!("CARGO_BIN_EXE_sanderling"))
            .arg("--mcp")
            .env("SANDERLING_USAGE", "0")
            .env("https_proxy", "http://127.0.0.1:9")
            .env("no_proxy", direct)
            .env("NO_PROXY", direct)
            .env("SANDERLING_PRETEND_DEVICES", "1")
            .env("SANDERLING_ALLOW_CAPTURE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(program.stdout.take().unwrap());
        let (sender, answers) = mpsc::channel();
        thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                _ = sender.send(serde_json::from_str(&line).expect("not JSON"));
            }
        });
        let input = program.stdin.take().unwrap();
        let mut browser = Browser { program, input, answers, last: 0 };
        browser.ask("initialize", json!({
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": { "name": "test", "version": "1" },
        }));
        browser.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        browser
    }

    fn send(&mut self, message: &Value) {
        writeln!(self.input, "{message}").unwrap();
    }

    fn ask(&mut self, method: &str, parameters: Value) -> Value {
        self.last += 1;
        let id = self.last;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": parameters }));
        loop {
            let answer = self.answers.recv_timeout(TIMEOUT).expect("no answer");
            if answer["id"] == id {
                return answer;
            }
        }
    }

    fn call(&mut self, tool: &str, arguments: Value) -> String {
        let answer = self.ask("tools/call", json!({ "name": tool, "arguments": arguments }));
        let result = &answer["result"];
        assert_ne!(result["isError"], true, "{tool}: {answer}");
        result["content"][0]["text"].as_str().unwrap_or_default().to_owned()
    }

    fn begin(&mut self, url: &str, in_new_tab: bool) {
        self.call("open", json!({ "url": url, "new_tab": in_new_tab }));
        self.call("click", json!({ "element": "Begin" }));
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        _ = self.program.kill();
        _ = self.program.wait();
    }
}

#[test]
fn pages_can_call() {
    // `SANDERLING_CALLS=sound` does only this one.
    let only = std::env::var("SANDERLING_CALLS").map_or(String::new(), |name| format!("?only={name}"));
    check_page(Browser::start(), &only);
}

#[test]
fn calls_do_not_go_around_a_proxy() {
    check_page(Browser::start_with("127.0.0.1"), "?only=proxied");
}

#[test]
fn cameras_and_microphones_can_be_in_calls() {
    check_page(Browser::start(), "?only=devices");
}

fn check_page(mut browser: Browser, only: &str) {
    let site = serve();
    browser.begin(&format!("{}/calls{only}", site.address), false);
    let results = site.results.recv_timeout(TIMEOUT).expect("the page does not end");
    let failures: Vec<_> = results
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, failures)| !failures.as_array().unwrap().is_empty())
        .collect();
    assert!(failures.is_empty(), "{failures:#?}");
}

/// What both sides have to have seen.
fn check(result: &Value, video: Option<&str>) {
    println!("{result:#}");
    let who = result["who"].as_str().unwrap();
    let other = if who == "a" { "b" } else { "a" };
    assert_eq!(result["problems"], json!([]), "{who}");
    assert_eq!(result["messages"], json!([format!("hello from {other}"), "", 50_000]), "{who}");
    assert_eq!(result["channels"], json!([format!("from {other}")]), "{who}");
    assert_eq!(result["sound"]["codec"], "audio/opus", "{who}");
    assert!(result["sound"]["energy"].as_f64().unwrap() > 0.1, "{who} hears nothing");
    assert_eq!(result["heard"], true, "{who} gets no reports");
    assert_eq!(result["streams"], if video.is_some() { 2 } else { 1 }, "{who}");
    if let Some(codec) = video {
        assert_eq!(result["video"]["codec"], codec, "{who}");
        assert_eq!(result["sent"]["codec"], codec, "{who}");
        assert!(result["video"]["decoded"].as_u64().unwrap() > 60, "{who} sees nothing");
        assert!(result["sent"]["encoded"].as_u64().unwrap() > 60, "{who} shows nothing");
        assert!(result["shown"]["width"].as_u64().unwrap() > 0, "{who} shows no picture");
    }
}

#[test]
fn tabs_can_call_each_other() {
    let site = serve();
    let mut browser = Browser::start();
    for who in ["a", "b"] {
        let url = format!("{}/peer?who={who}", site.address);
        browser.begin(&url, who == "b");
    }
    for _ in 0..2 {
        check(&site.results.recv_timeout(TIMEOUT).expect("no result"), None);
    }
}

/// Needs Playwright with its Chromium.
fn call_with_chromium(ours: &str, codec: &str) {
    if std::env::var_os("SANDERLING_CHROMIUM_CALLS").is_none() {
        return;
    }
    let site = serve();
    let mut browser = Browser::start();
    let theirs = if ours == "a" { "b" } else { "a" };
    let address = |who: &str| format!("{}/peer?who={who}&video=1&codec={codec}", site.address);
    let mut chromium = Command::new("node")
        .args([concat!(env!("CARGO_MANIFEST_DIR"), "/tests/chromium/call.js"), &address(theirs)])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    browser.begin(&address(ours), false);
    let results = [(); 2].map(|()| site.results.recv_timeout(TIMEOUT));
    drop(chromium.stdin.take());
    chromium.wait().unwrap();
    for result in results {
        check(&result.expect("no result"), Some(codec));
    }
}

#[test]
fn chromium_answers() {
    call_with_chromium("a", "video/VP8");
}

#[test]
fn chromium_calls() {
    call_with_chromium("b", "video/VP8");
}

/// Our H.264 is that of the system: FFmpeg's libraries on Linux.
#[test]
fn chromium_takes_h264() {
    call_with_chromium("a", "video/H264");
}
