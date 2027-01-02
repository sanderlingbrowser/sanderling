//! Pages can be drawn in a process of their own, which is locked in and may crash. It is off unless
//! `SANDERLING_DRAW_APART` is 1.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Opts, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, WebViewBuilder,
};
use url::Url;
use winit::dpi::PhysicalSize;

/// Text, a picture, a canvas and WebGL. Nothing of it changes by itself.
const PAGE: &str = r#"<!DOCTYPE html><style>body { margin: 0; background: #def; font-size: 30px }</style>
<div>Some letters</div>
<img src="data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' width='50' height='50'><rect width='50' height='50' fill='green'/></svg>">
<canvas id=flat width=50 height=50></canvas>
<canvas id=deep width=50 height=50></canvas>
<script>
const flat = document.getElementById("flat").getContext("2d");
flat.fillStyle = "blue";
flat.fillRect(0, 0, 50, 50);
const deep = document.getElementById("deep").getContext("webgl");
deep.clearColor(1, 0, 0, 1);
deep.clear(deep.COLOR_BUFFER_BIT);
</script>"#;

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
            let body = PAGE;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\n\
                 Content-Length: {}\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(body.as_bytes());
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

/// The processes that draw pages that this one has started.
fn drawing() -> Vec<String> {
    let list = if cfg!(windows) {
        let ask = "Get-CimInstance Win32_Process | ForEach-Object { \"$($_.ProcessId) \
                   $($_.ParentProcessId) $($_.CommandLine)\" }";
        Command::new("powershell").args(["-NoProfile", "-Command", ask]).output()
    } else {
        Command::new("ps").args(["-axo", "pid=,ppid=,args="]).output()
    };
    let list = String::from_utf8_lossy(&list.unwrap().stdout).into_owned();
    let this = std::process::id().to_string();
    let lines = list.lines().filter(|line| line.contains("--drawing-process"));
    lines
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let process = words.next()?.to_owned();
            (words.next()? == this).then_some(process)
        })
        .collect()
}

fn end(process: &str) {
    let status = if cfg!(windows) {
        Command::new("taskkill").args(["/F", "/PID", process]).status()
    } else {
        Command::new("kill").args(["-9", process]).status()
    };
    assert!(status.unwrap().success());
}

#[test]
fn pages_are_drawn_in_a_process_of_their_own() {
    // SAFETY: no other thread is running yet that reads them.
    unsafe {
        std::env::set_var("SANDERLING_CONTENT_PROGRAM", env!("CARGO_BIN_EXE_sanderling"));
        std::env::set_var("SANDERLING_DRAW_APART", "1");
    }
    servo::KEEPS_SPARE_PROCESS.store(false, Ordering::Relaxed);
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .opts(Opts { hard_fail: false, multiprocess: true, ..Opts::default() })
        .build();
    let url = Url::parse(&format!("http://127.0.0.1:{}/", serve())).unwrap();
    let view = WebViewBuilder::new(&servo, context.clone()).url(url).build();
    let picture = || {
        view.paint();
        let all = servo::DeviceIntRect::from_size(servo::DeviceIntSize::new(300, 200));
        context.read_to_image(all).unwrap()
    };
    let has_all = || {
        let picture = picture();
        let has = |color: [u8; 4]| picture.pixels().filter(|pixel| pixel.0 == color).count() > 2000;
        let letters = picture.pixels().filter(|pixel| pixel.0 == [0, 0, 0, 255]).count();
        has([0, 128, 0, 255]) && has([0, 0, 255, 255]) && has([255, 0, 0, 255]) && letters > 100
    };
    wait_until(&servo, "the page", has_all);
    let before = picture();

    for _ in 0..2 {
        let processes = drawing();
        let [process] = &processes[..] else {
            panic!("{processes:?}");
        };
        #[cfg(target_os = "linux")]
        {
            let status = std::fs::read_to_string(format!("/proc/{process}/status")).unwrap();
            assert!(status.contains("Seccomp:\t2"), "{status}");
        }

        // Another one goes on after a crash, and the page does not hear of it.
        end(process);
        wait_until(&servo, "another process", || {
            let now = drawing();
            now.len() == 1 && now != processes
        });
        wait_until(&servo, "the same picture", || picture() == before);
    }
    drop(view);
}
