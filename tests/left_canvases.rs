//! Checks that the browser gives back the memory of a page's canvases when the page is gone, also
//! if its process has ended without a word. All in one test, because a process can have only one
//! Servo.
#![cfg(target_os = "linux")]

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use std::{fs, thread};

use servo::{
    JSValue, Opts, Preferences, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext,
    WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(30);
const MIB: usize = 1024 * 1024;
/// How much each kind of canvas takes.
const TAKEN: usize = 160 * MIB;

/// The least memory seen since the browser came to rest. Some of the first pages' memory can go
/// later than that.
static LEAST: AtomicUsize = AtomicUsize::new(usize::MAX);

/// The path says what to make. The textures and the canvases have 4 MiB each. `/frame` keeps the
/// context of a frame that it removes.
const PAGE: &str = r#"<!DOCTYPE html><body><script>
const pixels = new Uint8Array(4 << 20).fill(9);
function makeWebGL() {
    const gl = document.createElement("canvas").getContext("webgl2");
    gl.textures = [];
    for (let i = 0; i < 40; i++) {
        gl.textures.push(gl.createTexture());
        gl.bindTexture(gl.TEXTURE_2D, gl.textures[i]);
        gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 1024, 1024, 0, gl.RGBA, gl.UNSIGNED_BYTE, pixels);
    }
    gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(4));
    return gl;
}
function make2D() {
    const contexts = [];
    for (let i = 0; i < 40; i++) {
        const canvas = document.createElement("canvas");
        canvas.width = canvas.height = 1024;
        contexts.push(canvas.getContext("2d"));
        contexts[i].fillRect(0, 0, 1024, 1024);
        contexts[i].getImageData(0, 0, 1, 1);
    }
    return contexts;
}
if (location.pathname === "/webgl") window.kept = makeWebGL();
if (location.pathname === "/drawing") {
    const canvas = document.createElement("canvas");
    canvas.width = canvas.height = 200;
    document.body.append(canvas);
    const gl = canvas.getContext("webgl2");
    let frames = 0;
    (function draw() {
        gl.clearColor(0, frames % 2, 1, 1);
        gl.clear(gl.COLOR_BUFFER_BIT);
        if (++frames == 20) document.title = "drawn";
        requestAnimationFrame(draw);
    })();
}
if (location.pathname === "/2d") window.kept = make2D();
if (location.pathname === "/frame") {
    const frame = document.createElement("iframe");
    frame.src = "/webgl";
    frame.onload = () => {
        window.kept = frame.contentWindow.kept;
        document.title = "ready";
    };
    document.body.append(frame);
} else if (location.pathname !== "/drawing")
    document.title = "ready";
</script>"#;

#[derive(Default)]
struct Page {
    title: RefCell<String>,
}

impl WebViewDelegate for Page {
    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        *self.title.borrow_mut() = title.unwrap_or_default();
    }

    fn notify_new_frame_ready(&self, view: WebView) {
        view.paint();
    }
}

fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            // Fails when the browser has closed the connection.
            let _ = answer(stream.unwrap());
        }
    });
    port
}

fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    while !lines.next().unwrap_or(Ok(String::new()))?.is_empty() {}
    let length = PAGE.len();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\nContent-Length: {length}\r\n\r\n{PAGE}"
    )
}

fn wait_until(servo: &Servo, what: &str, is_done: impl Fn() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !is_done() {
        let memory = memory();
        LEAST.fetch_min(memory, Ordering::Relaxed);
        let memory = memory / MIB;
        assert!(Instant::now() < deadline, "timed out: {what}, {memory} MiB");
        servo.spin_event_loop();
        thread::sleep(Duration::from_millis(1));
    }
}

/// Of this process and the one that draws for all pages. The driver has textures in memory that
/// counts as shared.
fn memory() -> usize {
    let graphics = page_processes().into_iter().filter(|process| {
        let arguments = fs::read(format!("/proc/{process}/cmdline")).unwrap_or_default();
        String::from_utf8_lossy(&arguments).contains("--graphics-process")
    });
    let resident = |process: &str| {
        let status = fs::read_to_string(format!("/proc/{process}/status")).unwrap_or_default();
        let resident = status.lines().find_map(|line| line.strip_prefix("VmRSS:"))?;
        let kib = resident.trim().trim_end_matches(" kB");
        kib.parse::<usize>().ok()
    };
    let all = graphics.chain(["self".to_owned()]);
    all.filter_map(|process| resident(&process)).sum::<usize>() * 1024
}

/// How many pictures of canvases, which come from Vulkan, are in this process.
fn shared_pictures() -> usize {
    let maps = fs::read_to_string("/proc/self/maps").unwrap();
    maps.matches("/memfd:llvmpipe memory fd").count()
}

/// All but the one that talks to servers, which stays.
fn page_processes() -> Vec<String> {
    let threads = fs::read_dir("/proc/self/task").unwrap();
    let children = threads
        .filter_map(|thread| fs::read_to_string(thread.ok()?.path().join("children")).ok())
        .collect::<String>();
    children
        .split_whitespace()
        .filter(|process| {
            let arguments = fs::read(format!("/proc/{process}/cmdline")).unwrap_or_default();
            !String::from_utf8_lossy(&arguments).contains("--network-process")
        })
        .map(str::to_owned)
        .collect()
}

#[test]
fn canvases_go_with_their_page() {
    // SAFETY: no other thread is running yet that reads it.
    unsafe {
        std::env::set_var(
            "SANDERLING_CONTENT_PROGRAM",
            env!("CARGO_BIN_EXE_sanderling"),
        );
    }
    let port = serve();
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .opts(Opts {
            // Otherwise the browser ends with the page that crashes.
            hard_fail: false,
            ..Opts::default()
        })
        .preferences(Preferences {
            dom_webgl2_enabled: true,
            network_http_proxy_uri: String::new(),
            network_https_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .build();
    let open_until = |path: &str, title: &str| {
        let page = Rc::new(Page::default());
        let view = WebViewBuilder::new(&servo, context.clone())
            .delegate(page.clone())
            .url(Url::parse(&format!("http://127.0.0.1:{port}/{path}")).unwrap())
            .build();
        wait_until(&servo, path, || *page.title.borrow() == title);
        view
    };
    let open = |path: &str| open_until(path, "ready");
    // The context lives on after its last page, as a window's does after a pop-up. The pictures
    // that the painter had there must not. OpenGL itself keeps one or two that it drew last.
    for _ in 0..4 {
        let view = open_until("drawing", "drawn");
        assert_ne!(shared_pictures(), 0, "nothing was shared");
        drop(view);
    }
    wait_until(&servo, "the pictures' end", || shared_pictures() <= 3);

    // What stays for the next page is there from now on.
    drop([open("webgl"), open("2d")]);
    wait_until(&servo, "the end of both", || page_processes().is_empty());
    let until = Instant::now() + Duration::from_secs(1);
    wait_until(&servo, "some rest", || Instant::now() > until);
    LEAST.store(memory(), Ordering::Relaxed);
    let before = || LEAST.load(Ordering::Relaxed);
    let wait_until_taken = || {
        wait_until(&servo, "canvases", || memory() > before() + TAKEN * 3 / 4);
    };
    let check_all_is_back = |what: &str| {
        wait_until(&servo, what, || memory() < before() + TAKEN / 2);
    };

    for path in ["webgl", "2d"] {
        let view = open(path);
        wait_until_taken();
        drop(view);
        check_all_is_back(&format!("the memory of a closed page, {path}"));

        let _view = open(path);
        wait_until_taken();
        let killed = Command::new("kill")
            .arg("-9")
            .args(page_processes())
            .status();
        assert!(killed.unwrap().success());
        check_all_is_back(&format!("the memory of a crashed page, {path}"));
    }

    // A page still has the context of a frame that is gone, and can go on asking.
    let view = open("frame");
    wait_until_taken();
    let ask = |script: &str| {
        let answer = Rc::new(RefCell::new(None));
        let result = answer.clone();
        view.evaluate_javascript(script, move |value| *result.borrow_mut() = Some(value));
        wait_until(&servo, script, || answer.borrow().is_some());
        answer.take().unwrap().unwrap()
    };
    ask("document.querySelector('iframe').remove()");
    check_all_is_back("the memory of a removed frame");
    let still_asks = "kept.clear(kept.COLOR_BUFFER_BIT); kept.isTexture(kept.textures[0]);
        kept.readPixels(0, 0, 1, 1, kept.RGBA, kept.UNSIGNED_BYTE, new Uint8Array(4));
        kept.getParameter(kept.MAX_TEXTURE_SIZE) > 0";
    assert_eq!(ask(still_asks), JSValue::Boolean(true));
    check_all_is_back("the memory of a removed frame, after questions");
}
