//! Service workers as pages and servers see them: install and control, answers to requests, updates,
//! messages, the separation of sites, and that a broken worker does not make a site unreachable.
//!
//! Each browser is a process of its own, because a process can have only one Servo. It keeps nothing
//! apart from its folder, so all tests can run at once.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use servo::{
    Opts, Preferences, RenderingContext, Servo, ServoBuilder, Sites, SoftwareRenderingContext,
    WebView, WebViewBuilder, WebViewDelegate,
};
use url::Url;
use winit::dpi::PhysicalSize;

/// Long, because all tests run at once. Also what a page may take that a broken worker holds up.
const TIMEOUT: Duration = Duration::from_secs(45);

const HERE: &str = "127.0.0.1";
/// Another site on the same server.
const THERE: &str = "localhost";

/// Which part of a test the process is for, where its server is, and its folder.
const PART: &str = "SANDERLING_TEST_PART";
const PORT: &str = "SANDERLING_TEST_PORT";
const FOLDER: &str = "SANDERLING_TEST_FOLDER";
/// After how long without work the browser stops a worker.
const IDLE: &str = "SANDERLING_WORKER_IDLE_MS";

const HTML: &str = "text/html";
const JS: &str = "text/javascript";
const TEXT: &str = "text/plain";

/// `first` is what controlled the page when its first script ran.
const PAGE: &str = r#"<!DOCTYPE html><title>loading</title><script>
const path = address => { const url = new URL(address); return url.pathname + url.search; };
const container = navigator.serviceWorker;
const first = container.controller && path(container.controller.scriptURL);
const once = (target, name) => new Promise(done => target.addEventListener(name, done, { once: true }));
let changes = 0;
container.addEventListener("controllerchange", () => changes++);
const text = (address, options) => fetch(address, options).then(answer => answer.text());
const wait = time => new Promise(done => setTimeout(done, time));
const errorOf = action => new Promise(done => done(action())).then(() => "none", error => error.name);
const state = (worker, wanted) => new Promise(done => {
    const look = () => worker.state === wanted && done(worker);
    worker.addEventListener("statechange", look);
    look();
});
// For workers that take over at once.
const start = async (script, options) => {
    const changed = container.controller ? null : once(container, "controllerchange");
    const registration = await container.register(script, options);
    await changed;
    return registration;
};
// Asks a worker through a channel.
const send = (worker, data) => new Promise(done => {
    const { port1, port2 } = new MessageChannel();
    port1.onmessage = event => done(event.data);
    worker.postMessage(data, [port2]);
});
// A frame does what the page around it says.
const inFrame = script => new Promise((done, fail) => {
    const { port1, port2 } = new MessageChannel();
    port1.onmessage = ({ data }) => data.error ? fail(new Error(data.error)) : done(data.value);
    frames[0].postMessage(script, "*", [port2]);
});
if (parent !== self) onmessage = async ({ data, ports }) => {
    try { ports[0].postMessage({ value: await eval(`(async () => {${data}})()`) }); }
    catch (error) { ports[0].postMessage({ error: String(error) }); }
};
onload = () => document.title = `ready ${Math.random()}`;
</script><body>"#;

/// The start of most workers: they do not wait, and control the pages that are open.
const AT_ONCE: &str = r#"
addEventListener("install", () => skipWaiting());
addEventListener("activate", event => event.waitUntil(clients.claim()));
"#;

/// 7 × 5 pixels.
const PICTURE: &[u8] =
    b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0\x07\0\0\0\x05\x08\0\0\0\0\xac\xf1\xa9\x04\
    \0\0\0\x0eIDAT\x78\xda\x63\x70\x80\0\x06\x02\x34\0\xaf\x28\x08\xc1\x4b\xbd\x04\xc8\
    \0\0\0\0IEND\xae\x42\x60\x82";

#[derive(Clone, Default)]
struct File {
    status: u16,
    kind: String,
    headers: String,
    body: Vec<u8>,
}

struct Request {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

/// Has files that tests can change, and some addresses that do more, see [`Server::answer`].
struct Server {
    port: u16,
    files: Mutex<HashMap<String, File>>,
    asked: Mutex<Vec<Request>>,
    /// Whether `/slow` may send its end.
    may_end: Mutex<bool>,
    changed: Condvar,
    is_stopped: Mutex<bool>,
    listening: Mutex<Option<thread::JoinHandle<()>>>,
}

impl Server {
    fn new() -> Arc<Self> {
        let listener = TcpListener::bind((HERE, 0)).unwrap();
        let server = Arc::new(Self {
            port: listener.local_addr().unwrap().port(),
            files: Mutex::default(),
            asked: Mutex::default(),
            may_end: Mutex::default(),
            changed: Condvar::new(),
            is_stopped: Mutex::default(),
            listening: Mutex::default(),
        });
        server.put("/", HTML, PAGE);
        let own = server.clone();
        let listening = thread::spawn(move || {
            for stream in listener.incoming() {
                if *own.is_stopped.lock().unwrap() {
                    return;
                }
                let server = own.clone();
                // Fails when the browser closes the connection early.
                thread::spawn(move || stream.and_then(|stream| server.answer(stream)));
            }
        });
        *server.listening.lock().unwrap() = Some(listening);
        server
    }

    fn put(&self, path: &str, kind: &str, body: impl AsRef<[u8]>) {
        self.put_with(path, kind, "", body);
    }

    /// The lines of the headers end with `\r\n`.
    fn put_with(&self, path: &str, kind: &str, headers: &str, body: impl AsRef<[u8]>) {
        let file = File {
            status: 200,
            kind: kind.to_owned(),
            headers: headers.to_owned(),
            body: body.as_ref().to_vec(),
        };
        self.files.lock().unwrap().insert(path.to_owned(), file);
    }

    /// Nothing listens on the port afterwards.
    fn stop(&self) {
        *self.is_stopped.lock().unwrap() = true;
        // So that it looks.
        let _ = TcpStream::connect((HERE, self.port));
        let listening = self.listening.lock().unwrap().take();
        listening.unwrap().join().unwrap();
        assert!(TcpStream::connect((HERE, self.port)).is_err());
    }

    fn times(&self, path: &str) -> usize {
        let asked = self.asked.lock().unwrap();
        asked.iter().filter(|request| request.path == path).count()
    }

    fn forget(&self) {
        self.asked.lock().unwrap().clear();
    }

    fn at(&self, host: &str, path: &str) -> String {
        format!("http://{host}:{}{path}", self.port)
    }

    fn answer(&self, mut stream: TcpStream) -> std::io::Result<()> {
        let Some(request) = read(&mut stream)? else {
            return Ok(());
        };
        let path = request.path.clone();
        let shown = format!(
            "{} {} {}",
            request.method,
            request.headers.get("x-sent").map_or("-", |sent| sent),
            request.body
        );
        let is_range = request
            .headers
            .get("range")
            .is_some_and(|range| range == "bytes=1-2");
        self.asked.lock().unwrap().push(request);
        match &*path {
            // What the server has been sent.
            "/echo" | "/echo?passed" => write_file(&mut stream, 200, TEXT, "", shown.as_bytes()),
            "/range" | "/range?passed" if is_range => {
                let headers = "Content-Range: bytes 1-2/5\r\n";
                write_file(&mut stream, 206, TEXT, headers, b"bc")
            }
            "/moved.js" => write_file(&mut stream, 302, JS, "Location: /worker.js\r\n", b""),
            // Its end comes only after somebody has asked for `/end`.
            "/slow" => {
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/plain\r\n\
                     Transfer-Encoding: chunked\r\n\r\n5\r\nstart\r\n"
                )?;
                let may_end = self.may_end.lock().unwrap();
                let (mut may_end, _) = (self.changed)
                    .wait_timeout_while(may_end, TIMEOUT, |may_end| !*may_end)
                    .unwrap();
                *may_end = false;
                write!(stream, "4\r\n end\r\n0\r\n\r\n")
            }
            "/end" => {
                *self.may_end.lock().unwrap() = true;
                self.changed.notify_all();
                write_file(&mut stream, 200, TEXT, "", b"")
            }
            _ => {
                let file = self.files.lock().unwrap().get(&path).cloned();
                let file = file.unwrap_or(File {
                    status: 404,
                    ..File::default()
                });
                write_file(
                    &mut stream,
                    file.status,
                    &file.kind,
                    &file.headers,
                    &file.body,
                )
            }
        }
    }
}

fn read(stream: &mut TcpStream) -> std::io::Result<Option<Request>> {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let mut words = first.split(' ');
    let (Some(method), Some(path)) = (words.next(), words.next()) else {
        return Ok(None);
    };
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let Some((name, value)) = line.trim_end().split_once(": ") else {
            break;
        };
        headers.insert(name.to_lowercase(), value.to_owned());
    }
    let mut body = Vec::new();
    if headers.contains_key("transfer-encoding") {
        // In parts, each with its length in a line before it.
        loop {
            let mut line = String::new();
            reader.read_line(&mut line)?;
            let length = usize::from_str_radix(line.trim_end(), 16).unwrap_or(0);
            let start = body.len();
            body.resize(start + length, 0);
            reader.read_exact(&mut body[start..])?;
            reader.read_line(&mut String::new())?;
            if length == 0 {
                break;
            }
        }
    } else {
        let length = headers
            .get("content-length")
            .and_then(|length| length.parse().ok());
        body.resize(length.unwrap_or(0), 0);
        reader.read_exact(&mut body)?;
    }
    Ok(Some(Request {
        method: method.to_owned(),
        path: path.to_owned(),
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    }))
}

fn write_file(
    stream: &mut TcpStream,
    status: u16,
    kind: &str,
    headers: &str,
    body: &[u8],
) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status} OK\r\nConnection: close\r\nContent-Type: {kind}\r\n\
         Content-Length: {}\r\n{headers}\r\n",
        body.len()
    )?;
    stream.write_all(body)
}

/// Runs this part of a test, which is the function that calls this, in a process of its own.
/// Returns whether this is that process.
fn is_part(test: &str, part: &str, settings: &[(&str, &str)]) -> bool {
    if let Ok(wanted) = std::env::var(PART) {
        return wanted == part;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture", "--include-ignored"])
        .env(PART, part)
        .env(
            "SANDERLING_CONTENT_PROGRAM",
            env!("CARGO_BIN_EXE_sanderling"),
        )
        .envs(settings.iter().copied())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{part}:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

/// For a test that needs only one browser, with a server in the same process.
fn alone(test: &str, settings: &[(&str, &str)], run: impl FnOnce(&Browser, &Server)) {
    if is_part(test, "alone", settings) {
        run(&Browser::new(None), &Server::new());
    }
}

/// A folder that is gone at the end of the test.
struct Folder(PathBuf);

impl Folder {
    fn new(test: &str) -> Self {
        let name = format!("sanderling-workers-{test}-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Remembers the title, which is how pages answer, and how often one was asked.
#[derive(Default)]
struct Page(RefCell<String>, Cell<u32>);

impl WebViewDelegate for Page {
    fn notify_page_title_changed(&self, _: WebView, title: Option<String>) {
        self.0.replace(title.unwrap_or_default());
    }

    fn notify_new_frame_ready(&self, view: WebView) {
        view.paint();
    }
}

struct Browser {
    servo: Servo,
    context: Rc<dyn RenderingContext>,
}

impl Browser {
    /// Without a folder it is like a private window: all of it is only in memory.
    fn new(folder: Option<&Path>) -> Self {
        let context = SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap();
        context.make_current().unwrap();
        let servo = ServoBuilder::default()
            .opts(Opts {
                config_dir: folder.map(Path::to_owned),
                multiprocess: true,
                hard_fail: false,
                ..Opts::default()
            })
            .preferences(Preferences {
                network_http_proxy_uri: String::new(),
                network_https_proxy_uri: String::new(),
                ..sanderling::engine::preferences(false)
            })
            .build();
        Self {
            servo,
            context: Rc::new(context),
        }
    }

    fn wait_until(&self, what: &str, mut is_done: impl FnMut() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !is_done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            self.servo.spin_event_loop();
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn open(&self, address: &str) -> Tab<'_> {
        let page = Rc::new(Page::default());
        let view = WebViewBuilder::new(&self.servo, self.context.clone())
            .delegate(page.clone())
            .url(Url::parse(address).unwrap())
            .build();
        let tab = Tab {
            browser: self,
            page,
            view,
        };
        tab.wait_for_page(address);
        tab
    }
}

struct Tab<'a> {
    browser: &'a Browser,
    page: Rc<Page>,
    view: WebView,
}

impl Tab<'_> {
    fn wait_for_page(&self, what: &str) {
        let title = &self.page.0;
        self.browser
            .wait_until(what, || title.borrow().starts_with("ready"));
    }

    fn load(&self, address: &str) {
        self.page.0.take();
        self.view.load(Url::parse(address).unwrap());
        self.wait_for_page(address);
    }

    fn reload(&self) {
        self.page.0.take();
        self.view.reload();
        self.wait_for_page("the page again");
    }

    /// Runs the inside of an async function in the page and returns its result as JSON.
    fn ask(&self, script: &str) -> String {
        let number = self.page.1.get() + 1;
        self.page.1.set(number);
        let start = format!("{number} ");
        self.view.evaluate_javascript(
            format!(
                "(async () => {{{script}}})().then(
                    value => document.title = '{number} answer ' + JSON.stringify(value ?? null),
                    error => document.title = `{number} error ${{error}} ${{error?.stack}}`);"
            ),
            |_| (),
        );
        self.browser
            .wait_until(script, || self.page.0.borrow().starts_with(&start));
        let title = self.page.0.take();
        let answer = title[start.len()..].strip_prefix("answer ");
        answer
            .unwrap_or_else(|| panic!("{title} in {script}"))
            .to_owned()
    }
}

#[track_caller]
fn check(tab: &Tab, script: &str, expected: &str) {
    assert_eq!(tab.ask(script), expected, "{script}");
}

#[test]
fn a_worker_is_installed_and_controls() {
    alone(
        "a_worker_is_installed_and_controls",
        &[],
        |browser, server| {
            server.put("/a.txt", TEXT, "a");
            server.put("/b.txt", TEXT, "b");
            server.put(
                "/worker.js",
                JS,
                r#"
            addEventListener("install", event => event.waitUntil(
                caches.open("files").then(cache => cache.addAll(["/a.txt", "/b.txt"]))));
            addEventListener("activate", event => event.waitUntil(clients.claim()));
            addEventListener("fetch", event => event.respondWith(
                caches.match(event.request).then(found => found ?? fetch(event.request))));"#,
            );
            let tab = browser.open(&server.at(HERE, "/"));
            check(&tab, "return first", "null");
            check(
                &tab,
                r#"const changed = once(container, "controllerchange");
            const registration = await container.register("/worker.js");
            const worker = registration.installing;
            const states = [worker.state];
            worker.onstatechange = () => states.push(worker.state);
            const ready = await container.ready;
            await changed;
            await state(worker, "activated");
            return [states, ready === registration, registration.active === worker,
                container.controller === worker, path(registration.scope), changes]"#,
                r#"[["installing","installed","activating","activated"],true,true,true,"/",1]"#,
            );
            check(
                &tab,
                "return [await text('/a.txt'), await text('/b.txt')]",
                r#"["a","b"]"#,
            );
            assert_eq!((server.times("/a.txt"), server.times("/b.txt")), (1, 1));

            tab.reload();
            check(&tab, "return first", r#""/worker.js""#);
            check(&tab, "return [await text('/a.txt'), changes]", r#"["a",0]"#);
            assert_eq!(server.times("/a.txt"), 1);
        },
    );
}

/// Keeps the page itself, and answers with it whatever is asked for.
const OFFLINE: &str = r#"
addEventListener("install", event => event.waitUntil(
    caches.open("page").then(cache => cache.add("/"))));
addEventListener("activate", event => event.waitUntil(clients.claim()));
addEventListener("fetch", event => event.respondWith(
    fetch(event.request).catch(() => caches.match("/"))));"#;

#[test]
fn a_page_opens_without_its_server() {
    alone("a_page_opens_without_its_server", &[], |browser, server| {
        server.put("/worker.js", JS, OFFLINE);
        let tab = browser.open(&server.at(HERE, "/"));
        check(&tab, "await start('/worker.js')", "null");
        server.stop();
        tab.reload();
        check(&tab, "return first", r#""/worker.js""#);
        tab.load(&server.at(HERE, "/elsewhere"));
        check(
            &tab,
            "return [first, location.pathname]",
            r#"["/worker.js","/elsewhere"]"#,
        );
        let other = browser.open(&server.at(HERE, "/new"));
        check(&other, "return first", r#""/worker.js""#);
    });
}

/// Where the server and the files are of a test with several browsers.
fn port() -> u16 {
    std::env::var(PORT).unwrap().parse().unwrap()
}

fn folder() -> PathBuf {
    std::env::var_os(FOLDER).unwrap().into()
}

#[test]
fn a_page_opens_without_its_server_after_a_restart() {
    let test = "a_page_opens_without_its_server_after_a_restart";
    match std::env::var(PART).as_deref() {
        Err(_) => {
            let server = Server::new();
            server.put("/worker.js", JS, OFFLINE);
            let files = Folder::new("restart");
            let port = server.port.to_string();
            let settings = [(PORT, &*port), (FOLDER, files.0.to_str().unwrap())];
            is_part(test, "install", &settings);
            server.stop();
            is_part(test, "open", &settings);
        }
        Ok(part) => {
            let browser = Browser::new(Some(&folder()));
            let tab = browser.open(&format!("http://{HERE}:{}/", port()));
            if part == "install" {
                check(&tab, "await start('/worker.js')", "null");
            } else {
                check(&tab, "return first", r#""/worker.js""#);
                check(
                    &tab,
                    "return (await container.getRegistrations()).map(one => path(one.active.scriptURL))",
                    r#"["/worker.js"]"#,
                );
            }
        }
    }
}

#[test]
fn a_worker_answers_requests() {
    alone("a_worker_answers_requests", &[], |browser, server| {
        server.put("/file.txt", TEXT, "from the server");
        server.put(
            "/worker.js",
            JS,
            format!(
                r#"{AT_ONCE}
            const answers = {{
                "/made": () => new Response("made", {{ status: 203, headers: {{ "X-A": "b" }} }}),
                "/file.txt": request => fetch(request),
                "/echo?passed": request => fetch(request),
                "/range?passed": request => fetch(request),
                "/refused": () => Promise.reject(new Error("no")),
                "/nothing": () => "not a response",
                "/failed": () => Response.error(),
            }};
            addEventListener("fetch", event => {{
                const {{ pathname, search }} = new URL(event.request.url);
                const answer = answers[pathname + search];
                if (answer) event.respondWith(Promise.resolve(answer(event.request)));
            }});"#
            ),
        );
        let tab = browser.open(&server.at(HERE, "/"));
        check(&tab, "await start('/worker.js')", "null");
        check(
            &tab,
            r#"const made = await fetch("/made");
            return [made.status, made.headers.get("x-a"), made.type, await made.text()]"#,
            r#"[203,"b","basic","made"]"#,
        );
        check(&tab, "return text('/file.txt')", r#""from the server""#);
        assert_eq!((server.times("/made"), server.times("/file.txt")), (0, 1));

        // Not answered, so the browser asks the server itself. Then with the body passed on.
        for address in ["/echo", "/echo?passed"] {
            check(
                &tab,
                &format!(
                    r#"return text("{address}", {{ method: "POST", body: "some text", headers: {{ "X-Sent": "c" }} }})"#
                ),
                r#""POST c some text""#,
            );
        }
        for address in ["/range", "/range?passed"] {
            check(
                &tab,
                &format!(
                    r#"const part = await fetch("{address}", {{ headers: {{ Range: "bytes=1-2" }} }});
                    return [part.status, await part.text()]"#
                ),
                r#"[206,"bc"]"#,
            );
        }

        // These do not go to the server instead.
        for address in ["/refused", "/nothing", "/failed"] {
            check(
                &tab,
                &format!("return errorOf(() => fetch('{address}'))"),
                r#""TypeError""#,
            );
            assert_eq!(server.times(address), 0, "{address}");
        }
    });
}

#[test]
fn answers_arrive_in_parts() {
    alone("answers_arrive_in_parts", &[], |browser, server| {
        server.put(
            "/worker.js",
            JS,
            format!(
                r#"{AT_ONCE}
            let end;
            addEventListener("message", () => end());
            addEventListener("fetch", event => {{
                const {{ pathname }} = new URL(event.request.url);
                if (pathname === "/slow") event.respondWith(fetch(event.request));
                if (pathname !== "/made") return;
                const encoder = new TextEncoder();
                event.respondWith(new Response(new ReadableStream({{
                    start(controller) {{
                        controller.enqueue(encoder.encode("start"));
                        end = () => {{
                            controller.enqueue(encoder.encode(" end"));
                            controller.close();
                        }};
                    }},
                }})));
            }});"#
            ),
        );
        let tab = browser.open(&server.at(HERE, "/"));
        check(&tab, "await start('/worker.js')", "null");
        // The rest comes only once the page has seen the start.
        for (address, go_on) in [
            ("/slow", "await fetch('/end')"),
            ("/made", "container.controller.postMessage('end')"),
        ] {
            check(
                &tab,
                &format!(
                    r#"const reader = (await fetch("{address}")).body.getReader();
                    const decoder = new TextDecoder();
                    const start = decoder.decode((await reader.read()).value);
                    {go_on};
                    let rest = "";
                    for (;;) {{
                        const {{ value, done }} = await reader.read();
                        if (done) return [start, rest];
                        rest += decoder.decode(value);
                    }}"#
                ),
                r#"["start"," end"]"#,
            );
        }
    });
}

#[test]
fn a_picture_of_another_origin_stays_closed() {
    alone(
        "a_picture_of_another_origin_stays_closed",
        &[],
        |browser, server| {
            let other = Server::new();
            other.put("/passed.png", "image/png", PICTURE);
            other.put("/kept.png", "image/png", PICTURE);
            server.put(
            "/worker.js",
            JS,
            format!(
                r#"{AT_ONCE}
            const seen = [];
            const answer = async request => {{
                const found = await caches.match(request);
                if (found) return found;
                const response = await fetch(request);
                const body = await response.clone().text();
                seen.push([response.type, response.status, response.url, body, [...response.headers].length]);
                if (request.url.endsWith("/kept.png"))
                    await (await caches.open("pictures")).put(request, response.clone());
                return response;
            }};
            addEventListener("fetch", event => {{
                if (event.request.url.endsWith(".png")) event.respondWith(answer(event.request));
            }});
            addEventListener("message", event => event.ports[0].postMessage(seen));"#
            ),
        );
            let tab = browser.open(&server.at(HERE, "/"));
            check(&tab, "await start('/worker.js')", "null");
            // Whether scripts can read what they have drawn.
            let show = |address: &str| {
                format!(
                    r#"const picture = new Image();
                picture.src = "{address}";
                await picture.decode();
                const canvas = document.createElement("canvas");
                const context = canvas.getContext("2d");
                context.drawImage(picture, 0, 0);
                const error = await errorOf(() => context.getImageData(0, 0, 1, 1));
                return [picture.naturalWidth, picture.naturalHeight, error]"#
                )
            };
            let shown = r#"[7,5,"SecurityError"]"#;
            let [passed, kept] = ["/passed.png", "/kept.png"].map(|path| other.at(THERE, path));
            check(&tab, &show(&passed), shown);
            check(&tab, &show(&kept), shown);
            check(
                &tab,
                "return send(container.controller, 'seen')",
                r#"[["opaque",0,"","",0],["opaque",0,"","",0]]"#,
            );

            other.stop();
            tab.reload();
            check(&tab, &show(&kept), shown);
            check(
                &tab,
                &format!(
                    r#"const found = await fetch("{kept}", {{ mode: "no-cors" }});
                return [found.type, found.status, await found.text()]"#
                ),
                r#"["opaque",0,""]"#,
            );
            // An answer that the page may not read is no answer to a request for one that it may.
            check(
                &tab,
                &format!("return errorOf(() => fetch('{kept}'))"),
                r#""TypeError""#,
            );
        },
    );
}

#[test]
fn an_isolated_page_gets_what_others_allow() {
    alone(
        "an_isolated_page_gets_what_others_allow",
        &[],
        |browser, server| {
            let isolated = "Cross-Origin-Embedder-Policy: require-corp\r\n";
            server.put_with("/", HTML, isolated, PAGE);
            server.put(
                "/worker.js",
                JS,
                format!(
                    r#"{AT_ONCE}
            addEventListener("fetch", event => event.respondWith(fetch(event.request)));"#
                ),
            );
            let other = Server::new();
            let policy = |of: &str| format!("Cross-Origin-Resource-Policy: {of}\r\n");
            other.put_with("/open.txt", TEXT, &policy("cross-origin"), "a");
            other.put_with("/closed.txt", TEXT, &policy("same-origin"), "a");
            other.put("/plain.txt", TEXT, "a");
            let tab = browser.open(&server.at(HERE, "/"));
            let addresses = ["/open.txt", "/closed.txt", "/plain.txt"]
                .map(|path| format!("'{}'", other.at(THERE, path)))
                .join(",");
            let ask = format!(
                "return Promise.all([{addresses}].map(address =>
                    errorOf(() => fetch(address, {{ mode: 'no-cors' }}))))"
            );
            let expected = r#"["none","TypeError","TypeError"]"#;
            check(&tab, &ask, expected);
            check(&tab, "await start('/worker.js')", "null");
            check(&tab, &ask, expected);
        },
    );
}

/// Says its version, and waits until a page tells it to take over.
fn version(number: u32) -> String {
    format!(
        r#"
        addEventListener("activate", event => event.waitUntil(clients.claim()));
        addEventListener("message", () => skipWaiting());
        addEventListener("fetch", event => {{
            if (event.request.url.endsWith("/version")) event.respondWith(new Response("{number}"));
        }});"#
    )
}

#[test]
fn a_changed_script_is_an_update() {
    alone("a_changed_script_is_an_update", &[], |browser, server| {
        // An update does not take it from the HTTP cache.
        let headers = "Cache-Control: max-age=3600\r\n";
        server.put_with("/worker.js", JS, headers, version(1));
        let tab = browser.open(&server.at(HERE, "/"));
        check(
            &tab,
            r#"window.registration = await start("/worker.js");
            window.found = 0;
            registration.addEventListener("updatefound", () => found++);"#,
            "null",
        );

        // The same script again.
        server.forget();
        check(
            &tab,
            r#"await registration.update();
            await container.register("/worker.js");
            return [found, registration.installing, registration.waiting]"#,
            "[0,null,null]",
        );
        assert!(server.times("/worker.js") > 0);

        server.put_with("/worker.js", JS, headers, version(2));
        check(
            &tab,
            r#"const updated = once(registration, "updatefound");
            registration.update();
            await updated;
            const worker = await state(registration.installing ?? registration.waiting, "installed");
            return [found, registration.waiting === worker, registration.installing, await text("/version")]"#,
            r#"[1,true,null,"1"]"#,
        );
        check(
            &tab,
            r#"const old = registration.active;
            const changed = once(container, "controllerchange");
            const { waiting } = registration;
            waiting.postMessage("go");
            await changed;
            await state(old, "redundant");
            await state(waiting, "activated");
            return [container.controller === waiting, registration.active === waiting,
                registration.waiting, await text("/version")]"#,
            r#"[true,true,null,"2"]"#,
        );
    });
}

#[test]
fn a_changed_imported_script_is_an_update() {
    alone(
        "a_changed_imported_script_is_an_update",
        &[],
        |browser, server| {
            server.put("/worker.js", JS, "importScripts('/part.js');");
            server.put("/part.js", JS, version(1));
            let tab = browser.open(&server.at(HERE, "/"));
            check(
                &tab,
                "await start('/worker.js'); return text('/version')",
                r#""1""#,
            );
            server.put("/part.js", JS, version(2));
            check(
                &tab,
                r#"const registration = await container.ready;
            const updated = once(registration, "updatefound");
            registration.update();
            await updated;
            const worker = await state(registration.installing ?? registration.waiting, "installed");
            const before = await text("/version");
            const changed = once(container, "controllerchange");
            worker.postMessage("go");
            await changed;
            return [before, await text("/version")]"#,
                r#"["1","2"]"#,
            );
        },
    );
}

/// Without this, two versions of an app could run at once.
#[test]
fn a_new_version_waits_for_the_last_page() {
    alone(
        "a_new_version_waits_for_the_last_page",
        &[],
        |browser, server| {
            server.put("/worker.js", JS, version(1));
            let tab = browser.open(&server.at(HERE, "/"));
            check(&tab, "await start('/worker.js')", "null");
            server.put("/worker.js", JS, version(2));
            check(
                &tab,
                r#"const registration = await container.ready;
            await registration.update();
            await state(registration.installing ?? registration.waiting, "installed")"#,
                "null",
            );
            tab.reload();
            check(&tab, "return text('/version')", r#""1""#);
            drop(tab);
            // Closing a page takes a moment, and one that opens before that is a client again.
            let deadline = Instant::now() + TIMEOUT;
            loop {
                let tab = browser.open(&server.at(HERE, "/"));
                let version = tab.ask("return text('/version')");
                if version == r#""2""# {
                    break;
                }
                assert_eq!(version, r#""1""#);
                assert!(
                    Instant::now() < deadline,
                    "the second version does not start"
                );
            }
        },
    );
}

#[test]
fn registrations_end() {
    alone("registrations_end", &[], |browser, server| {
        server.put("/worker.js", JS, version(1));
        server.put("/version", TEXT, "server");
        let tab = browser.open(&server.at(HERE, "/"));
        check(
            &tab,
            "await start('/worker.js'); return text('/version')",
            r#""1""#,
        );
        check(
            &tab,
            r#"const registration = await container.ready;
            return [await registration.unregister(), await container.getRegistration() ?? null,
                await container.getRegistrations(), await registration.unregister()]"#,
            "[true,null,[],false]",
        );
        // The page that is open keeps its worker.
        check(&tab, "return text('/version')", r#""1""#);
        tab.reload();
        check(
            &tab,
            "return [first, await text('/version')]",
            r#"[null,"server"]"#,
        );
    });
}

#[test]
fn scripts_and_scopes_have_rules() {
    alone("scripts_and_scopes_have_rules", &[], |browser, server| {
        server.put("/worker.js", JS, "");
        server.put("/folder/worker.js", JS, "");
        server.put_with(
            "/folder/allowed.js",
            JS,
            "Service-Worker-Allowed: /\r\n",
            "",
        );
        server.put("/text.js", TEXT, "");
        server.put("/throws.js", JS, "throw new Error('no')");
        server.put("/wrong.js", JS, "this is no script");
        server.put(
            "/refuses.js",
            JS,
            "addEventListener('install', event => event.waitUntil(Promise.reject()))",
        );
        let other = Server::new();
        other.put_with("/worker.js", JS, "Access-Control-Allow-Origin: *\r\n", "");
        let tab = browser.open(&server.at(HERE, "/"));
        let fails = |script: &str, options: &str, error: &str| {
            check(
                &tab,
                &format!("return errorOf(() => container.register('{script}', {options}))"),
                &format!("{error:?}"),
            );
        };
        fails("/folder/worker.js", "{ scope: '/' }", "SecurityError");
        fails("/folder/worker.js", "{ scope: '/folder' }", "SecurityError");
        fails(
            "/worker.js",
            "{ scope: 'http://localhost/' }",
            "SecurityError",
        );
        fails("/text.js", "{}", "SecurityError");
        fails("/moved.js", "{}", "SecurityError");
        fails(&other.at(HERE, "/worker.js"), "{}", "SecurityError");
        fails("/missing.js", "{}", "TypeError");
        fails("data:text/javascript,", "{}", "TypeError");
        fails("/folder%2fworker.js", "{}", "TypeError");
        fails("/throws.js", "{}", "TypeError");
        fails("/wrong.js", "{}", "TypeError");
        assert_eq!(other.times("/worker.js"), 0);
        check(&tab, "return container.getRegistrations()", "[]");

        // It is there until its install event says no.
        check(
            &tab,
            r#"const registration = await container.register("/refuses.js", { scope: "/refuses/" });
            await state(registration.installing, "redundant");
            return [registration.installing, registration.waiting, registration.active,
                await container.getRegistration("/refuses/") ?? null]"#,
            "[null,null,null,null]",
        );

        check(
            &tab,
            r#"const scopes = [];
            for (const [script, options] of [["/folder/worker.js"], ["/folder/allowed.js", { scope: "/" }],
                    ["/worker.js", { scope: "/deep/er" }]])
                scopes.push(path((await container.register(script, options)).scope));
            // The longest scope counts.
            for (const address of ["/folder/a", "/folder", "/deep/erer", "/deep/"])
                scopes.push(path((await container.getRegistration(address)).scope));
            return scopes"#,
            r#"["/folder/","/","/deep/er","/folder/","/","/deep/er","/"]"#,
        );
    });
}

const TALKING: &str = r#"
addEventListener("fetch", event => {
    const { pathname } = new URL(event.request.url);
    if (pathname === "/ids")
        event.respondWith(new Response(JSON.stringify([event.clientId, event.resultingClientId])));
    if (pathname === "/new")
        event.respondWith(fetch("/").then(async page => new Response(
            await page.text() + `<script>const mine = "${event.resultingClientId}"</script>`,
            { headers: { "Content-Type": "text/html" } })));
});
const shape = client => [new URL(client.url).pathname, client.type, client.frameType];
addEventListener("message", event => event.waitUntil((async () => {
    const { data, source, ports: [port] } = event;
    if (data === "back") return source.postMessage("to you");
    if (data === "id") return port.postMessage(source.id);
    if (data === "same") {
        const found = await clients.get(source.id);
        return port.postMessage([found.id === source.id, await clients.get("none") === undefined]);
    }
    if (data === "tell all") {
        for (const client of await clients.matchAll()) client.postMessage("to all");
        return;
    }
    if (data === "clients") {
        const all = await clients.matchAll({ includeUncontrolled: true });
        const windows = await clients.matchAll({ type: "window" });
        const workers = await clients.matchAll({ type: "worker" });
        return port.postMessage([all.map(shape).sort(), windows.length, workers.length]);
    }
    port.postMessage([data, event.origin, ...shape(source)]);
    port.onmessage = ({ data }) => port.postMessage(["again", data]);
})()));"#;

#[test]
fn pages_and_workers_talk() {
    alone("pages_and_workers_talk", &[], |browser, server| {
        server.put("/worker.js", JS, format!("{AT_ONCE}{TALKING}"));
        server.put("/?frame", HTML, PAGE);
        let tab = browser.open(&server.at(HERE, "/"));
        check(&tab, "await start('/worker.js')", "null");
        let origin = server.at(HERE, "");
        check(
            &tab,
            r#"const { port1, port2 } = new MessageChannel();
            port1.start();
            const answer = once(port1, "message");
            container.controller.postMessage({ a: [1, new Date(0)] }, [port2]);
            const one = (await answer).data;
            const next = once(port1, "message");
            port1.postMessage("more");
            return [one, (await next).data]"#,
            &format!(
                r#"[[{{"a":[1,"1970-01-01T00:00:00.000Z"]}},"{origin}","/","window","top-level"],["again","more"]]"#
            ),
        );
        check(
            &tab,
            r#"container.startMessages();
            const message = once(container, "message");
            container.controller.postMessage("back");
            const { data, origin, source } = await message;
            return [data, origin === location.origin, source === container.controller]"#,
            r#"["to you",true,true]"#,
        );

        // Clients: this page, a frame in it, and another tab.
        check(
            &tab,
            r#"const frame = document.createElement("iframe");
            frame.src = "/?frame";
            document.body.append(frame);
            await once(frame, "load");
            return inFrame("return first")"#,
            r#""/worker.js""#,
        );
        let other = browser.open(&server.at(HERE, "/new"));
        check(
            &tab,
            "return send(container.controller, 'clients')",
            r#"[[["/","window","nested"],["/","window","top-level"],["/new","window","top-level"]],3,0]"#,
        );
        check(
            &tab,
            "return send(container.controller, 'same')",
            "[true,true]",
        );
        check(
            &other,
            r#"const id = await send(container.controller, "id");
            const [client, resulting] = await fetch("/ids").then(answer => answer.json());
            return [id.length > 0, id === mine, id === client, resulting]"#,
            r#"[true,true,true,""]"#,
        );
        let ids = [&tab, &other].map(|tab| tab.ask("return send(container.controller, 'id')"));
        assert_ne!(ids[0], ids[1]);

        for tab in [&tab, &other] {
            tab.ask(
                r#"window.told = new Promise(done => container.addEventListener("message", ({ data }) =>
                    data === "to all" && done(data)));
                container.startMessages()"#,
            );
        }
        tab.ask("container.controller.postMessage('tell all')");
        for tab in [&tab, &other] {
            check(tab, "return told", r#""to all""#);
        }
    });
}

#[test]
fn frames_of_other_sites_have_workers_of_their_own() {
    let test = "frames_of_other_sites_have_workers_of_their_own";
    alone(test, &[], |browser, server| {
        // Each worker process has a name of its own.
        server.put(
            "/worker.js",
            JS,
            format!(
                r#"{AT_ONCE}
                const name = Math.random();
                addEventListener("fetch", event => {{
                    if (event.request.url.endsWith("/name")) event.respondWith(new Response(name));
                }});"#
            ),
        );
        server.put("/name", TEXT, "server");
        let frame = format!("{PAGE}<iframe src='{}'></iframe>", server.at(HERE, "/"));
        server.put("/around", HTML, frame);
        let own = browser.open(&server.at(HERE, "/"));
        check(&own, "await start('/worker.js')", "null");
        let around = browser.open(&server.at(THERE, "/around"));
        let state = r#"[first, (await container.getRegistrations()).length, await text("/name")]"#;
        let in_frame = format!("return inFrame(`return {state}`)");
        check(&around, &in_frame, r#"[null,0,"server"]"#);
        check(&around, &format!("return {state}"), r#"[null,0,"server"]"#);

        // The one that it makes answers only there.
        check(
            &around,
            "return inFrame('await start(\"/worker.js\")')",
            "null",
        );
        let name = own.ask("return text('/name')");
        let name_in_frame = around.ask("return inFrame('return text(\"/name\")')");
        assert!(name.starts_with("\"0.") && name_in_frame.starts_with("\"0."));
        assert_ne!(name, name_in_frame);
        check(&around, "return text('/name')", r#""server""#);

        check(&own, "return (await container.ready).unregister()", "true");
        around.reload();
        let answer = around.ask(&in_frame);
        assert!(answer.starts_with(r#"["/worker.js",1,"0."#), "{answer}");
    });
}

#[test]
fn private_windows_see_and_leave_no_workers() {
    let test = "private_windows_see_and_leave_no_workers";
    let Ok(part) = std::env::var(PART) else {
        let server = Server::new();
        server.put("/worker.js", JS, version(1));
        let files = Folder::new("private");
        let port = server.port.to_string();
        let settings = [(PORT, &*port), (FOLDER, files.0.to_str().unwrap())];
        is_part(test, "normal", &settings);
        is_part(test, "private", &settings);
        is_part(test, "normal again", &settings);
        return;
    };
    let folder = (part != "private").then(folder);
    let browser = Browser::new(folder.as_deref());
    let tab = browser.open(&format!("http://{HERE}:{}/", port()));
    let registered =
        "return [first, ...(await container.getRegistrations()).map(one => path(one.scope))]";
    match &*part {
        "normal" => check(&tab, "await start('/worker.js')", "null"),
        "private" => {
            check(&tab, registered, "[null]");
            check(&tab, "await start('/worker.js', { scope: '/' })", "null");
            check(
                &tab,
                "await container.register('/worker.js', { scope: '/private/' })",
                "null",
            );
        }
        _ => check(&tab, registered, r#"["/worker.js","/"]"#),
    }
}

#[test]
fn deleting_the_data_of_a_site_ends_its_workers() {
    let test = "deleting_the_data_of_a_site_ends_its_workers";
    alone(test, &[], |browser, server| {
        // It is never idle, and says so to the server.
        server.put(
            "/worker.js",
            JS,
            format!(
                r#"{AT_ONCE}
                addEventListener("message", event => event.waitUntil(new Promise(() =>
                    setInterval(() => fetch("/alive"), 50))));"#
            ),
        );
        let tab = browser.open(&server.at(HERE, "/"));
        let other = browser.open(&server.at(THERE, "/"));
        check(&tab, "await start('/worker.js')", "null");
        check(&other, "await start('/worker.js')", "null");
        tab.ask("container.controller.postMessage('go')");
        browser.wait_until("the worker", || server.times("/alive") > 2);

        // Extensions can also delete only the caches, or only the workers.
        let data = browser.servo.site_data_manager();
        let stored: Vec<_> = data.stored_sites().into_iter().map(|site| site.name).collect();
        assert_eq!(stored, [HERE, THERE]);
        for tab in [&tab, &other] {
            tab.ask("await caches.open('one')");
        }
        let sites = Sites::Named(vec![HERE.to_owned()]);
        assert!(data.forget_caches(&sites));
        check(&tab, "return caches.keys()", "[]");
        check(&other, "return caches.keys()", r#"["one"]"#);
        check(&tab, "return (await container.getRegistrations()).length", "1");
        tab.ask("await caches.open('one')");
        data.forget_service_workers(&sites);
        check(&tab, "return caches.keys()", r#"["one"]"#);
        let mut count = server.times("/alive");
        let mut since = Instant::now();
        browser.wait_until("the end of the worker", || {
            let now = server.times("/alive");
            if now != count {
                (count, since) = (now, Instant::now());
            }
            since.elapsed() > Duration::from_secs(1)
        });
        tab.reload();
        let state = "return [first, (await container.getRegistrations()).length]";
        check(&tab, state, "[null,0]");
        other.reload();
        check(&other, state, r#"["/worker.js",1]"#);
    });
}

#[test]
fn modules_can_be_workers() {
    alone("modules_can_be_workers", &[], |browser, server| {
        let worker = format!(
            r#"import {{ name }} from "/name.js";
            {AT_ONCE}
            addEventListener("fetch", event => {{
                if (event.request.url.endsWith("/name")) event.respondWith(new Response(name));
            }});"#
        );
        server.put("/worker.js", JS, &worker);
        server.put("/name.js", JS, "export const name = 'first'");
        let tab = browser.open(&server.at(HERE, "/"));
        check(&tab, "await start('/worker.js', { type: 'module' })", "null");
        check(&tab, "return text('/name')", r#""first""#);
        server.put("/name.js", JS, "export const name = 'second'");
        let update = r#"const registration = await container.ready;
            const changed = once(container, "controllerchange");
            await registration.update();
            await changed;
            return text("/name")"#;
        check(&tab, update, r#""second""#);
    });
}

#[test]
fn a_page_without_an_origin_has_no_worker() {
    let test = "a_page_without_an_origin_has_no_worker";
    alone(test, &[], |browser, server| {
        server.put("/worker.js", JS, version(1));
        let policy = "Content-Security-Policy: sandbox allow-scripts\r\n";
        server.put_with("/sandboxed", HTML, policy, "<script>document.title = 'ready ' + origin</script>");
        let tab = browser.open(&server.at(HERE, "/"));
        check(&tab, "await start('/worker.js')", "null");
        let sandboxed = browser.open(&server.at(HERE, "/sandboxed"));
        assert_eq!(*sandboxed.page.0.borrow(), "ready null");
        assert_eq!(server.times("/sandboxed"), 1);
        check(&tab, "return (await container.getRegistrations()).length", "1");
    });
}

/// A server that looks at where a form comes from must not be fooled by a worker that passes on
/// what it gets.
#[test]
fn a_form_of_another_site_stays_one() {
    let test = "a_form_of_another_site_stays_one";
    alone(test, &[], |browser, server| {
        server.put(
            "/worker.js",
            JS,
            format!(
                r#"{AT_ONCE}
                addEventListener("fetch", event => event.respondWith(fetch(event.request)));"#
            ),
        );
        server.put("/target", HTML, PAGE);
        let tab = browser.open(&server.at(HERE, "/"));
        check(&tab, "await start('/worker.js')", "null");
        tab.ask("document.cookie = 'strict=1; SameSite=Strict'; document.cookie = 'lax=1; SameSite=Lax'");
        let send = format!(
            r#"setTimeout(() => {{
                const form = document.createElement("form");
                form.method = "post";
                form.action = "{}";
                document.body.append(form);
                form.submit();
            }})"#,
            server.at(HERE, "/target")
        );
        for (host, cookies) in [(HERE, "strict=1; lax=1"), (THERE, "")] {
            server.forget();
            let from = browser.open(&server.at(host, "/"));
            from.ask(&send);
            browser.wait_until("the form", || server.times("/target") > 0);
            let asked = server.asked.lock().unwrap();
            let form = asked.iter().find(|request| request.path == "/target").unwrap();
            assert_eq!(form.method, "POST");
            let header = |name| form.headers.get(name).map_or("", |value| value);
            assert_eq!(header("origin"), server.at(host, "").trim_end_matches('/'));
            assert_eq!(header("cookie"), cookies, "from {host}");
        }
    });
}

#[test]
fn workers_can_send_pages_to_another_address() {
    let test = "workers_can_send_pages_to_another_address";
    alone(test, &[], |browser, server| {
        server.put(
            "/worker.js",
            JS,
            format!(
                r#"{AT_ONCE}
                addEventListener("message", event => event.waitUntil((async () => {{
                    const page = await clients.get(event.source.id);
                    const next = await page.navigate("/next");
                    (await clients.matchAll()).find(one => one.id === next.id)
                        .postMessage([next.url, next.id !== page.id]);
                }})()));"#
            ),
        );
        // It listens from the start: the message can come before anything here runs in the page.
        let listens = "navigator.serviceWorker.onmessage = ({ data }) => window.told = data";
        server.put("/next", HTML, format!("{PAGE}<script>{listens}</script>"));
        let tab = browser.open(&server.at(HERE, "/"));
        check(&tab, "await start('/worker.js')", "null");
        tab.view.evaluate_javascript("container.controller.postMessage(0)", |_| ());
        browser.wait_until("the next page", || server.times("/next") == 1);
        tab.wait_for_page("the next page");
        let answer = "while (!window.told) await wait(20); return told";
        let next = server.at(HERE, "/next");
        check(&tab, answer, &format!(r#"["{next}",true]"#));
    });
}

/// Its name is another one each time it starts. Set [`IDLE`] for this.
const STARTED_AGAIN: &str = r#"
const name = Math.random();
addEventListener("fetch", event => {
    if (event.request.url.endsWith("/name")) event.respondWith(new Response(name));
});"#;

#[test]
fn an_idle_worker_stops_and_starts_again() {
    let test = "an_idle_worker_stops_and_starts_again";
    alone(test, &[(IDLE, "200")], |browser, server| {
        server.put("/worker.js", JS, format!("{AT_ONCE}{STARTED_AGAIN}"));
        server.put("/name", TEXT, "server");
        let tab = browser.open(&server.at(HERE, "/"));
        check(&tab, "await start('/worker.js')", "null");
        check(
            &tab,
            r#"const name = await text("/name");
            let next = name;
            while (next === name) {
                await wait(400);
                next = await text("/name");
            }
            return [name, next].map(name => name.startsWith("0."))"#,
            "[true,true]",
        );
        assert_eq!(server.times("/name"), 0);
        tab.reload();
        check(&tab, "return first", r#""/worker.js""#);
    });
}

/// The worker works until it is started a second time. The page has to come from the server then.
fn check_broken(browser: &Browser, server: &Server, start: &str) {
    server.put(
        "/worker.js",
        JS,
        format!(
            r#"{AT_ONCE}
            if (registration.active) {{ {start} }}
            addEventListener("fetch", event => {{
                if (event.request.url.endsWith("/who")) event.respondWith(new Response("worker"));
            }});"#
        ),
    );
    server.put("/who", TEXT, "server");
    let tab = browser.open(&server.at(HERE, "/"));
    check(&tab, "await start('/worker.js')", "null");
    // Until the worker has stopped, and could not be started.
    check(
        &tab,
        r#"while (await text("/who") !== "server") await wait(400);
        return "done""#,
        r#""done""#,
    );
    server.forget();
    tab.reload();
    assert_eq!(server.times("/"), 1);
    check(&tab, "return text('/who')", r#""server""#);
}

#[test]
fn a_worker_that_throws_is_left_out() {
    let test = "a_worker_that_throws_is_left_out";
    alone(test, &[(IDLE, "200")], |browser, server| {
        check_broken(browser, server, "throw new Error('broken')");
    });
}

#[test]
fn a_worker_that_never_starts_is_left_out() {
    let test = "a_worker_that_never_starts_is_left_out";
    alone(test, &[(IDLE, "200")], |browser, server| {
        check_broken(browser, server, "for (;;);");
    });
}

/// The answer to the page never comes, because of `answer`.
fn check_silent(browser: &Browser, server: &Server, answer: &str) {
    server.put(
        "/worker.js",
        JS,
        format!(
            r#"{AT_ONCE}
            addEventListener("fetch", event => {{
                if (event.request.mode === "navigate") {{ {answer} }}
            }});"#
        ),
    );
    let tab = browser.open(&server.at(HERE, "/"));
    check(&tab, "await start('/worker.js')", "null");
    server.forget();
    tab.reload();
    assert_eq!(server.times("/"), 1);
}

#[test]
fn a_worker_that_never_answers_is_left_out() {
    let test = "a_worker_that_never_answers_is_left_out";
    alone(test, &[], |browser, server| {
        check_silent(browser, server, "event.respondWith(new Promise(() => {}))");
    });
}

#[test]
fn a_worker_that_hangs_is_left_out() {
    let test = "a_worker_that_hangs_is_left_out";
    alone(test, &[], |browser, server| {
        check_silent(browser, server, "for (;;);");
    });
}

/// The engine has no such call yet, so this is a normal reload for now.
fn reload_past_everything(tab: &Tab) {
    tab.reload();
}

#[test]
#[ignore = "the engine cannot load a page again past its worker yet"]
fn a_hard_reload_is_not_controlled() {
    let test = "a_hard_reload_is_not_controlled";
    alone(test, &[], |browser, server| {
        server.put("/worker.js", JS, version(1));
        server.put("/version", TEXT, "server");
        let tab = browser.open(&server.at(HERE, "/"));
        check(&tab, "await start('/worker.js')", "null");
        reload_past_everything(&tab);
        check(
            &tab,
            "return [first, container.controller, await text('/version')]",
            r#"[null,null,"server"]"#,
        );
        // Only that one time.
        tab.reload();
        check(
            &tab,
            "return [first, await text('/version')]",
            r#"["/worker.js","1"]"#,
        );
    });
}

#[test]
fn pages_are_loaded_while_the_worker_starts() {
    let test = "pages_are_loaded_while_the_worker_starts";
    alone(test, &[], |browser, server| {
        server.put(
            "/worker.js",
            JS,
            r#"
            addEventListener("install", () => skipWaiting());
            addEventListener("activate", event => event.waitUntil((async () => {
                await registration.navigationPreload.enable();
                await registration.navigationPreload.setHeaderValue("early");
                await clients.claim();
            })()));
            const seen = [];
            const answer = async event => {
                const early = await event.preloadResponse;
                seen.push(early ? early.status : null);
                return early ?? fetch(event.request);
            };
            addEventListener("fetch", event => event.respondWith(answer(event)));
            addEventListener("message", event => event.ports[0].postMessage(seen));"#,
        );
        server.put("/file.txt", TEXT, "file");
        let tab = browser.open(&server.at(HERE, "/"));
        check(&tab, "await start('/worker.js')", "null");
        server.forget();
        tab.reload();
        check(
            &tab,
            r#"const { navigationPreload } = await container.ready;
            const { enabled, headerValue } = await navigationPreload.getState();
            const file = await text("/file.txt");
            const seen = await send(container.controller, "seen");
            // Others, such as the icon of the page, may be between.
            return [enabled, headerValue, file, seen[0], seen.includes(null)]"#,
            r#"[true,"early","file",200,true]"#,
        );
        let asked = server.asked.lock().unwrap();
        let sent = |path: &str| -> Vec<_> {
            let requests = asked.iter().filter(|request| request.path == path);
            let headers = requests.map(|one| one.headers.get("service-worker-navigation-preload"));
            headers.map(|value| value.cloned()).collect()
        };
        assert_eq!(sent("/"), [Some("early".to_owned())]);
        assert_eq!(sent("/file.txt"), [None]);
    });
}
