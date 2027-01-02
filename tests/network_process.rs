//! What servers send is read in a process of its own, which is locked in, cannot connect to anything
//! itself, and may crash. On Linux only, where the test can look at the processes.

#![cfg(target_os = "linux")]

use std::cell::RefCell;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    JSValue, Opts, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder,
};
use url::Url;
use winit::dpi::PhysicalSize;

const PAGE: &str = "<!DOCTYPE html><title>page</title><script>
let sent = 0, received = 0, failed = 0;
function send() {
    // More than may be on its way between the processes at once.
    const body = new Uint8Array(20_000_000).map((_, index) => index % 251);
    fetch('/echo', { method: 'POST', body })
        .then(answer => answer.arrayBuffer())
        .then(buffer => {
            const bytes = new Uint8Array(buffer);
            sent = 1;
            received = bytes.length === body.length && bytes.every((byte, index) => byte === index % 251);
        })
        .catch(() => failed = 1);
}
let talk = 0;
function converse(port) {
    const socket = new WebSocket(`ws://127.0.0.1:${port}/`), texts = [];
    const body = new Uint8Array(6_000_000).map((_, index) => index % 251);
    socket.binaryType = 'arraybuffer';
    socket.onopen = () => {
        socket.send('one');
        socket.send(body);
        socket.send('t\\u00fcr');
    };
    socket.onmessage = ({ data }) => {
        if (typeof data === 'string')
            texts.push(data);
        else
            texts.push(new Uint8Array(data).every((byte, index) => byte === index % 251) && data.byteLength);
        if (texts.length === 3)
            socket.close(1000, 'enough');
    };
    socket.onclose = event =>
        talk = event.wasClean && texts.join() === 'one,6000000,t\\u00fcr' ? 1 : 2;
}
function hang() {
    fetch('/never').catch(() => failed += 1);
}
</script>";

/// Keeps connections open. Sends back what `/echo` gets, and says nothing to `/never`.
fn serve() -> u16 {
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    let (mut first, mut length) = (String::new(), 0);
                    if reader.read_line(&mut first).unwrap_or(0) == 0 {
                        return;
                    }
                    loop {
                        let mut line = String::new();
                        reader.read_line(&mut line).unwrap();
                        let line = line.trim().to_ascii_lowercase();
                        if line.is_empty() {
                            break;
                        }
                        if let Some(text) = line.strip_prefix("content-length:") {
                            length = text.trim().parse().unwrap();
                        }
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    if first.contains("/never") {
                        continue;
                    }
                    if !first.contains("/echo") {
                        body = PAGE.into();
                    }
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\n\
                         Content-Length: {}\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(&body);
                }
            });
        }
    });
    port
}

/// Sends back what a WebSocket gets.
fn echo() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut socket = tungstenite::accept(stream.unwrap()).unwrap();
            while let Ok(message) = socket.read() {
                if message.is_text() || message.is_binary() {
                    socket.send(message).unwrap();
                }
            }
        }
    });
    port
}

fn wait_until(servo: &Servo, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(5));
    }
}

/// The processes for the network that this one has started.
fn network() -> Vec<String> {
    let threads = fs::read_dir("/proc/self/task").unwrap();
    threads
        .filter_map(|thread| fs::read_to_string(thread.ok()?.path().join("children")).ok())
        .flat_map(|children| {
            let children = children.split_whitespace().map(str::to_owned);
            children.collect::<Vec<_>>()
        })
        .filter(|process| {
            let arguments = fs::read(format!("/proc/{process}/cmdline")).unwrap_or_default();
            String::from_utf8_lossy(&arguments).contains("--network-process")
        })
        .collect()
}

/// How many connections to this port a process has.
fn connections(process: &str, port: u16) -> usize {
    let table = fs::read_to_string("/proc/net/tcp").unwrap();
    let port = format!(":{port:04X}");
    let to_port = |line: &&str| line.split_whitespace().nth(2).is_some_and(|to| to.ends_with(&port));
    let numbers: Vec<_> = table
        .lines()
        .filter(to_port)
        .filter_map(|line| Some(format!("socket:[{}]", line.split_whitespace().nth(9)?)))
        .collect();
    fs::read_dir(format!("/proc/{process}/fd"))
        .unwrap()
        .filter_map(|file| fs::read_link(file.ok()?.path()).ok())
        .filter(|link| numbers.iter().any(|number| link.to_str() == Some(number)))
        .count()
}

fn ask(servo: &Servo, view: &WebView, script: &str) -> Option<f64> {
    let answer = Rc::new(RefCell::new(None));
    let result = answer.clone();
    view.evaluate_javascript(script, move |value| *result.borrow_mut() = Some(value));
    wait_until(servo, script, || answer.borrow().is_some());
    match answer.take() {
        Some(Ok(JSValue::Number(number))) => Some(number),
        _ => None,
    }
}

#[test]
fn servers_talk_to_a_process_of_their_own() {
    // SAFETY: no other thread is running yet that reads them.
    unsafe {
        std::env::set_var(
            "SANDERLING_CONTENT_PROGRAM",
            env!("CARGO_BIN_EXE_sanderling"),
        );
    }
    servo::KEEPS_SPARE_PROCESS.store(false, Ordering::Relaxed);
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .opts(Opts {
            hard_fail: false,
            multiprocess: true,
            ..Opts::default()
        })
        .build();
    let port = serve();
    let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let open = || {
        let view = WebViewBuilder::new(&servo, context.clone())
            .url(url.clone())
            .build();
        wait_until(&servo, "the page", || {
            ask(&servo, &view, "document.title === 'page' && document.readyState === 'complete' ? 1 : 0")
                == Some(1.0)
        });
        view
    };

    let view = open();
    let processes = network();
    let [process] = &processes[..] else {
        panic!("{processes:?}");
    };
    let status = fs::read_to_string(format!("/proc/{process}/status")).unwrap();
    assert!(status.contains("Seccomp:\t2"), "{status}");
    // The browser has opened the connection, and does not have it any more.
    assert_eq!(connections(process, port), 1);
    assert_eq!(connections("self", port), 0);

    ask(&servo, &view, "send(); 1");
    wait_until(&servo, "the answer", || ask(&servo, &view, "sent + failed") > Some(0.0));
    assert_eq!(ask(&servo, &view, "received ? 1 : 0"), Some(1.0));

    let echo = echo();
    ask(&servo, &view, &format!("converse({echo}); 1"));
    wait_until(&servo, "the WebSocket", || connections(process, echo) == 1);
    assert_eq!(connections("self", echo), 0);
    wait_until(&servo, "its end", || ask(&servo, &view, "talk") > Some(0.0));
    assert_eq!(ask(&servo, &view, "talk"), Some(1.0));

    // After a crash, what was being loaded fails, and the next page has another process.
    ask(&servo, &view, "hang(); 1");
    wait_until(&servo, "the request", || connections(process, port) > 0);
    let killed = std::process::Command::new("kill")
        .args(["-9", process])
        .status();
    assert!(killed.unwrap().success());
    wait_until(&servo, "the news", || ask(&servo, &view, "failed") == Some(1.0));
    drop(view);
    let _view = open();
    let now = network();
    assert!(now.len() == 1 && now != processes, "{now:?}");
}
