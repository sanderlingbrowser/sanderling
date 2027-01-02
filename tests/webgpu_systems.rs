//! WebGPU on Windows and macOS: a page computes, samples a picture, and draws in several ways, in a
//! process that is locked in. tests/webgpu.rs has more about the processes, on Linux. It needs a
//! driver: Vulkan on Windows, Metal on macOS.

#![cfg(all(any(windows, target_os = "macos"), feature = "webgpu"))]

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    JSValue, Opts, Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext,
    WebView, WebViewBuilder,
};
use url::Url;
use winit::dpi::PhysicalSize;

/// Its checks are in the page, as the rules of WebGPU are the same everywhere.
const PAGE: &str = include_str!("pages/webgpu.html");

/// Counts how the browser gets pictures, and prints what goes wrong.
struct Notes;
static SHARED: AtomicUsize = AtomicUsize::new(0);
static COPIED: AtomicUsize = AtomicUsize::new(0);

impl log::Log for Notes {
    fn enabled(&self, about: &log::Metadata) -> bool {
        about.level() <= log::Level::Warn || about.target() == "webgpu::apart"
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let text = record.args().to_string();
        match &*text {
            "A picture in memory of the card" => SHARED.fetch_add(1, Ordering::Relaxed),
            "A picture in main memory" => COPIED.fetch_add(1, Ordering::Relaxed),
            _ => {
                println!("{} {}: {text}", record.level(), record.target());
                0
            },
        };
    }

    fn flush(&self) {}
}

fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let lines = BufReader::new(stream.try_clone().unwrap()).lines();
            for line in lines {
                if line.is_ok_and(|line| line.is_empty()) {
                    break;
                }
            }
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\n\
                 Content-Length: {}\r\n\r\n{PAGE}",
                PAGE.len()
            );
        }
    });
    port
}

fn wait_until(servo: &Servo, what: &str, mut done: impl FnMut() -> bool) {
    // These machines draw without a graphics card, and translate each shader for the first time.
    let deadline = Instant::now() + Duration::from_secs(90);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(5));
    }
}

fn text(servo: &Servo, view: &WebView, script: &str) -> String {
    let answer = Rc::new(RefCell::new(None));
    let result = answer.clone();
    view.evaluate_javascript(script, move |value| *result.borrow_mut() = Some(value));
    wait_until(servo, script, || answer.borrow().is_some());
    match answer.take() {
        Some(Ok(JSValue::String(text))) => text,
        other => format!("{other:?}"),
    }
}

/// The processes with a graphics driver that this one has started.
fn graphics() -> Vec<u32> {
    let own = std::process::id();
    let output = if cfg!(windows) {
        let script = format!(
            "Get-CimInstance Win32_Process -Filter 'ParentProcessId = {own}' | \
             ForEach-Object {{ \"$($_.ProcessId) {own} $($_.CommandLine)\" }}"
        );
        Command::new("powershell").args(["-NoProfile", "-Command", &script]).output()
    } else {
        Command::new("/bin/ps").args(["-axww", "-o", "pid=,ppid=,command="]).output()
    };
    let output = output.unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains("--graphics-process"))
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let process = words.next()?.parse().ok()?;
            (words.next()?.parse() == Ok(own)).then_some(process)
        })
        .collect()
}

/// Whether the system refuses this process what the user may do.
#[cfg(target_os = "macos")]
fn is_locked_in(process: u32) -> bool {
    #[link(name = "sandbox")]
    unsafe extern "C" {
        fn sandbox_check(
            process: libc::pid_t,
            operation: *const std::ffi::c_char,
            kind: std::ffi::c_int,
            ...
        ) -> std::ffi::c_int;
    }
    // SAFETY: without a filter, which is 0, nothing else is read.
    let may = |operation: &std::ffi::CStr| unsafe {
        sandbox_check(process.cast_signed(), operation.as_ptr(), 0) == 0
    };
    // This process may, so the question is understood.
    let own = std::process::id().cast_signed();
    // SAFETY: as above.
    assert_eq!(unsafe { sandbox_check(own, c"network-outbound".as_ptr(), 0) }, 0);
    !may(c"network-outbound") && !may(c"process-fork") && !may(c"file-write-data")
}

/// Whether it is in an app container.
#[cfg(windows)]
fn is_locked_in(process: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TokenIsAppContainer};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let (mut token, mut is_inside, mut size) = (std::ptr::null_mut(), 0_u32, 0);
    // SAFETY: the sizes are those of the values, and both handles are closed once.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process);
        assert!(!process.is_null(), "{}", std::io::Error::last_os_error());
        let is_open = OpenProcessToken(process, TOKEN_QUERY, &mut token) != 0;
        assert!(is_open, "{}", std::io::Error::last_os_error());
        let into = (&raw mut is_inside).cast();
        let is_known = GetTokenInformation(token, TokenIsAppContainer, into, 4, &mut size) != 0;
        assert!(is_known, "{}", std::io::Error::last_os_error());
        CloseHandle(token);
        CloseHandle(process);
    }
    is_inside != 0
}

#[test]
fn webgpu_works_when_locked_in() {
    // On another computer than the one that has built it, the variable says where the browser is.
    if std::env::var_os("SANDERLING_CONTENT_PROGRAM").is_none() {
        // SAFETY: no other thread is running yet that reads them.
        unsafe {
            std::env::set_var("SANDERLING_CONTENT_PROGRAM", env!("CARGO_BIN_EXE_sanderling"));
        }
    }
    log::set_logger(&Notes).unwrap();
    log::set_max_level(log::LevelFilter::Debug);
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .opts(Opts { hard_fail: false, multiprocess: true, ..Opts::default() })
        .preferences(Preferences {
            dom_webgpu_enabled: true,
            ..sanderling::engine::preferences(true)
        })
        .build();
    let url = Url::parse(&format!("http://127.0.0.1:{}/", serve())).unwrap();
    let view = WebViewBuilder::new(&servo, context.clone()).url(url).build();

    wait_until(&servo, "the page", || {
        text(&servo, &view, "typeof state === 'string' ? state : ''") == "done"
    });
    let report = text(&servo, &view, "report.join('\\n')");
    println!("{report}");
    assert!(!report.contains("WRONG"), "{report}");

    // What the browser shows of it. Each corner has a color of its own, so that a picture that is
    // upside down or has its colors in another order is noticed.
    let mut last = Vec::new();
    wait_until(&servo, "the picture", || {
        view.paint();
        let all = servo::DeviceIntRect::from_size(servo::DeviceIntSize::new(300, 200));
        let Some(picture) = context.read_to_image(all) else {
            return false;
        };
        let corners = [(75, 50), (225, 50), (75, 150), (225, 150)];
        let colors: Vec<_> = corners.map(|(x, y)| picture.get_pixel(x, y).0).to_vec();
        let is_right = colors ==
            [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], [255, 255, 255, 255]];
        if colors != last {
            println!("shown: {colors:?}");
            last = colors;
        }
        is_right
    });

    // How they come for good: the first ones can be different.
    let count = || (SHARED.load(Ordering::Relaxed), COPIED.load(Ordering::Relaxed));
    let start = Instant::now();
    let mut before = count();
    let mut is_settled = false;
    wait_until(&servo, "more pictures", || {
        view.paint();
        if !is_settled && start.elapsed() > Duration::from_secs(1) {
            (is_settled, before) = (true, count());
        }
        is_settled && start.elapsed() > Duration::from_secs(3)
    });
    let (shared, copied) = (count().0 - before.0, count().1 - before.1);
    println!("in two seconds: {shared} pictures in memory of the card, {copied} copied");
    assert!(shared + copied > 0);
    if std::env::var_os("SANDERLING_WEBGL_COPY").is_some() {
        assert_eq!(shared, 0);
    }

    let processes = graphics();
    let [process] = processes[..] else {
        panic!("{processes:?}");
    };
    assert!(is_locked_in(process));
    assert_eq!(text(&servo, &view, "lost"), "");

    drop(view);
    wait_until(&servo, "the end of its process", || graphics().is_empty());
}
