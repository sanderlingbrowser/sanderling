//! Films are decoded in a process of their own, which is locked in and may crash. On Linux only,
//! where the test can look at the processes, and only with FFmpeg's libraries.

#![cfg(target_os = "linux")]

use std::cell::RefCell;
use std::fs;
use std::io::{BufRead, BufReader, Write};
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

const FILM: &[u8] = include_bytes!("../media/tests/files/both.webm");

fn serve() -> u16 {
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let first = lines
                .next()
                .unwrap_or(Ok(String::new()))
                .unwrap_or_default();
            while lines
                .next()
                .is_some_and(|line| line.is_ok_and(|line| !line.is_empty()))
            {}
            let (kind, body) = match first.contains("/film") {
                true => ("video/webm", FILM),
                false => (
                    "text/html",
                    &b"<!DOCTYPE html><video src=/film muted loop autoplay></video>"[..],
                ),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {kind}\r\n\
                 Content-Length: {}\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(body);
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

/// The processes with decoders that this one has started.
fn decoders() -> Vec<String> {
    let threads = fs::read_dir("/proc/self/task").unwrap();
    threads
        .filter_map(|thread| fs::read_to_string(thread.ok()?.path().join("children")).ok())
        .flat_map(|children| {
            let children = children.split_whitespace().map(str::to_owned);
            children.collect::<Vec<_>>()
        })
        .filter(|process| {
            let arguments = fs::read(format!("/proc/{process}/cmdline")).unwrap_or_default();
            String::from_utf8_lossy(&arguments).contains("--decoder-process")
        })
        .collect()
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

/// How many pictures the page has shown.
const SHOWN: &str = "document.querySelector('video').getVideoPlaybackQuality().totalVideoFrames";

#[test]
fn films_are_decoded_in_their_own_processes() {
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
    let open = |host: &str| {
        let url = Url::parse(&format!("http://{host}:{port}/")).unwrap();
        WebViewBuilder::new(&servo, context.clone())
            .url(url)
            .build()
    };
    let play_on = |view: &WebView, what: &str| {
        let before = ask(&servo, view, SHOWN).unwrap_or(0.0);
        wait_until(&servo, what, || {
            // The count can start again with a new decoder.
            ask(&servo, view, SHOWN).is_some_and(|now| now > before + 10.0 || now < before)
        });
    };

    let first = open("127.0.0.1");
    wait_until(&servo, "the page", || {
        ask(&servo, &first, "document.querySelector('video') ? 1 : 0") == Some(1.0)
    });
    let can_play = "document.querySelector('video').canPlayType('video/webm; codecs=vp9') ? 1 : 0";
    if ask(&servo, &first, can_play) != Some(1.0) {
        return println!("No decoders here");
    }
    play_on(&first, "a film");
    let processes = decoders();
    let [process] = &processes[..] else {
        panic!("{processes:?}");
    };

    // It is locked in, and the browser has nothing of the decoders.
    let status = fs::read_to_string(format!("/proc/{process}/status")).unwrap();
    assert!(status.contains("Seccomp:\t2"), "{status}");
    let libraries = |process: &str| {
        let maps = fs::read_to_string(format!("/proc/{process}/maps")).unwrap();
        maps.contains("libavcodec")
    };
    assert!(libraries(process));
    assert!(!libraries("self"));

    // Another site has another one.
    let second = open("localhost");
    wait_until(&servo, "the other site's", || decoders().len() == 2);
    wait_until(&servo, "its film", || {
        ask(&servo, &second, SHOWN).is_some_and(|shown| shown > 5.0)
    });

    // After a crash, the film goes on with a new one. The other site does not notice.
    let killed = std::process::Command::new("kill")
        .args(["-9", process])
        .status();
    assert!(killed.unwrap().success());
    wait_until(&servo, "a new process", || {
        let now = decoders();
        now.len() == 2 && !now.contains(process)
    });
    play_on(&first, "the film after the crash");
    play_on(&second, "the other film");

    // They end with their pages.
    drop((first, second));
    wait_until(&servo, "the end", || decoders().is_empty());
}
