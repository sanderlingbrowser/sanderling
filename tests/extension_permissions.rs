//! Whether an extension loses what an optional permission gave it as soon as the permission is taken
//! back, and has it again when the user allows it again. Also whether its manifest can allow its
//! pages to run code that is not among its files. All in one test, because a process can have only
//! one Servo.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use sanderling::extensions::{Extension, Extensions, Tabs};
use serde_json::{Value, json};
use servo::{
    JSValue, LoadStatus, Opts, Preferences, Servo, ServoBuilder, SoftwareRenderingContext,
    StringRequest, UserContentManager, WebView, WebViewBuilder, WebViewDelegate, WebViewId,
    WorldDocumentId, WorldMessage,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

const PERMISSIONS: [&str; 11] = [
    "alarms",
    "contextMenus",
    "cookies",
    "declarativeNetRequest",
    "idle",
    "notifications",
    "scripting",
    "system.display",
    "webNavigation",
    "webRequest",
    "webRequestBlocking",
];

const SCRIPT: &str = r#"
    const permissions = chrome.runtime.getManifest().optional_permissions;
    const site = chrome.runtime.getManifest().site;
    const request = () => chrome.permissions.request({ permissions });
    const remove = () => chrome.permissions.remove({ permissions });
    const seen = [];
    const note = (name) => seen.push(name);

    const start = async () => {
        chrome.webRequest.onBeforeRequest.addListener(
            () => ({ cancel: true }), { urls: [site + "canceled"] }, ["blocking"]);
        chrome.webNavigation.onCompleted.addListener(({ url }) => note(url));
        chrome.alarms.onAlarm.addListener(({ name }) => note(name));
        chrome.notifications.onClosed.addListener((id) => note(`closed ${id}`));
        chrome.contextMenus.onClicked.addListener(() => note("menu"));
        await calls.declarativeNetRequest(1, "blocked");
        await calls.scripting("first");
        await calls.contextMenus("item");
    };
    // What each permission is for.
    const calls = {
        alarms: () => chrome.alarms.create("late", { when: Date.now() + 1000 }),
        contextMenus: (id) => new Promise((done, fail) => {
            const title = "Item";
            chrome.contextMenus.create({ id, title, contexts: ["action"] }, () => {
                const { lastError } = chrome.runtime;
                lastError ? fail(lastError) : done();
            });
        }),
        cookies: () => chrome.cookies.getAllCookieStores(),
        declarativeNetRequest: (id, urlFilter) => chrome.declarativeNetRequest.updateDynamicRules({
            addRules: [{ id, action: { type: "block" }, condition: { urlFilter } }],
        }),
        idle: () => chrome.idle.queryState(15),
        notifications: () => chrome.notifications.create("shown", {
            type: "basic", iconUrl: "", title: "Title", message: "Text",
        }),
        scripting: (id) => chrome.scripting.registerContentScripts([{
            id, matches: ["http://127.0.0.1/*"], js: ["content.js"], runAt: "document_start",
        }]),
        "system.display": () => chrome.system.display.getInfo(),
        webNavigation: () => chrome.webNavigation.getAllFrames({ tabId: 1 }),
    };
    // Which of the calls are refused.
    const refused = async () => {
        const names = [];
        for (const [name, call] of Object.entries(calls)) {
            await call("again", "again").catch(() => names.push(name));
        }
        return names.join();
    };
    // What runs of a string, a script from elsewhere, a string in a worker, and WebAssembly.
    const run = async () => {
        const attempt = (action) => { try { return action(); } catch (error) { return error.name; } };
        const load = (src) => new Promise((done) => {
            const script = document.createElement("script");
            script.onload = () => done("loaded");
            script.onerror = () => done("blocked");
            script.src = src;
            document.head.append(script);
        });
        const inWorker = new Promise((done) => {
            new Worker("worker.js").onmessage = ({ data }) => done(data);
        });
        const empty = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]);
        return [
            attempt(() => eval("1")), attempt(() => new Function("return 1")()), await load(site + "x"),
            await load("content.js"), await inWorker, attempt(() => String(new WebAssembly.Module(empty))),
        ].join();
    };
    // The same in the older way, which some libraries still use.
    const asked = (path) => new Promise((done) => {
        const request = new XMLHttpRequest();
        request.onloadend = () => done(`${request.status},${request.responseURL.replace(site, "")},${request.responseText}`);
        request.open("POST", site + path);
        request.setRequestHeader("content-type", "application/json");
        request.send("{}");
    });
    // What a site answers that the extension has no permission for.
    const elsewhere = async (path) =>
        (await fetch(site.replace("127.0.0.1", "localhost") + path)).text().catch((error) => error.name);
    const redirected = async (path) => {
        const response = await fetch(site + path);
        return [response.url.replace(site, ""), response.redirected, await response.text()].join();
    };
"#;

/// Gives the address of a site. It answers each request with its path, and sends `/from` on. Pages
/// of `/alone` want nothing to do with the windows that open them.
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let mut request = [0; 4096];
                let mut length = 0;
                // What a request sends can come after its head. If that is not read, the system
                // resets the connection when it closes, and the answer can get lost.
                loop {
                    let more = stream.read(&mut request[length..]).unwrap_or(0);
                    length += more;
                    let is_whole = if request.starts_with(b"POST") {
                        b"\r\n\r\n{}".as_slice()
                    } else {
                        b"\r\n\r\n"
                    };
                    if more == 0 || request[..length].ends_with(is_whole) {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&request[..length]).into_owned();
                let path = request.split(' ').nth(1).unwrap_or("/");
                let first = match path {
                    "/from" => "302 Found\r\nLocation: /to",
                    // What a site asks for its own pages.
                    "/alone" => "200 OK\r\nCross-Origin-Opener-Policy: same-origin",
                    _ => "200 OK",
                };
                let origin = request.lines().find_map(|line| line.strip_prefix("Origin: "));
                // This one tells whoever asks who that is, and lets them read it.
                let (access, body) = match origin {
                    Some(origin) if path == "/open" => (
                        format!("Access-Control-Allow-Origin: {origin}\r\n"),
                        origin,
                    ),
                    _ => (String::new(), path),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {first}\r\nContent-Type: text/html\r\nCache-Control: no-store\r\n\
                     {access}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    url
}

struct Page {
    extensions: Rc<Extensions>,
    loaded: RefCell<HashMap<WebViewId, bool>>,
}

impl WebViewDelegate for Page {
    fn notify_load_status_changed(&self, webview: WebView, status: LoadStatus) {
        self.extensions.tab_load_status(&webview, status);
        let is_loaded = status == LoadStatus::Complete;
        self.loaded.borrow_mut().insert(webview.id(), is_loaded);
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }

    fn handle_world_message(
        &self,
        webview: WebView,
        message: WorldMessage,
        request: StringRequest,
    ) {
        self.extensions.handle(&webview, message, request);
    }

    fn handle_world_document_closed(&self, _: WebView, document: WorldDocumentId) {
        self.extensions.document_closed(document);
    }
}

/// One for the extension's page, and one for the site.
struct TwoTabs([WebView; 2]);

impl Tabs for TwoTabs {
    fn all(&self) -> Vec<WebView> {
        self.0.to_vec()
    }

    fn active(&self) -> Option<WebViewId> {
        Some(self.0[1].id())
    }

    fn open(&self, _: Url, _: bool) -> Result<WebView, String> {
        Err("not in this test".into())
    }

    fn activate(&self, _: WebViewId) -> Result<(), String> {
        Ok(())
    }

    fn close(&self, _: WebViewId) -> Result<(), String> {
        Err("not in this test".into())
    }

    fn open_popup(&self, _: &str) -> Result<(), String> {
        Err("not in this test".into())
    }
}

struct Browser {
    servo: Servo,
    page: Rc<Page>,
}

impl Browser {
    #[track_caller]
    fn wait_until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            self.turn();
        }
    }

    fn turn(&self) {
        self.servo.spin_event_loop();
        self.page.extensions.tick();
        thread::sleep(Duration::from_millis(1));
    }

    #[track_caller]
    fn open(&self, tab: &WebView, url: &str) {
        self.page.loaded.borrow_mut().insert(tab.id(), false);
        tab.load(Url::parse(url).unwrap());
        self.wait_until(url, || self.page.loaded.borrow()[&tab.id()]);
    }

    #[track_caller]
    fn evaluate(&self, tab: &WebView, script: &str) -> JSValue {
        let result = Rc::new(Cell::new(None));
        let result_in_callback = result.clone();
        tab.evaluate_javascript(script, move |value| result_in_callback.set(Some(value)));
        let taken = RefCell::new(None);
        self.wait_until(script, || {
            let value = result.take();
            let is_there = value.is_some();
            taken.replace(value);
            is_there
        });
        let value = taken.into_inner().unwrap();
        value.unwrap_or_else(|error| panic!("{script}: {error:?}"))
    }

    fn start(&self, tab: &WebView, promise: &str) {
        self.evaluate(
            tab,
            &format!(
                "window.answer = undefined;
                 (async () => String(await ({promise})))()
                     .catch((error) => `failed: ${{error?.message}}`)
                     .then((text) => window.answer = text); 0"
            ),
        );
    }

    #[track_caller]
    fn answer(&self, tab: &WebView) -> String {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match self.evaluate(tab, "window.answer") {
                JSValue::String(text) => return text,
                _ => assert!(Instant::now() < deadline, "no answer"),
            }
        }
    }

    /// What becomes of a promise in the page.
    #[track_caller]
    fn text(&self, tab: &WebView, promise: &str) -> String {
        self.start(tab, promise);
        self.answer(tab)
    }
}

#[test]
fn what_a_permission_gave_ends_with_it() {
    // As in the browser, pages are in another process, which gets only what it may have.
    // SAFETY: no other thread is running yet that reads it.
    unsafe {
        std::env::set_var(
            "SANDERLING_CONTENT_PROGRAM",
            env!("CARGO_BIN_EXE_sanderling"),
        );
    }
    sanderling_crypto::provider().install_default().unwrap();
    let storage =
        std::env::temp_dir().join(format!("sanderling-taken-back-{}", std::process::id()));
    let site = serve();
    let folder = storage.join("extension");
    fs::create_dir_all(&folder).unwrap();
    let manifest = json!({
        "manifest_version": 3, "name": "Test", "version": "1.0", "site": site, "action": {},
        "host_permissions": ["http://127.0.0.1/*"],
        "optional_permissions": PERMISSIONS,
        // More than Chrome allows.
        "content_security_policy": {
            "extension_pages": "script-src 'self' 'unsafe-eval' 'unsafe-inline' http://127.0.0.1:*",
        },
    });
    for (name, text) in [
        ("manifest.json", manifest.to_string().as_str()),
        ("page.html", "<!DOCTYPE html><script src=page.js></script>"),
        ("page.js", SCRIPT),
        (
            "worker.js",
            "try { postMessage(eval('1')); } catch (error) { postMessage(error.name); }",
        ),
        (
            "content.js",
            "document.documentElement.dataset.script = 'ran';",
        ),
    ] {
        fs::write(folder.join(name), text).unwrap();
    }
    let extension = Extension::load(&folder, "en-US").unwrap();
    let id = extension.id.clone();
    let extensions = Rc::new(Extensions::new(storage.join("data"), "en-US".into()));
    extensions.add(extension).unwrap();

    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 300)).unwrap());
    let servo = ServoBuilder::default()
        .opts(Opts {
            multiprocess: true,
            ..Opts::default()
        })
        .preferences(Preferences {
            network_http_proxy_uri: String::new(),
            ..Preferences::default()
        })
        .protocol_registry(extensions.protocols())
        .build();
    let content = Rc::new(UserContentManager::new(&servo));
    extensions.install(&content).unwrap();
    let page = Rc::new(Page {
        extensions: extensions.clone(),
        loaded: RefCell::default(),
    });
    let tab = || {
        WebViewBuilder::new(&servo, context.clone())
            .user_content_manager(content.clone())
            .delegate(page.clone())
            .url(Url::parse("about:blank").unwrap())
            .build()
    };
    let (own, web) = (tab(), tab());
    web.show();
    let tabs = Rc::new(TwoTabs([own.clone(), web.clone()]));
    extensions.start(&servo, context.clone(), content.clone(), tabs);
    let browser = Browser {
        servo,
        page: page.clone(),
    };
    browser.wait_until("first pages", || {
        let loaded = page.loaded.borrow();
        [&own, &web]
            .iter()
            .all(|tab| loaded.get(&tab.id()) == Some(&true))
    });

    browser.open(&own, &format!("chrome-extension://{id}/page.html"));
    let allow = || {
        browser.start(&own, "request()");
        browser.wait_until("a question", || !extensions.questions().is_empty());
        extensions.answer_question(extensions.questions()[0].0, true);
        assert_eq!(browser.answer(&own), "true");
    };
    // What is loaded of the site, whether the script is in it, and what the extension has seen.
    let look = || {
        browser.evaluate(&own, "seen.length = 0");
        browser.open(&web, &format!("{site}page"));
        let get = "Promise.all(['blocked', 'canceled'].map((path) =>
            fetch('/' + path).then((it) => it.text(), () => 'stopped')))";
        let loaded = browser.text(&web, get);
        let script = browser.evaluate(&web, "String(document.documentElement.dataset.script)");
        let seen = browser.evaluate(&own, &format!("String(seen.includes('{site}page'))"));
        let menu = extensions.button_menu(&id).len();
        (loaded, script, seen, menu)
    };
    let text = |text: &str| JSValue::String(text.into());
    let everything = || ("stopped,stopped".to_owned(), text("ran"), text("true"), 1);
    let nothing = || {
        (
            "/blocked,/canceled".to_owned(),
            text("undefined"),
            text("false"),
            0,
        )
    };

    allow();
    assert_eq!(browser.text(&own, "start()"), "undefined");
    assert_eq!(look(), everything());
    assert_eq!(browser.text(&own, "calls.idle()"), "active");
    let screens = "calls['system.display']().then((all) => all.length)";
    assert_eq!(browser.text(&own, screens), "1");
    let stores = "calls.cookies().then((all) => all.length)";
    assert_eq!(browser.text(&own, stores), "1");
    browser.text(&own, "calls.alarms()");
    assert_eq!(browser.text(&own, "calls.notifications()"), "shown");
    assert_eq!(extensions.notifications().len(), 1);

    assert_eq!(browser.text(&own, "remove()"), "true");
    let removed_at = Instant::now();
    assert!(extensions.notifications().is_empty());
    assert_eq!(look(), nothing());
    let mut refused: Vec<_> = PERMISSIONS.to_vec();
    refused.retain(|name| !name.starts_with("webRequest"));
    assert_eq!(browser.text(&own, "refused()"), refused.join(","));
    // The alarm would have come by now.
    while removed_at.elapsed() < Duration::from_millis(1500) {
        browser.turn();
    }
    assert_eq!(browser.evaluate(&own, "seen.join()"), text(""));
    let kept = fs::read(storage.join("data").join(&id).join("permissions.json")).unwrap();
    let kept: Value = serde_json::from_slice(&kept).unwrap();
    assert_eq!(kept["permissions"], json!([]));

    // What it has registered counts again once the user allows it.
    allow();
    assert_eq!(look(), everything());

    // The policy in its manifest does not count for more than what Chrome allows.
    assert_eq!(
        browser.text(&own, "run()"),
        "EvalError,EvalError,blocked,loaded,EvalError,[object WebAssembly.Module]"
    );

    // The address that an answer came from.
    assert_eq!(browser.text(&own, "redirected('from')"), "to,true,/to");
    assert_eq!(browser.text(&own, "redirected('to')"), "to,false,/to");
    // That is about pages. It once ended this request and all later ones of the extension's page.
    assert_eq!(browser.text(&own, "redirected('alone')"), "alone,false,/alone");
    assert_eq!(browser.text(&own, "redirected('to')"), "to,false,/to");
    assert_eq!(browser.text(&own, "asked('to')"), "200,to,/to");

    // Other sites decide themselves, and hear which extension asks.
    let address = format!("chrome-extension://{id}");
    assert_eq!(browser.text(&own, "elsewhere('open')"), address);
    let refused = browser.text(&own, "elsewhere('to')");
    assert!(refused.contains("CORS"), "{refused}");

    extensions.stop();
    drop(browser);
    fs::remove_dir_all(storage).unwrap();
}
