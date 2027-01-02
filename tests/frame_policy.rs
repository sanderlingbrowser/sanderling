//! Checks which frames may use cameras, microphones and screens: what `allow` and
//! `Permissions-Policy` say, for frames of other sites, which have processes of their own, too.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use embedder_traits::capture::CaptureKind;
use servo::{
    CaptureRequest, Opts, Preferences, RenderingContext, ServoBuilder, SoftwareRenderingContext,
    WebView, WebViewBuilder, WebViewDelegate,
};
use servo_url::ImmutableOrigin;
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(40);

/// Says what it may use, and makes the frames that its address asks for: `name~attributes~address`,
/// where the address can have such frames again. The names lead to it from the page.
const PAGE: &str = r#"<!DOCTYPE html><title>loading</title><body><script>
const { name, frames, asks } = JSON.parse(decodeURIComponent(location.hash.slice(1)));
const devices = navigator.mediaDevices;
const refusal = (promise) => promise.then(() => "none", (error) => error.name + ": " + error.message);
async function look() {
    const has = [];
    for (const name of ["camera", "microphone"]) {
        const { state } = await navigator.permissions.query({ name });
        if (state != "denied") has.push(name + "=" + state);
    }
    // The browser refuses all in this test. Those that the policy stops do not get that far.
    if (asks) {
        await refusal(devices.getUserMedia({ video: true }));
        await refusal(devices.getUserMedia({ audio: true }));
    }
    return name + ": " + has.join(" ");
}
const results = [];
let left = 1;
const tell = (all) => {
    results.push(...all);
    if (--left) return;
    results.sort();
    if (parent == window) document.title = results.join("; ");
    else parent.postMessage(results, "*");
};
addEventListener("message", ({ data }) => tell(data));
for (const { allow, port, path = "/", ...inner } of frames ?? []) {
    left++;
    const frame = document.createElement("iframe");
    if (allow != null) frame.allow = allow;
    frame.src = `http://127.0.0.1:${port}${path}?${encodeURIComponent(inner.name)}#` + encodeURIComponent(JSON.stringify(inner));
    document.body.append(frame);
}
look().then((result) => tell([result]));
</script>"#;

/// Pages at `/none` say themselves that nobody gets the camera.
fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let first = lines.next().and_then(Result::ok).unwrap_or_default();
                while lines
                    .next()
                    .is_some_and(|line| line.is_ok_and(|line| !line.is_empty()))
                {}
                let policy = match first.contains("/none") {
                    true => "Permissions-Policy: camera=(), fullscreen=*\r\n",
                    false => "",
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\n{policy}\
                     Content-Length: {}\r\n\r\n{PAGE}",
                    PAGE.len()
                );
            });
        }
    });
    port
}

#[derive(Default)]
struct Asked {
    captures: RefCell<Vec<String>>,
}

impl WebViewDelegate for Asked {
    fn show_console_message(&self, _: WebView, _: servo::ConsoleLogLevel, message: String) {
        println!("{message}");
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }

    fn capture_permission(
        &self,
        _: WebView,
        _: ImmutableOrigin,
        kind: CaptureKind,
    ) -> Option<bool> {
        match kind {
            CaptureKind::Camera => Some(true),
            _ => None,
        }
    }

    fn request_capture(&self, _: WebView, request: CaptureRequest) {
        self.captures
            .borrow_mut()
            .push(request.origin.ascii_serialization().into_owned());
    }
}

#[test]
fn frames_use_what_they_are_allowed() {
    // SAFETY: no other thread is running yet that reads it.
    unsafe {
        std::env::set_var(
            "SANDERLING_CONTENT_PROGRAM",
            env!("CARGO_BIN_EXE_sanderling"),
        );
    }
    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap());
    context.make_current().unwrap();
    let servo = ServoBuilder::default()
        .opts(Opts {
            hard_fail: false,
            multiprocess: true,
            ..Opts::default()
        })
        .preferences(Preferences {
            dom_webrtc_enabled: true,
            dom_permissions_enabled: true,
            ..Preferences::default()
        })
        .build();
    let [own, other, third] = [serve(), serve(), serve()];
    let open = |path: &str, frames: serde_json::Value| {
        let asked = Rc::new(Asked::default());
        let page = serde_json::json!({ "name": "top", "frames": frames }).to_string();
        let mut url = Url::parse(&format!("http://127.0.0.1:{own}{path}")).unwrap();
        url.set_fragment(Some(&page));
        let view = WebViewBuilder::new(&servo, context.clone())
            .url(url)
            .delegate(asked.clone())
            .build();
        let start = Instant::now();
        loop {
            servo.spin_event_loop();
            let title = view.page_title().unwrap_or_default();
            if title.contains("top:") {
                let captures = asked.captures.take();
                return (
                    title.split("; ").map(str::to_owned).collect::<Vec<_>>(),
                    captures,
                );
            }
            assert!(start.elapsed() < TIMEOUT, "{path}: {title}");
            thread::sleep(Duration::from_millis(2));
        }
    };

    let both = "camera=granted microphone=prompt";
    let (states, captures) = open(
        "/",
        serde_json::json!([
            { "name": "a own", "port": own },
            { "name": "b own without", "port": own, "allow": "camera 'none'" },
            { "name": "c other", "port": other, "asks": true },
            { "name": "d camera", "port": other, "allow": "camera", "asks": true },
            { "name": "e both", "port": other, "allow": "camera *; microphone 'src'" },
            { "name": "f of a third", "port": other,
              "allow": format!("camera http://127.0.0.1:{third}") },
            { "name": "g with frames", "port": other, "allow": "camera; microphone", "frames": [
                { "name": "h inner", "port": third },
                { "name": "i inner", "port": third, "allow": "microphone" },
            ] },
            { "name": "j without", "port": other, "frames": [
                { "name": "k inner", "port": third, "allow": "camera; microphone", "asks": true },
                // Back at the page's own site, which does not help.
                { "name": "l inner", "port": own, "allow": "camera; microphone" },
            ] },
        ]),
    );
    assert_eq!(
        states,
        [
            format!("a own: {both}"),
            "b own without: microphone=prompt".into(),
            "c other: ".into(),
            "d camera: camera=granted".into(),
            format!("e both: {both}"),
            "f of a third: ".into(),
            format!("g with frames: {both}"),
            "h inner: ".into(),
            "i inner: microphone=prompt".into(),
            "j without: ".into(),
            "k inner: ".into(),
            "l inner: ".into(),
            format!("top: {both}"),
        ]
    );
    // Only what is allowed gets as far as the browser: the camera of "d".
    assert_eq!(captures, [format!("http://127.0.0.1:{other}")]);

    let (states, _) = open(
        "/none",
        serde_json::json!([
            { "name": "a own", "port": own },
            { "name": "b other", "port": other, "allow": "camera; microphone" },
        ]),
    );
    assert_eq!(
        states,
        [
            "a own: microphone=prompt",
            "b other: microphone=prompt",
            "top: microphone=prompt",
        ]
    );
}
