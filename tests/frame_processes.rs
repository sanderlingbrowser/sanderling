//! Counts the processes of a page with frames. On Linux only, where that is easy.

#![cfg(target_os = "linux")]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Opts, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebView, WebViewBuilder,
};
use url::Url;
use winit::dpi::PhysicalSize;

fn serve() -> u16 {
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            while lines
                .next()
                .is_some_and(|line| line.is_ok_and(|line| !line.is_empty()))
            {}
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\n\
                 Content-Length: 16\r\n\r\n<!DOCTYPE html>a"
            );
        }
    });
    port
}

/// There is also one that talks to servers.
fn is_for_pages(process: &str) -> bool {
    let arguments = fs::read(format!("/proc/{process}/cmdline")).unwrap_or_default();
    String::from_utf8_lossy(&arguments).contains("--content-process")
}

fn count_processes() -> usize {
    let threads = fs::read_dir("/proc/self/task").unwrap();
    threads
        .filter_map(|thread| fs::read_to_string(thread.ok()?.path().join("children")).ok())
        .map(|children| children.split_whitespace().filter(|one| is_for_pages(one)).count())
        .sum()
}

fn check(servo: &Servo, expected: usize, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut since = None;
    // It has to stay like that for a moment, as another one could still come.
    while since.is_none_or(|since: Instant| since.elapsed() < Duration::from_millis(500)) {
        let now = count_processes();
        if now == expected {
            since.get_or_insert_with(Instant::now);
        } else {
            since = None;
        }
        assert!(
            Instant::now() < deadline,
            "{what}: {now} processes, not {expected}"
        );
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(2));
    }
}

fn run(view: &WebView, script: String) {
    view.evaluate_javascript(script, |_| ());
}

/// Each site has a process of its own, also in frames, and so does each sandboxed frame. A frame of
/// the same site is in the process of the page around it, as the two may use each other.
#[test]
fn frames_of_other_sites_are_kept_apart() {
    // SAFETY: no other thread is running yet that reads it.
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
    let at = |host: &str| format!("http://{host}:{port}/");
    let view = WebViewBuilder::new(&servo, context.clone())
        .url(Url::parse(&(at("127.0.0.1") + "outer")).unwrap())
        .build();
    let add = |attributes: &str| {
        run(
            &view,
            format!(
                "document.body.insertAdjacentHTML('beforeend', `<iframe {attributes}></iframe>`)"
            ),
        );
    };
    check(&servo, 1, "the page");

    add(&format!("src='{}'", at("127.0.0.1")));
    add("srcdoc='a'");
    add("");
    check(&servo, 1, "frames of the same site");
    add(&format!("src='{}'", at("127.0.0.2")));
    check(&servo, 2, "a frame of another site");
    add(&format!("src='{}'", at("localhost")));
    check(&servo, 3, "one of a third site");
    add(&format!("src='{}'", at("127.0.0.2")));
    check(&servo, 3, "one more of the second");
    add(&format!("sandbox=allow-scripts src='{}'", at("127.0.0.1")));
    check(&servo, 4, "a sandboxed one of the same site");
    add(&format!("sandbox=allow-scripts src='{}'", at("127.0.0.2")));
    check(&servo, 5, "a sandboxed one of another site");

    // Nothing is left of a closed page.
    drop(view);
    check(&servo, 0, "the end");
}
