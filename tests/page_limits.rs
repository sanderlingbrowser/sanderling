//! Checks what pages, and pages in frames, may not do or learn: the full screen, `fetchLater` and
//! requests that stop the page by `allow` and `Permissions-Policy`, how much may be sent after the
//! end of a page, and the sizes of files of other sites. Each site has a process of its own.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Opts, Preferences, RenderingContext, ServoBuilder, SoftwareRenderingContext, WebView,
    WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(30);

/// 5000 times the letter a.
const PACKED: [u8; 41] = [
    31, 139, 8, 0, 0, 0, 0, 0, 2, 255, 237, 193, 49, 1, 0, 0, 0, 194, 160, 172, 235, 95, 194, 20,
    126, 64, 1, 0, 0, 0, 0, 111, 3, 118, 89, 244, 76, 136, 19, 0, 0,
];

/// Says what it may use, and makes the frames that its address asks for.
const FRAMES: &str = r#"<!DOCTYPE html><title>loading</title><body><script>
const { name, frames } = JSON.parse(decodeURIComponent(location.hash.slice(1)));
// How many KiB it may send later, roughly.
function later() {
    for (const size of [60, 6]) {
        const controller = new AbortController();
        try {
            fetchLater("/late", { method: "POST", body: "a".repeat(size * 1024), signal: controller.signal });
            controller.abort();
            return size;
        } catch (error) {
            if (error.name != "QuotaExceededError") return error.name;
        }
    }
    return 0;
}
addEventListener("error", ({ message }) => document.title = message);
const results = [];
let left = 1;
const tell = (all) => {
    results.push(...all);
    if (--left) return void (document.title = `${left} left: ` + results.join("; "));
    results.sort();
    if (parent == window) document.title = "done: " + results.join("; ");
    else parent.postMessage(results, "*");
};
addEventListener("message", ({ data }) => tell(data));
for (const { at, path, attributes, ...inner } of frames ?? []) {
    left++;
    const frame = document.createElement("iframe");
    for (const name in attributes) frame.setAttribute(name, attributes[name]);
    frame.src = `${at}${path ?? "/frames"}?${inner.name}#` + encodeURIComponent(JSON.stringify(inner));
    document.body.append(frame);
}
tell([`${name} ${document.fullscreenEnabled} ${later()}`]);
</script>"#;

/// Sends and loads files, and shows what comes of it.
const FILES: &str = r#"<!DOCTYPE html><title>loading</title><body><script>
const other = decodeURIComponent(location.hash.slice(1));
const results = [];
const post = (path, size) =>
    fetch(path, { method: "POST", keepalive: true, body: new Uint8Array(size) })
        .then((answer) => answer.text(), (error) => error.name);
const entry = (url) => new Promise((resolve) => {
    new PerformanceObserver((list, observer) => {
        const found = list.getEntriesByName(url)[0];
        if (!found) return;
        observer.disconnect();
        resolve(found);
    }).observe({ type: "resource", buffered: true });
});
let number = 0;
async function sizes(from, options) {
    const url = new URL(from + "&" + number++, location.href).href;
    await fetch(url, options).then((answer) => answer.arrayBuffer());
    const found = await entry(url);
    const { encodedBodySize, decodedBodySize, transferSize, responseStart, requestStart } = found;
    const time = responseStart == 0 ? "no time" : responseStart >= requestStart ? "time" : "wrong time";
    results.push(`${encodedBodySize} ${decodedBodySize} ${transferSize} ${time}`);
}
(async () => {
    for (const size of [1, 65536, 65537, 1048576]) results.push(await post("/sent", size));
    // The second does not fit beside the first, and does after it.
    results.push((await Promise.all([post("/slow", 40000), post("/sent", 40000)])).join(" "));
    results.push(await post("/sent", 40000));
    await sizes("/file?");
    await sizes("/file?packed");
    await sizes(other + "/file?", { mode: "no-cors" });
    await sizes(other + "/file?timing", { mode: "no-cors" });
    await sizes(other + "/file?cors");
    await sizes(other + "/file?cors&timing");
    await sizes(other + "/file?cors&timing&packed");
    document.title = "done: " + results.join("; ");
})().catch((error) => document.title = "done: " + error);
</script>"#;

/// Asks for a file in the way that stops the page, and lets a frame do so too.
const SYNC: &str = r#"<!DOCTYPE html><title>loading</title><body><script>
const ask = () => {
    const request = new XMLHttpRequest();
    request.open("GET", "/file", false);
    try {
        request.send();
        return request.status;
    } catch (error) {
        return error.name;
    }
};
if (parent != window) parent.postMessage(ask(), "*");
else {
    addEventListener("message", ({ data }) => document.title = `done: ${ask()}; ${data}`);
    const frame = document.createElement("iframe");
    [frame.src, frame.allow] = JSON.parse(decodeURIComponent(location.hash.slice(1)));
    document.body.append(frame);
}
</script>"#;

fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                let _ = reader.read_line(&mut first);
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) < 3 {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut sent = vec![0; length];
                let _ = reader.read_exact(&mut sent);
                let address = first.split(' ').nth(1).unwrap_or_default();
                let mut headers = String::new();
                let body = match address.split('?').next().unwrap_or_default() {
                    "/frames" => FRAMES.as_bytes().to_vec(),
                    "/none" => {
                        headers += "Permissions-Policy: fullscreen=(), deferred-fetch=(), \
                                    deferred-fetch-minimal=()\r\n";
                        FRAMES.as_bytes().to_vec()
                    }
                    "/policy" => {
                        headers += "Content-Security-Policy: default-src 'unsafe-inline'\r\n";
                        FRAMES.as_bytes().to_vec()
                    }
                    "/sync" => SYNC.as_bytes().to_vec(),
                    "/no-sync" => {
                        headers += "Permissions-Policy: sync-xhr=()\r\n";
                        SYNC.as_bytes().to_vec()
                    }
                    "/files" => FILES.as_bytes().to_vec(),
                    "/file" if address.contains("packed") => {
                        headers += "Content-Encoding: gzip\r\n";
                        PACKED.to_vec()
                    }
                    "/file" => vec![b'a'; 1000],
                    path => {
                        if path == "/slow" {
                            thread::sleep(Duration::from_millis(1500));
                        }
                        length.to_string().into_bytes()
                    }
                };
                if address.contains("cors") {
                    headers += "Access-Control-Allow-Origin: *\r\n";
                }
                if address.contains("timing") {
                    headers += "Timing-Allow-Origin: *\r\n";
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html\r\n{headers}\
                     Content-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            });
        }
    });
    port
}

struct Delegate;

impl WebViewDelegate for Delegate {
    fn show_console_message(&self, _: WebView, _: servo::ConsoleLogLevel, message: String) {
        println!("{message}");
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
}

#[test]
fn pages_keep_to_their_limits() {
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
        .preferences(Preferences::default())
        .build();
    let (own, other) = (serve(), serve());
    // A page of the same site, and one of another, which is in another process.
    let [own, near, far] = [
        format!("http://127.0.0.1:{own}"),
        format!("http://127.0.0.1:{other}"),
        format!("http://localhost:{other}"),
    ];
    let open = |path: &str, fragment: &str| {
        let mut url = Url::parse(&format!("{own}{path}")).unwrap();
        url.set_fragment(Some(fragment));
        let view = WebViewBuilder::new(&servo, context.clone())
            .url(url)
            .delegate(Rc::new(Delegate))
            .build();
        let start = Instant::now();
        loop {
            servo.spin_event_loop();
            let title = view.page_title().unwrap_or_default();
            if let Some(results) = title.strip_prefix("done: ") {
                return results.split("; ").map(str::to_owned).collect::<Vec<_>>();
            }
            assert!(start.elapsed() < TIMEOUT, "{path}: {title}");
            thread::sleep(Duration::from_millis(2));
        }
    };

    let sandbox = "allow-scripts";
    let frames = serde_json::json!([
        { "name": "a-own", "at": own },
        { "name": "b-near", "at": near },
        { "name": "c-far", "at": far },
        { "name": "d-allow", "at": far,
          "attributes": { "allow": "fullscreen; deferred-fetch" } },
        { "name": "e-old", "at": far, "attributes": { "allowfullscreen": "" } },
        { "name": "f-both", "at": far,
          "attributes": { "allowfullscreen": "", "allow": "fullscreen 'none'" } },
        { "name": "g-sandbox", "at": own, "attributes": { "sandbox": sandbox }, "frames": [
            // Its policy is checked against the page around it, which has no address as its origin.
            { "name": "k-policy", "at": own, "path": "/policy" },
        ] },
        { "name": "h-nothing", "at": far,
          "attributes": { "allow": "deferred-fetch-minimal 'none'" } },
        { "name": "i-outer", "at": far, "frames": [
            // Only the page of the tab hands out the small amount.
            { "name": "j-inner", "at": own, "attributes": { "allowfullscreen": "" } },
        ] },
    ]);
    let page = serde_json::json!({ "name": "top", "frames": frames }).to_string();
    assert_eq!(
        open("/frames", &page),
        [
            "a-own true 60",
            "b-near false 6",
            "c-far false 6",
            "d-allow true 60",
            "e-old true 6",
            "f-both false 6",
            "g-sandbox false 6",
            "h-nothing false 0",
            "i-outer false 6",
            "j-inner false 0",
            "k-policy false 0",
            "top true 60",
        ]
    );
    let none: Vec<_> = open("/none", &page)
        .into_iter()
        .filter(|result| !result.ends_with(" false 0"))
        .collect();
    assert_eq!(none, [] as [String; 0]);

    for (path, allow, results) in [
        ("/sync", "", ["200", "200"]),
        ("/sync", "sync-xhr 'none'", ["200", "NetworkError"]),
        ("/no-sync", "sync-xhr *", ["NetworkError", "NetworkError"]),
    ] {
        let fragment = serde_json::json!([format!("{far}/sync"), allow]).to_string();
        assert_eq!(open(path, &fragment), results, "{path} {allow}");
    }

    for at in [&near, &far] {
        assert_eq!(
            open("/files", at),
            [
                "1",
                "65536",
                "TypeError",
                "TypeError",
                "40000 TypeError",
                "40000",
                "1000 1000 1300 time",
                "41 5000 341 time",
                // Another site has not allowed it.
                "0 0 0 no time",
                // It has, but a page cannot read this answer.
                "0 0 300 time",
                "0 0 0 no time",
                "1000 1000 1300 time",
                "41 5000 341 time",
            ]
        );
    }
}
