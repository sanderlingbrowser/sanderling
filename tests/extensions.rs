//! Runs a test extension on a page that does its best to interfere. All in one test, because a
//! process can have only one Servo.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use sanderling::downloads::Downloads;
use sanderling::extensions::{
    BookmarkChange, BookmarkItem, Extension, Extensions, Icon, MenuEntry, MenuKind, Tabs,
};
use servo::{
    ConsoleLogLevel, ContextMenu, DevicePoint, EmbedderControl, EventLoopWaker, InputEvent,
    JSValue, LoadStatus, MouseButton, MouseButtonAction, MouseButtonEvent, Opts, Preferences,
    RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext, StringRequest,
    UserContentManager, WebView, WebViewBuilder, WebViewDelegate, WebViewId, WorldDocumentId,
    WorldMessage,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

/// `ask` calls a function of the `chrome` API in the background page of `tests/blocker`.
const PLAIN_PAGE: &str = r#"<!DOCTYPE html><html><head><title>Plain</title><script>
    window.early = window.registered;
    window.pageValue = 7;
    window.ask = async (api, argument) => {
        delete document.documentElement.dataset.answer;
        dispatchEvent(new CustomEvent("ask", { detail: JSON.stringify({ api, argument }) }));
        for (;;) {
            const { answer } = document.documentElement.dataset;
            if (answer) return answer;
            await new Promise((resolve) => setTimeout(resolve, 5));
        }
    };
    window.get = (path) => fetch(path).then((response) => response.text(), () => "blocked");
</script></head><body><p id="p">text</p></body></html>"#;

struct Page {
    extensions: Rc<Extensions>,
    loaded: Cell<bool>,
    console: RefCell<Vec<String>>,
    menu: RefCell<Option<ContextMenu>>,
    /// Shows in place of the first one, if there is one.
    second_tab: RefCell<Option<WebView>>,
    /// Whether the first one is pinned.
    is_pinned: Cell<bool>,
}

struct TestTabs(WebView, Rc<Page>);

impl Tabs for TestTabs {
    fn all(&self) -> Vec<WebView> {
        let second = self.1.second_tab.borrow().clone();
        [self.0.clone()].into_iter().chain(second).collect()
    }

    fn active(&self) -> Option<WebViewId> {
        self.all().last().map(WebView::id)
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

    fn is_pinned(&self, _: WebViewId) -> bool {
        self.1.is_pinned.get()
    }

    fn set_pinned(&self, _: WebViewId, is_pinned: bool) -> Result<(), String> {
        self.1.is_pinned.set(is_pinned);
        self.1.extensions.tab_pinned(&self.0, is_pinned);
        Ok(())
    }

    fn open_popup(&self, _: &str) -> Result<(), String> {
        Err("not in this test".into())
    }
}

impl WebViewDelegate for Page {
    fn notify_load_status_changed(&self, webview: WebView, status: LoadStatus) {
        self.extensions.tab_load_status(&webview, status);
        self.loaded.set(status == LoadStatus::Complete);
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

    fn show_embedder_control(&self, _: WebView, control: EmbedderControl) {
        if let EmbedderControl::ContextMenu(menu) = control {
            *self.menu.borrow_mut() = Some(menu);
        }
    }

    fn show_console_message(&self, _: WebView, _: ConsoleLogLevel, message: String) {
        self.console.borrow_mut().push(message);
    }
}

struct Browser {
    servo: Servo,
    webview: WebView,
    page: Rc<Page>,
}

impl Browser {
    fn wait_until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(
                Instant::now() < deadline,
                "timed out: {what}, {:?}",
                self.page.console
            );
            self.servo.spin_event_loop();
            self.page.extensions.tick();
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn evaluate(&self, script: &str) -> JSValue {
        let result = Rc::new(RefCell::new(None));
        let result_in_callback = result.clone();
        self.webview.evaluate_javascript(script, move |value| {
            *result_in_callback.borrow_mut() = Some(value);
        });
        self.wait_until(script, || result.borrow().is_some());
        let result = result.borrow_mut().take().unwrap();
        result.unwrap_or_else(|error| panic!("{script}: {error:?}"))
    }

    fn text(&self, script: &str) -> String {
        match self.evaluate(script) {
            JSValue::String(text) => text,
            other => panic!("{script}: {other:?}"),
        }
    }

    fn open(&self, url: Url) {
        self.page.loaded.set(false);
        self.webview.load(url);
        self.wait_until("page load", || self.page.loaded.get());
    }

    fn wait_for_checks(&self) {
        let deadline = Instant::now() + TIMEOUT;
        while self.evaluate("document.documentElement.hasAttribute('data-done')")
            != JSValue::Boolean(true)
        {
            if Instant::now() > deadline {
                let last = self.evaluate("document.documentElement.dataset.last");
                let main = self.evaluate("window.fromMainWorld + document.readyState");
                panic!("no end after {last:?}, {main:?}: {:#?}", self.page.console);
            }
        }
    }
}

impl Browser {
    /// Fails if any of the page's checks has. Returns how many there were.
    fn check_results(&self) -> usize {
        let results = self.text("document.documentElement.dataset.results");
        let results: HashMap<String, serde_json::Value> = serde_json::from_str(&results).unwrap();
        let mut failed: Vec<_> = results
            .iter()
            .filter(|(_, value)| **value != true)
            .collect();
        failed.sort_by_key(|(name, _)| *name);
        assert!(failed.is_empty(), "{failed:#?}\n{:#?}", self.page.console);
        results.len()
    }

    /// Runs asynchronous code in the page, which must give a string.
    fn text_soon(&self, script: &str) -> String {
        self.evaluate(&format!(
            "delete window.answer; (async () => {{ {script} }})()
                .then((value) => window.answer = value, (error) => window.answer = `threw ${{error}}`); 0"
        ));
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match self.evaluate("window.answer") {
                JSValue::String(text) => return text,
                _ => assert!(Instant::now() < deadline, "timed out: {script}"),
            }
        }
    }
}

struct NoWaker;

impl EventLoopWaker for NoWaker {
    fn clone_box(&self) -> Box<dyn EventLoopWaker> {
        Box::new(Self)
    }

    fn wake(&self) {}
}

fn downloads_folder() -> PathBuf {
    std::env::temp_dir().join(format!("sanderling-test-downloads-{}", std::process::id()))
}

fn serve() -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let mut request = [0; 4096];
                let length = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..length]).into_owned();
                if request.contains(" /watched/redirect") {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 302 Found\r\nLocation: /watched/after\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    return;
                }
                if request.contains(" /missing") {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    return;
                }
                let (kind, body) = if request.contains(" /data.json") {
                    ("application/json", r#"{"list": [1, 2]}"#)
                } else if request.contains(" /plain") {
                    ("text/html; charset=utf-8", PLAIN_PAGE)
                } else if request.contains(" /watched/") {
                    ("text/plain", &*request)
                } else if request.contains(" /echo") || request.contains(" /ads/") {
                    // The path, to see what became of the request.
                    ("text/plain", request.split(' ').nth(1).unwrap_or_default())
                } else {
                    ("text/html; charset=utf-8", include_str!("hostile.html"))
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nX-Test: original\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    url
}

/// Scripts in frames without an address of their own.
fn check_empty_frames(browser: &Browser, site: &Url) {
    browser.open(site.join("frames").unwrap());
    // Runs before the page can use the frame, as blockers need.
    let at_once = browser.text(
        "window.heard = [];
         addEventListener('message', ({ data }) => typeof data === 'string' && heard.push(data));
         window.add = (name, properties) => {
             const frame = Object.assign(document.createElement('iframe'), { name }, properties);
             document.body.append(frame);
             return frame;
         };
         window.empty = add('empty', {});
         empty.contentDocument.documentElement.dataset.about",
    );
    assert_eq!(at_once, "complete 33px");
    let heard = browser.text_soon(
        "add('srcdoc', { srcdoc: '<p>text' });
         add('nested', { srcdoc: '<script>const inner = document.createElement(`iframe`); inner.name = `inner`; document.documentElement.append(inner); onmessage = ({ data }) => parent.postMessage(data, `*`)</scr' + 'ipt>' });
         add('sandboxed', { sandbox: 'allow-scripts', srcdoc: '<p>text' });
         add('data', { src: 'data:text/html,<p>text' });
         add('blob', { src: URL.createObjectURL(new Blob(['<p>text'], { type: 'text/html' })) });
         add('replaced', {}).src = '/frames/replaced';
         const count = 15;
         const deadline = Date.now() + 5000;
         while (heard.length < count && Date.now() < deadline) await new Promise((resolve) => setTimeout(resolve, 10));
         await new Promise((resolve) => setTimeout(resolve, 200));
         return heard.sort().join()",
    );
    assert_eq!(
        heard,
        "about empty,about inner,about nested,about replaced,about replaced,about srcdoc,\
         neither replaced,\
         origin blob,origin data,origin empty,origin inner,origin nested,origin replaced,origin replaced,\
         origin sandboxed,origin srcdoc"
    );
    let sender = browser.text_soon(
        "for (;;) {
             const { sender } = empty.contentDocument.documentElement.dataset;
             if (sender) return sender;
             await new Promise((resolve) => setTimeout(resolve, 10));
         }",
    );
    assert_eq!(sender, "about:blank true");
}

#[test]
fn extension_on_a_hostile_page() {
    sanderling_crypto::provider()
        .install_default()
        .unwrap();
    let storage = std::env::temp_dir().join(format!("sanderling-test-{}", std::process::id()));
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/extension");
    let extension = Extension::load(&folder, "en-US").unwrap();
    assert_eq!(extension.name, "Test extension");
    assert_eq!(
        Extension::load(&folder, "fr").unwrap().name,
        "Extension d'essai"
    );
    let id = extension.id.clone();
    let extensions = Extensions::new(storage.clone(), "en-US".into());
    extensions.add(extension).unwrap();
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/blocker");
    let blocker = Extension::load(&folder, "en-US").unwrap();
    assert_eq!(blocker.unsupported, Vec::<String>::new());
    let blocker_id = blocker.id.clone();
    extensions.add(blocker).unwrap();
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/watcher");
    let watcher = Extension::load(&folder, "en-US").unwrap();
    assert_eq!(watcher.unsupported, Vec::<String>::new());
    extensions.add(watcher).unwrap();
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/clicked");
    let clicked = Extension::load(&folder, "en-US").unwrap();
    assert_eq!(clicked.unsupported, Vec::<String>::new());
    let clicked_id = clicked.id.clone();
    extensions.add(clicked).unwrap();
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/panel");
    let panel = Extension::load(&folder, "en-US").unwrap();
    assert_eq!(panel.unsupported, Vec::<String>::new());
    let panel_id = panel.id.clone();
    extensions.add(panel).unwrap();

    let rendering_context =
        Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(500, 500)).unwrap());
    rendering_context.make_current().unwrap();
    let mut preferences = Preferences::default();
    preferences.dom_adoptedstylesheet_enabled = true;
    preferences.network_http_proxy_uri = String::new();
    preferences.network_https_proxy_uri = String::new();
    let extensions = Rc::new(extensions);
    let hosts = storage.join("hosts");
    fs::write(&hosts, "127.0.0.1 plain.example\n").unwrap();
    let options = Opts {
        host_file: Some(hosts),
        ..Default::default()
    };
    extensions.set_downloads(Downloads::new(downloads_folder(), Arc::new(NoWaker)));
    let servo = ServoBuilder::default()
        .opts(options)
        .preferences(preferences)
        .protocol_registry(extensions.protocols())
        .build();
    servo.setup_logging();
    let content = Rc::new(UserContentManager::new(&servo));
    extensions.install(&content).unwrap();
    let page = Rc::new(Page {
        extensions: extensions.clone(),
        loaded: Cell::new(false),
        console: RefCell::default(),
        menu: RefCell::default(),
        second_tab: RefCell::default(),
        is_pinned: Cell::default(),
    });
    let webview = WebViewBuilder::new(&servo, rendering_context.clone())
        .user_content_manager(content.clone())
        .delegate(page.clone())
        .url(Url::parse("about:blank").unwrap())
        .build();
    // Also before there is any page, as after a start with an empty tab.
    assert!(extensions.ids().iter().all(|id| extensions.button(id).is_some()));
    extensions.start(
        &servo,
        rendering_context,
        content,
        Rc::new(TestTabs(webview.clone(), page.clone())),
    );
    let browser = Browser {
        servo,
        webview,
        page,
    };
    let site = serve();

    browser.wait_until("first page", || browser.page.loaded.get());
    browser.open(site.clone());
    browser.wait_for_checks();

    // What the extension saw.
    println!("{} checks", browser.check_results());

    // What the page saw.
    assert_eq!(browser.text("window.leaks.join()"), "");
    assert_eq!(
        browser.text("typeof startState + typeof window.chrome + typeof __sanderlingHost"),
        "undefined".repeat(3)
    );
    assert_eq!(
        browser.text("typeof target.worldExpando + typeof document.worldExpando"),
        "undefined".repeat(2)
    );
    assert_eq!(
        browser.text("typeof window.stringTimerRan + fromMainWorld"),
        "undefined".repeat(2)
    );
    assert_eq!(browser.text("document.getElementById('made-by-world').constructor === HTMLParagraphElement ? 'ours' : 'not ours'"), "ours");
    let read = browser.text("Object.entries(window.detailRead).flat().join()");
    assert!(
        !read.contains("leak") && !read.contains("ran") && !read.contains("call,1"),
        "{read}"
    );
    println!("the page reading an extension's object: {read}");

    // Pages the extension is not for.
    browser.open(site.join("excluded").unwrap());
    thread::sleep(Duration::from_millis(100));
    assert_eq!(
        browser.evaluate("document.documentElement.hasAttribute('data-done')"),
        JSValue::Boolean(false)
    );
    assert_eq!(
        browser.text("getComputedStyle(styled).width === '123px' ? 'styled' : 'plain'"),
        "plain"
    );

    // Again, with what was stored before.
    browser.open(site.join("again").unwrap());
    browser.wait_for_checks();

    // The extension's own page.
    let mut page = Url::parse(&format!("chrome-extension://{id}/page.html")).unwrap();
    page.query_pairs_mut().append_pair("site", site.as_str());
    browser.open(page);
    browser.wait_for_checks();
    println!("{} checks in the extension's page", browser.check_results());
    assert_eq!(
        browser.text("document.documentElement.dataset.lastError"),
        "undefined"
    );

    // The background page sleeps, and wakes for an alarm, a command and a message.
    let state = |key: &str| {
        browser.text_soon(&format!(
            "return JSON.stringify((await chrome.storage.session.get('{key}')).{key} ?? null)"
        ))
    };
    assert_eq!(state("starts"), "1");
    assert!(extensions.is_awake(&id));
    extensions.set_idle_limit(Duration::from_millis(200));
    browser.wait_until("sleep", || !extensions.is_awake(&id));
    browser.text_soon("await chrome.alarms.create('soon', { when: Date.now() + 300 }); return ''");
    assert!(!extensions.is_awake(&id));
    browser.wait_until("alarm", || extensions.is_awake(&id));
    browser.wait_until("sleep", || !extensions.is_awake(&id));
    assert_eq!(state("alarm"), r#""soon""#);
    assert_eq!(state("starts"), "2");
    assert_eq!(extensions.shortcuts()[0].keys, "Alt+Shift+Y");
    assert!(extensions.run_command(&id, "do-it").is_none());
    browser.wait_until("sleep", || !extensions.is_awake(&id));
    assert_eq!(state("command"), r#"["do-it",1]"#);
    let asked =
        browser.text_soon("return JSON.stringify(await chrome.runtime.sendMessage({ ping: 4 }))");
    assert_eq!(asked, r#"{"pong":5}"#);
    assert_eq!(state("starts"), "4");
    // From here on it stays open, as what it has heard is gone when it closes. The time that Chrome gives it.
    extensions.set_idle_limit(Duration::from_secs(30));
    let popup = extensions.run_command(&id, "_execute_action").unwrap();
    assert_eq!(popup.path(), "/page.html");

    // What web pages can get of the extension.
    browser.open(site.join("excluded").unwrap());
    let fetch = |path: &str| {
        browser.text_soon(&format!(
            "return await (await fetch('chrome-extension://{id}/{path}')).text()"
        ))
    };
    assert_eq!(fetch("accessible/file.txt"), "for web pages\n");
    for path in [
        "page.html",
        "manifest.json",
        "_generated_background_page.html",
        "_sanderling/fetch?http%3A%2F%2F127.0.0.1%2F",
    ] {
        assert!(fetch(path).starts_with("threw"), "{path}");
    }
    let sender = browser.text_soon(
        "const frame = document.createElement('iframe');
         frame.src = '/in-frame';
         document.body.append(frame);
         for (;;) {
             const sender = frame.contentDocument.documentElement?.dataset.sender;
             if (sender) return sender;
             await new Promise((resolve) => setTimeout(resolve, 10));
         }",
    );
    assert_eq!(sender, "[true,true]");
    let frame = browser.text_soon(&format!(
        "const frame = document.createElement('iframe');
         frame.src = 'chrome-extension://{id}/page.html';
         const loaded = new Promise((resolve) => frame.onload = resolve);
         document.body.append(frame);
         await loaded;
         return typeof frame.contentWindow.chrome"
    ));
    assert!(frame.starts_with("threw SecurityError"), "{frame}");
    // To its end: otherwise the next wait for a page takes the end of this one for its own.
    browser.page.loaded.set(false);
    browser.evaluate(&format!("location = 'chrome-extension://{id}/page.html'"));
    browser.wait_until("error page", || browser.page.loaded.get());
    assert_eq!(browser.text("document.title"), "Error loading page");

    // An early script on a page that cannot be loaded.
    let mut unreachable = site.join("unreachable").unwrap();
    let unused = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = unused.local_addr().unwrap().port();
    drop(unused);
    unreachable.set_port(Some(port)).unwrap();
    browser.open(unreachable.clone());
    assert_eq!(browser.text("location.href"), unreachable.as_str());
    assert_eq!(browser.text("document.title"), "Error loading page");
    assert_eq!(browser.text("String(window.early)"), "0 1");

    check_empty_frames(&browser, &site);
    check_blocker(&browser, &site, &blocker_id);
    check_watcher(&browser, &site);
    check_clicked(&browser, &site, &clicked_id);
    check_side_panel(&browser, &panel_id);

    extensions.stop();
    drop(browser);
    let stored = fs::read_to_string(storage.join(&id).join("local.json")).unwrap();
    assert_eq!(stored, r#"{"a":[1,{"b":"é"}]}"#);
    fs::remove_dir_all(storage).unwrap();
    fs::remove_dir_all(downloads_folder()).unwrap();
}

/// What the browser itself gets, as it does for newer versions and lists.
fn get_for_browser(browser: &Browser, url: Url) -> Option<String> {
    let downloader = browser.servo.network_manager().downloader();
    let getting = thread::spawn(move || downloader.get(url, 10_000));
    browser.wait_until("the browser's own file", || getting.is_finished());
    let content = getting.join().unwrap()?;
    Some(String::from_utf8(content).unwrap())
}

fn check_blocker(browser: &Browser, site: &Url, id: &str) {
    let extensions = &browser.page.extensions;
    let get = |path: &str| browser.text_soon(&format!("return await get('{path}')"));
    let ask = |call: &str| browser.text_soon(&format!("return await ask({call})"));

    // Rules from files.
    browser.open(site.join("plain").unwrap());
    assert_eq!(browser.text("ownScript"), "number undefined");
    assert_eq!(
        ask(
            "'declarativeNetRequest.setExtensionActionOptions', { displayActionCountAsBadgeText: true }"
        ),
        "null"
    );
    assert_eq!(get("/echo"), "/echo");
    assert_eq!(extensions.button(id).unwrap().badge, "");
    assert_eq!(get("/ads/1"), "blocked");
    let own = |path: &str| get_for_browser(browser, site.join(path).unwrap());
    assert_eq!(own("/ads/1").as_deref(), Some("/ads/1"));
    let own_words = own("/echo?a=1&track=2");
    assert_eq!(own_words.as_deref(), Some("/echo?a=1&track=2"));
    assert_eq!(get("/ads/allowed"), "/ads/allowed");
    let button = extensions.button(id).unwrap();
    assert_eq!((&*button.title, &*button.badge), ("Blocks things", "1"));
    assert!(extensions.take_buttons_changed());
    assert_eq!(get("/echo?a=%20&track=2&b=3"), "/echo?a=%20&b=3");
    let header = |path: &str| {
        browser.text_soon(&format!(
            "return (await fetch('{path}')).headers.get('x-test')"
        ))
    };
    assert_eq!(header("/echo"), "original");
    assert_eq!(header("/echo/headers"), "changed");
    let load = "const element = document.createElement(kind);
         element.src = path;
         const loaded = new Promise((resolve) => {
             element.onload = () => resolve('loaded');
             element.onerror = () => resolve('failed');
         });
         document.body.append(element);
         const result = await loaded;";
    let replaced = browser.text_soon(&format!(
        "const kind = 'script', path = '/ads/replaced.js'; {load} return result + window.stub"
    ));
    assert_eq!(replaced, "loadedhttp:");
    let frame = browser.text_soon(&format!(
        "const kind = 'iframe', path = '/ads/frame'; {load} return `[${{element.contentDocument.body.textContent}}]`"
    ));
    assert_eq!(frame, "[]");

    // Rules that change while the browser runs.
    assert_eq!(get("/echo/more/"), "/echo/more/");
    assert_eq!(
        ask("'declarativeNetRequest.getEnabledRulesets'"),
        r#"["main"]"#
    );
    ask(
        "'declarativeNetRequest.updateEnabledRulesets', { enableRulesetIds: ['more'], disableRulesetIds: ['main'] }",
    );
    assert_eq!(get("/echo/more/"), "blocked");
    assert_eq!(get("/ads/1"), "/ads/1");
    ask("'declarativeNetRequest.updateEnabledRulesets', { enableRulesetIds: ['main'] }");
    assert!(
        ask("'declarativeNetRequest.updateEnabledRulesets', { enableRulesetIds: ['none'] }")
            .contains("Invalid ruleset")
    );
    for kind in ["Dynamic", "Session"] {
        let rule = format!(
            "{{ id: 1, action: {{ type: 'block' }}, condition: {{ regexFilter: '/{kind}/[0-9]+$' }} }}"
        );
        ask(&format!(
            "'declarativeNetRequest.update{kind}Rules', {{ addRules: [{rule}] }}"
        ));
        assert_eq!(get(&format!("/echo/{kind}/12")), "blocked");
        assert_eq!(get(&format!("/echo/{kind}/a")), format!("/echo/{kind}/a"));
        let again = ask(&format!(
            "'declarativeNetRequest.update{kind}Rules', {{ addRules: [{rule}] }}"
        ));
        assert!(again.contains("unique ID"), "{again}");
        assert!(
            ask(&format!(
                "'declarativeNetRequest.get{kind}Rules', {{ ruleIds: [1, 2] }}"
            ))
            .contains("regexFilter")
        );
    }

    // Not even a rule for everything keeps the browser from its own files.
    let everything =
        "{ id: 9, priority: 100, action: { type: 'block' }, condition: { urlFilter: '*' } }";
    ask(&format!(
        "'declarativeNetRequest.updateSessionRules', {{ addRules: [{everything}] }}"
    ));
    assert_eq!(get("/echo/any"), "blocked");
    assert_eq!(own("/echo/any").as_deref(), Some("/echo/any"));
    ask("'declarativeNetRequest.updateSessionRules', { removeRuleIds: [9] }");
    assert_eq!(get("/echo/any"), "/echo/any");

    // Scripts and styles for an open page.
    let run = |details: &str| {
        ask(&format!(
            "'scripting.executeScript', {{ target: {{}}, {details} }}"
        ))
    };
    let result = |details: &str| {
        let frames: serde_json::Value = serde_json::from_str(&run(details)).unwrap();
        assert_eq!(frames[0]["frameId"], 0, "{frames}");
        frames[0]["result"].clone()
    };
    assert_eq!(
        result("func: 'async (a, b) => [a + b, inWorld, typeof pageValue]', args: [1, 2]"),
        serde_json::json!([3, "yes", "undefined"])
    );
    assert_eq!(result("files: ['file.js']"), "yes Plain");
    assert_eq!(
        result("func: '() => ({ a: pageValue })', world: 'MAIN'"),
        serde_json::json!({ "a": 7 })
    );
    assert!(run("files: ['missing.js']").contains("Could not load"));
    let frames = browser.text_soon(
        "window.empty = document.createElement('iframe'); document.body.append(empty);
         const answer = await ask('scripting.executeScript', { target: { allFrames: true }, func: '() => location.href' });
         empty.remove();
         return JSON.parse(answer).map(({ result }) => new URL(result).pathname).sort().join()",
    );
    assert_eq!(frames, "/ads/frame,/plain,blank");
    let css = "{ target: {}, css: '#p { width: 77px !important }' }";
    assert_eq!(
        ask(&format!("'scripting.insertCSS', {css}"))
            .matches("frameId")
            .count(),
        0
    );
    assert_eq!(browser.text("getComputedStyle(p).width"), "77px");
    ask(&format!("'scripting.removeCSS', {css}"));
    assert_ne!(browser.text("getComputedStyle(p).width"), "77px");

    // The page and an extension each have their own list of stylesheets.
    let sheet = |css: &str| {
        format!(
            "const sheet = new CSSStyleSheet(); sheet.replaceSync(\"{css}\"); document.adoptedStyleSheets.push(sheet); return document.adoptedStyleSheets.length;"
        )
    };
    browser.text_soon(&format!(
        "(() => {{ {} }})(); return ''",
        sheet("#p { width: 55px }")
    ));
    let in_world = format!("func: `() => {{ {} }}`", sheet("#p { height: 44px }"));
    assert_eq!(result(&in_world), 1, "{:?}", browser.page.console);
    let size = "const { width, height } = getComputedStyle(p); return width + height";
    assert_eq!(browser.text_soon(size), "55px44px");
    result("func: '() => { document.adoptedStyleSheets = [] }'");
    assert!(browser.text_soon(size).starts_with("55px") && browser.text_soon(size) != "55px44px");
    assert_eq!(
        browser.text("String(document.adoptedStyleSheets.length)"),
        "1"
    );

    // More content scripts, for the next page.
    ask(
        "'scripting.registerContentScripts', [{ id: 'a', js: ['/registered.js'], matches: ['<all_urls>'], runAt: 'document_start', world: 'MAIN' }]",
    );
    assert!(
        ask("'scripting.getRegisteredContentScripts'").contains("\"persistAcrossSessions\":true")
    );
    browser.open(site.join("plain?2").unwrap());
    assert_eq!(browser.text("window.early"), "undefinedloading");
    ask("'scripting.unregisterContentScripts', { ids: ['a'] }");
    assert_eq!(ask("'scripting.getRegisteredContentScripts'"), "[]");
    browser.open(site.join("plain?3").unwrap());
    assert_eq!(browser.text("typeof window.early"), "undefined");

    check_menus(browser, site, id);
    check_notifications(browser, id);
    check_bookmarks(browser);
    check_tabs(browser);
    check_cookies(browser, site);
    check_user_scripts(browser, site);
    check_downloads(browser, site, id);
    check_idle(browser);
    let expected = serde_json::json!([
        null,
        ["exclusive a"],
        "no",
        "late",
        "exclusive",
        "done",
        "b",
        "c",
        "b",
        "c",
        "b",
        "c",
        0
    ]);
    assert_eq!(crate::ask(browser, "'locks'"), expected);
    let expected = serde_json::json!({
        "missing": "undefined,undefined,undefined,undefined,undefined",
        "replaced": true,
        "isWorker": true,
        "name": "[object ServiceWorkerGlobalScope]",
        "canvas": true,
        "worker": "function"
    });
    assert_eq!(crate::ask(browser, "'surroundings'"), expected);

    // A page that is not to be opened.
    browser.open(site.join("strict/page").unwrap());
    assert_eq!(
        browser.text("document.title + location.pathname"),
        "Stopped/stopped.html"
    );
    // One that is not to be opened because of what the site answers.
    browser.open(site.join("echo/typed").unwrap());
    assert_eq!(
        browser.text("document.title + location.pathname"),
        "Stopped/stopped.html"
    );
    browser.open(site.join("plain/typed").unwrap());
    assert_eq!(browser.text("document.title"), "Plain");
}

fn check_menus(browser: &Browser, site: &Url, id: &str) {
    let extensions = &browser.page.extensions;
    browser.open(site.join("plain?menu").unwrap());
    browser.evaluate(
        "document.body.innerHTML = '<style>body { margin: 0 } div { height: 100px; font-size: 40px }</style>'
            + '<div>nothing</div><div id=text>selected</div><div><a href=/there>link</a></div>'
            + '<iframe srcdoc=\"<body>frame\"></iframe>';
         getSelection().selectAllChildren(document.getElementById('text')); 0",
    );
    let open = |y: f32| {
        let point = DevicePoint::new(20.0, y).into();
        for action in [MouseButtonAction::Down, MouseButtonAction::Up] {
            let event = MouseButtonEvent::new(action, MouseButton::Secondary, point);
            browser
                .webview
                .notify_input_event(InputEvent::MouseButton(event));
        }
        browser.wait_until("menu", || browser.page.menu.borrow().is_some());
        let menu = browser.page.menu.take().unwrap();
        let info = menu.element_info().clone();
        menu.dismiss();
        (extensions.menu(&info), info)
    };
    let labels = |entries: &[MenuEntry]| -> Vec<String> {
        let mut labels = Vec::new();
        for entry in entries {
            assert_eq!(entry.extension_id, id);
            labels.push(format!("{} {}", entry.depth, entry.label));
        }
        labels
    };
    let clicked = || -> serde_json::Value {
        serde_json::from_str(&browser.text_soon("return await ask('clicked')")).unwrap()
    };

    let (entries, info) = open(130.0);
    let expected = ["0 Test blocker", "1 Anything", "1 Find “selected”"];
    assert_eq!(labels(&entries), expected);
    let find = serde_json::json!("find");
    extensions.menu_clicked(browser.webview.id(), id, &find, &info);
    let click = clicked();
    assert_eq!(click["menuItemId"], "find");
    assert_eq!(click["selectionText"], "selected");
    assert_eq!(click["frameId"], 0);
    let address = site.join("plain?menu").unwrap();
    assert_eq!(click["pageUrl"], address.as_str());
    assert_eq!(click["tab"], address.as_str());

    browser.evaluate("getSelection().removeAllRanges(); 0");
    let (entries, _) = open(30.0);
    assert_eq!(labels(&entries), ["0 Anything"]);

    let (entries, info) = open(230.0);
    let expected = ["0 Test blocker", "1 Anything", "1 Links", "2 Check"];
    assert_eq!(labels(&entries), expected);
    let check = serde_json::json!("check");
    assert_eq!(
        entries[3].kind,
        MenuKind::Item {
            id: check.clone(),
            is_checked: false
        }
    );
    extensions.menu_clicked(browser.webview.id(), id, &check, &info);
    let click = clicked();
    assert_eq!(click["linkUrl"], site.join("there").unwrap().as_str());
    assert_eq!(
        (&click["wasChecked"], &click["checked"]),
        (&false.into(), &true.into())
    );

    let (_, info) = open(330.0);
    let any = serde_json::json!("any");
    extensions.menu_clicked(browser.webview.id(), id, &any, &info);
    let click = clicked();
    assert_eq!(click["frameUrl"], "about:srcdoc");
    assert!(click["frameId"].as_u64().unwrap() > 0);
    assert_eq!(click["pageUrl"], address.as_str());
}

/// What `tests/blocker` answers, as JSON.
fn ask(browser: &Browser, call: &str) -> serde_json::Value {
    let answer = browser.text_soon(&format!("return await ask({call})"));
    serde_json::from_str(&answer).unwrap_or_else(|error| panic!("{call}: {error}: {answer}"))
}

fn check_notifications(browser: &Browser, id: &str) {
    let extensions = &browser.page.extensions;
    let name = ask(
        browser,
        "'notifications.create', { type: 'progress', iconUrl: 'data:image/png;base64,AAAA', title: 'Title',
            message: 'Message', progress: 40, buttons: [{ title: 'Yes' }], requireInteraction: true }",
    );
    let name = name.as_str().unwrap();
    assert!(extensions.take_notifications_changed());
    let shown = extensions.notifications();
    assert_eq!(shown.len(), 1);
    assert_eq!((&*shown[0].extension_id, &*shown[0].id), (id, name));
    assert_eq!((&*shown[0].title, &*shown[0].message), ("Title", "Message"));
    assert_eq!(shown[0].icon, Some(Icon::Data("AAAA".into())));
    assert_eq!(
        (shown[0].progress, &*shown[0].buttons[0]),
        (Some(40), "Yes")
    );
    let wrong = ask(
        browser,
        "'notifications.create', { type: 'basic', title: 'No message' }",
    );
    assert!(wrong.as_str().unwrap().contains("missing"), "{wrong}");

    extensions.notification_clicked(id, name);
    extensions.notification_button_clicked(id, name, 0);
    extensions.close_notification(id, name);
    let expected = serde_json::json!([
        ["onClicked", name],
        ["onButtonClicked", name, 0],
        ["onClosed", name, true]
    ]);
    assert_eq!(ask(browser, "'heard'"), expected);
    assert!(extensions.notifications().is_empty());
}

/// The user opens a tab, and closes it again.
fn check_tabs(browser: &Browser) {
    let page = &browser.page;
    let first = ask(browser, "'tabs.query', { active: true }")[0]["id"].clone();
    let context = SoftwareRenderingContext::new(PhysicalSize::new(300, 200)).unwrap();
    let second = WebViewBuilder::new(&browser.servo, Rc::new(context)).build();
    *page.second_tab.borrow_mut() = Some(second.clone());
    page.extensions.tick();
    let id = ask(browser, "'tabs.query', { active: true }")[0]["id"].clone();
    assert_ne!(id, first);
    let window = 1;
    let expected = serde_json::json!([
        ["onCreated", id],
        ["onActivated", { "tabId": id, "windowId": window }]
    ]);
    assert_eq!(ask(browser, "'heard'"), expected);
    // Nothing is said twice.
    page.extensions.tick();
    assert_eq!(ask(browser, "'heard'"), serde_json::json!([]));
    page.second_tab.take();
    page.extensions.tab_closed(second.id());
    let expected = serde_json::json!([
        ["onRemoved", id],
        ["onActivated", { "tabId": first, "windowId": window }]
    ]);
    page.extensions.tick();
    assert_eq!(ask(browser, "'heard'"), expected);
}

fn check_bookmarks(browser: &Browser) {
    let extensions = &browser.page.extensions;
    let page = |title: &str| BookmarkItem {
        title: title.into(),
        url: Some("https://a.example/".into()),
        children: Vec::new(),
    };
    extensions.set_bookmarks(vec![page("a")], Vec::new());
    let tree = ask(browser, "'bookmarks.getTree'");
    let first = &tree[0]["children"][0]["children"][0];
    assert_eq!(
        (&first["title"], &first["parentId"]),
        (&"a".into(), &"1".into())
    );
    let made = ask(
        browser,
        "'bookmarks.create', { title: 'folder', parentId: '1' }",
    );
    assert_eq!(made["index"], 1);
    let place = vec![0, 1];
    let item = BookmarkItem {
        title: "folder".into(),
        url: None,
        children: Vec::new(),
    };
    let change = BookmarkChange::Insert {
        place,
        item: item.clone(),
    };
    assert_eq!(extensions.take_bookmark_changes(), [change]);
    // The browser has done the same, and then the user changes a name.
    extensions.set_bookmarks(vec![page("a"), item.clone()], Vec::new());
    extensions.set_bookmarks(vec![page("b"), item], Vec::new());
    let expected = serde_json::json!([["onCreated", made["id"]], ["onChanged", first["id"]]]);
    assert_eq!(ask(browser, "'heard'"), expected);
}

fn check_cookies(browser: &Browser, site: &Url) {
    let call = |name: &str, details: &str| {
        let url = site.join("plain").unwrap();
        ask(
            browser,
            &format!("'cookies.{name}', {{ url: '{url}', {details} }}"),
        )
    };
    let hidden = call(
        "set",
        "name: 'c', value: '1', httpOnly: true, expirationDate: 9e9",
    );
    let expected = serde_json::json!({
        "name": "c", "value": "1", "domain": "127.0.0.1", "hostOnly": true, "path": "/",
        "secure": false, "httpOnly": true, "sameSite": "unspecified", "session": false,
        "storeId": "0", "expirationDate": hidden["expirationDate"],
    });
    assert_eq!(hidden, expected);
    // Pages do not see this one, and set another.
    assert_eq!(
        browser.text("document.cookie = 'd=x'; document.cookie"),
        "d=x"
    );
    assert_eq!(call("get", "name: 'c'"), expected);
    call("set", "name: 'c', value: '2'");
    let found = ask(browser, "'cookies.getAll', { domain: '127.0.0.1' }");
    let mut found: Vec<_> = found.as_array().unwrap().iter().collect();
    found.sort_by_key(|cookie| cookie["name"].to_string());
    let found: Vec<_> = found
        .iter()
        .map(|cookie| (&cookie["value"], &cookie["session"]))
        .collect();
    assert_eq!(
        found,
        [(&"2".into(), &true.into()), (&"x".into(), &true.into())]
    );
    assert_eq!(call("remove", "name: 'c'")["name"], "c");
    assert!(call("remove", "name: 'c'").is_null());
    assert!(call("get", "name: 'c'").is_null());
    let expected = serde_json::json!([
        [false, "explicit", "1"],
        [false, "explicit", "x"],
        [true, "overwrite", "1"],
        [false, "explicit", "2"],
        [true, "explicit", "2"],
    ]);
    assert_eq!(ask(browser, "'heard'"), expected);
    // It has no permission for other sites.
    let other = ask(
        browser,
        "'cookies.get', { url: 'https://a.example/', name: 'c' }",
    );
    assert!(
        other.as_str().unwrap().contains("No host permissions"),
        "{other}"
    );
}

fn check_downloads(browser: &Browser, site: &Url, id: &str) {
    let folder = downloads_folder();
    let url = site.join("echo").unwrap();
    let done = |id: &serde_json::Value| {
        let mut found = serde_json::Value::Null;
        for _ in 0..500 {
            let query = format!("'downloads.search', {{ id: {id}, state: 'complete' }}");
            found = ask(browser, &query).get(0).cloned().unwrap_or_default();
            if !found.is_null() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        found
    };
    let first = ask(
        browser,
        &format!("'downloads.download', {{ url: '{url}?a', filename: 'sub/a: b.txt' }}"),
    );
    let item = done(&first);
    let path = folder.join("sub").join("a_ b.txt");
    assert_eq!(item["filename"], *path.to_string_lossy());
    assert_eq!(fs::read_to_string(&path).unwrap(), "/echo?a");
    assert_eq!(
        (&item["fileSize"], &item["mime"], &item["byExtensionId"]),
        (&7.into(), &"text/plain".into(), &id.into())
    );
    assert_eq!(item["exists"], true);

    // The address is taken back as soon as the download has started.
    let blob = ask(browser, "'downloadBlob', 'from a script'");
    done(&blob);
    let text = fs::read_to_string(folder.join("blob.txt")).unwrap();
    assert_eq!(text, "from a script");
    let data = ask(
        browser,
        "'downloads.download', { url: 'data:text/plain,b', filename: 'blob.txt', conflictAction: 'overwrite' }",
    );
    done(&data);
    assert_eq!(fs::read_to_string(folder.join("blob.txt")).unwrap(), "b");

    for (options, error) in [
        ("url: 'data:,a', filename: '../a.txt'", "Invalid filename"),
        ("url: 'data:,a', filename: '/a.txt'", "Invalid filename"),
        ("url: 'file:///etc/passwd'", "Invalid URL"),
        ("url: 'nowhere'", "Invalid URL"),
        ("url: 'blob:https://a.test/b'", "Invalid URL"),
    ] {
        let answer = ask(browser, &format!("'downloads.download', {{ {options} }}"));
        assert!(answer.as_str().unwrap().contains(error), "{answer}");
    }
    let missing = site.join("missing").unwrap();
    let missing = ask(
        browser,
        &format!("'downloads.download', {{ url: '{missing}' }}"),
    );
    let found = ask(browser, &format!("'downloads.search', {{ id: {missing} }}"));
    assert_eq!(found[0]["state"], "interrupted");
    assert_eq!(found[0]["error"], "SERVER_BAD_CONTENT");

    ask(browser, "'heard'");
    assert!(ask(browser, &format!("'downloads.removeFile', {first}")).is_null());
    assert!(!path.exists());
    let erased = ask(
        browser,
        "'downloads.erase', { query: ['a_', '-blob'], orderBy: ['-startTime'] }",
    );
    assert_eq!(erased, serde_json::json!([first]));
    let left = ask(browser, "'downloads.search', { orderBy: ['-startTime'] }");
    let left: Vec<_> = left
        .as_array()
        .unwrap()
        .iter()
        .map(|it| &it["id"])
        .collect();
    assert_eq!(left, [&missing, &data, &blob]);
    let expected =
        serde_json::json!([["onChanged", first, null, null, false], ["onErased", first]]);
    assert_eq!(ask(browser, "'heard'"), expected);
}

fn check_idle(browser: &Browser) {
    let extensions = &browser.page.extensions;
    extensions.note_input(Instant::now());
    assert_eq!(ask(browser, "'idle.queryState', 15"), "active");
    assert!(ask(browser, "'idle.setDetectionInterval', 30").is_null());
    let Some(before) = Instant::now().checked_sub(Duration::from_secs(40)) else {
        return;
    };
    ask(browser, "'heard'");
    // On Windows the whole system counts.
    if cfg!(not(windows)) {
        extensions.note_input(before);
        assert_eq!(ask(browser, "'idle.queryState', 60"), "active");
        assert_eq!(ask(browser, "'idle.queryState', 35"), "idle");
        extensions.note_input(Instant::now());
        assert_eq!(ask(browser, "'idle.queryState', 15"), "active");
        assert_eq!(
            ask(browser, "'heard'"),
            serde_json::json!([["idle"], ["active"]])
        );
    }
}

fn check_user_scripts(browser: &Browser, site: &Url) {
    ask(browser, "'userScripts.configureWorld', { messaging: true }");
    let made = ask(
        browser,
        r#"'userScripts.register', [
            { id: 'apart', matches: ['<all_urls>'], js: [{ code: `
                chrome.runtime.sendMessage('hello').then((answer) => {
                    document.documentElement.dataset.apart = [answer, typeof inWorld, typeof chrome.storage];
                });
                // The page's own scripts run with the page's things, whoever adds them, and get a
                // copy of what an event brings.
                const added = document.createElement('script');
                added.textContent = \`var ownScript = typeof pageValue;
                    addEventListener('tell', ({ detail }) => window.told = JSON.stringify(detail));\`;
                document.documentElement.append(added);
                dispatchEvent(new CustomEvent('tell', { detail: { list: [1, { a: 'b' }] } }));
                dispatchEvent(new CustomEvent('told'));` }] },
            { id: 'page', includeGlobs: ['*plain?user*'], runAt: 'document_start', world: 'MAIN',
              js: [{ code: 'var fromUser = 1;' }, { code: 'fromUser += 1;' }] },
            { id: 'elsewhere', matches: ['*://a.example/*'], js: [{ code: 'fromUser = 0' }], world: 'MAIN' },
        ]"#,
    );
    assert!(made.is_null(), "{made}");
    browser.open(site.join("plain?user").unwrap());
    let apart = browser.text_soon(
        "for (;;) {
             const { apart } = document.documentElement.dataset;
             if (apart) return `${apart},${fromUser}`;
             await new Promise((resolve) => setTimeout(resolve, 5));
         }",
    );
    assert_eq!(apart, "hello, ?user,undefined,undefined,2");
    assert_eq!(
        browser.text("ownScript + told"),
        r#"number{"list":[1,{"a":"b"}]}"#
    );
    let ran = ask(
        browser,
        "'userScripts.execute', { target: {}, world: 'MAIN', js: [{ code: 'fromUser + pageValue' }] }",
    );
    assert_eq!(ran[0]["result"], 9);
    ask(
        browser,
        "'userScripts.unregister', { ids: ['apart', 'page'] }",
    );
    let left = ask(browser, "'userScripts.getScripts'");
    assert_eq!(left.as_array().unwrap().len(), 1);
    assert_eq!(left[0]["world"], "MAIN");
    browser.open(site.join("plain?user").unwrap());
    assert_eq!(browser.text("typeof fromUser"), "undefined");
}

/// `tests/clicked` has permission for nothing until the user clicks.
fn check_clicked(browser: &Browser, site: &Url, id: &str) {
    let extensions = &browser.page.extensions;
    let wait = || {
        browser.text_soon(
            "for (;;) {
                 const { clicked } = document.documentElement.dataset;
                 if (clicked) return clicked;
                 await new Promise((resolve) => setTimeout(resolve, 5));
             }",
        )
    };
    let click = |name: &str| {
        let page = site.join(&format!("plain?{name}")).unwrap();
        // The grant for the page before must not count for this one.
        browser.open(Url::parse("about:blank").unwrap());
        browser.open(page.clone());
        assert_eq!(extensions.click(id), None);
        page
    };
    let page = click("write");
    assert_eq!(wait(), page.as_str());
    click("capture");
    assert_eq!(wait(), "data:image/png;base64,iVBORw0K");

    let question = || {
        browser.wait_until("a question", || !extensions.questions().is_empty());
        extensions.questions().remove(0)
    };
    click("ask");
    let (number, name, wish) = question();
    assert_eq!(name, "Test of clicks");
    assert!(wish.contains("everything on a.example"), "{wish}");
    assert!(wish.contains("your bookmarks"), "{wish}");
    extensions.answer_question(number, false);
    assert_eq!(wait(), r#"[false,"undefined",false,[],0]"#);
    click("ask");
    extensions.answer_question(question().0, true);
    assert_eq!(
        wait(),
        r#"[false,"undefined",true,["https://a.example/*"],1]"#
    );
    click("remove");
    assert_eq!(
        wait(),
        r#"["You cannot remove required permissions.",true,false]"#
    );
    let new_tab = extensions.new_tab_page().unwrap();
    assert_eq!(
        new_tab.as_str(),
        format!("chrome-extension://{id}/new.html")
    );
}

fn check_watcher(browser: &Browser, site: &Url) {
    let page = site.join("plain").unwrap();
    browser.open(page.clone());
    let get = |path: &str| browser.text_soon(&format!("return await get('/watched/{path}')"));
    let take = || -> Vec<serde_json::Value> {
        // What the network's threads have said by now goes first.
        thread::sleep(Duration::from_millis(50));
        let log = browser.text_soon(
            "delete document.documentElement.dataset.log;
             dispatchEvent(new Event('take-log'));
             for (;;) {
                 const { log } = document.documentElement.dataset;
                 if (log) return log;
                 await new Promise((resolve) => setTimeout(resolve, 5));
             }",
        );
        serde_json::from_str(&log).unwrap()
    };
    let injected = browser.text_soon(
        "dispatchEvent(new CustomEvent('take-log', { detail: 'inject' }));
         for (;;) {
             const { log } = document.documentElement.dataset;
             if (log) return log;
             await new Promise((resolve) => setTimeout(resolve, 5));
         }",
    );
    assert_eq!(injected, r#""3px,normal,http:,7px0,1px0,false,true""#);
    let names = |log: &[serde_json::Value]| {
        let names: Vec<_> = log.iter().map(|e| e["event"].as_str().unwrap()).collect();
        names.join(" ")
    };
    take();

    let sent = get("one").to_ascii_lowercase();
    assert!(sent.contains("x-added: by the watcher"), "{sent}");
    assert!(!sent.contains("accept-language"), "{sent}");
    assert!(sent.contains("user-agent: "), "{sent}");
    let log = take();
    assert_eq!(
        names(&log),
        "onBeforeRequest onSendHeaders onResponseStarted onCompleted"
    );
    assert_eq!(log[1]["added"], true);
    let first = &log[0];
    assert_eq!(first["type"], "xmlhttprequest", "{first}");
    assert_eq!(first["method"], "GET");
    assert_eq!(first["frameId"], 0);
    assert_eq!(
        first["initiator"],
        site.as_str().trim_end_matches('/'),
        "{first}"
    );
    assert!(first["tabId"].as_i64().unwrap() > 0, "{first}");
    assert_eq!(first["requestId"], log[3]["requestId"]);
    assert_eq!(log[3]["statusCode"], 200);

    assert_eq!(get("cancel"), "blocked");
    let log = take();
    assert_eq!(names(&log), "onBeforeRequest onErrorOccurred");
    assert_eq!(log[1]["error"], "net::ERR_BLOCKED_BY_CLIENT");
    let own = get_for_browser(browser, site.join("watched/cancel").unwrap()).unwrap();
    assert!(own.starts_with("GET /watched/cancel"), "{own}");
    assert!(!own.to_ascii_lowercase().contains("x-added"), "{own}");
    assert_eq!(names(&take()), "");
    assert_eq!(get("slow-cancel"), "blocked");
    assert!(get("wrong").starts_with("GET /watched/wrong"));
    assert!(get("moved").starts_with("GET /watched/new"));
    take();
    for (path, to) in [("redirect", "after"), ("late", "new")] {
        assert!(get(path).starts_with(&format!("GET /watched/{to}")));
        let log = take();
        let steps = "onBeforeRequest onSendHeaders onBeforeRedirect onBeforeRequest onSendHeaders onResponseStarted onCompleted";
        assert_eq!(names(&log), steps, "{log:#?}");
        assert_eq!(
            log[2]["redirectUrl"],
            site.join(&format!("watched/{to}")).unwrap().as_str()
        );
        assert_eq!(log[0]["requestId"], log[6]["requestId"]);
    }
    let header = "return (await fetch('/watched/two')).headers.get('x-test')";
    assert_eq!(browser.text_soon(header), "seen");
    let own = browser.text_soon(
        "const script = document.createElement('script');
         script.src = '/watched/own.js';
         const loaded = new Promise((resolve) => script.onload = resolve);
         document.body.append(script);
         await loaded;
         return window.own",
    );
    assert_eq!(own, "http:");
    take();

    browser.text_soon(
        "const frame = document.createElement('iframe');
         frame.src = '/watched/frame';
         const loaded = new Promise((resolve) => frame.onload = resolve);
         document.body.append(frame);
         await loaded;
         return ''",
    );
    let log = take();
    assert_eq!(log[0]["type"], "sub_frame", "{log:#?}");
    assert!(log[0]["frameId"].as_i64().unwrap() > 0);

    // The page itself, by way of another address.
    browser.open(site.join("watched/redirect").unwrap());
    browser.open(page);
    let log = take();
    assert_eq!(log[0]["type"], "main_frame", "{log:#?}");
    assert_eq!(log[2]["event"], "onBeforeRedirect", "{log:#?}");
    assert!(
        log.iter()
            .filter(|event| event.get("requestId").is_some())
            .take(5)
            .all(|event| event["requestId"] == log[0]["requestId"]),
        "{log:#?}"
    );
}

fn check_side_panel(browser: &Browser, id: &str) {
    /// The number of the only window here.
    const WINDOW: u64 = 1;
    let extensions = &browser.page.extensions;
    let tab = browser.webview.id();
    let shown = |tab| {
        let panel = extensions.side_panel(WINDOW, tab)?;
        assert_eq!(panel.name, "Test of side panels");
        assert_eq!(panel.url.host_str(), Some(id));
        Some(panel.url[url::Position::BeforePath..].to_owned())
    };
    let panel = || shown(Some(tab));
    let is = |path: &str| Some(path.to_owned());
    let run = |script: &str| browser.text_soon(&format!("{script}; return 'done'"));
    let ask = |script: &str| browser.text_soon(&format!("return JSON.stringify({script})"));
    browser.open(Url::parse(&format!("chrome-extension://{id}/panel.html")).unwrap());
    browser.evaluate("chrome.tabs.getCurrent().then(({ id }) => (window.tabId = id))");
    browser.wait_until("the tab", || browser.text("typeof tabId") == "number");

    // Not without the user.
    extensions.note_input(Instant::now() - Duration::from_secs(10));
    let refused = browser.text_soon("await chrome.sidePanel.open({ windowId: 1 }); return ''");
    assert!(refused.contains("in response to a user gesture"), "{refused}");
    assert_eq!(panel(), None);
    extensions.note_input(Instant::now());
    let refused = browser.text_soon("await chrome.sidePanel.open({}); return ''");
    assert!(refused.contains("must be provided"), "{refused}");

    // The panel of the window, which is also there in an empty tab.
    let options = ask("await chrome.sidePanel.getOptions({})");
    assert_eq!(options, r#"{"enabled":true,"path":"panel.html"}"#);
    assert_eq!(run("await chrome.sidePanel.open({ windowId: chrome.windows.WINDOW_ID_CURRENT ?? -2 })"), "done");
    assert_eq!((panel(), shown(None)), (is("/panel.html"), is("/panel.html")));
    let contexts = "(await chrome.runtime.getContexts({ contextTypes: ['SIDE_PANEL'] }))\
                    .map((it) => [it.windowId, it.documentUrl === location.href])";
    assert_eq!(ask(contexts), "[[1,true]]");
    let no_contexts = "(await chrome.runtime.getContexts({ contextTypes: ['SIDE_PANEL'], windowIds: [7] })).length";
    assert_eq!(ask(no_contexts), "0");

    // A tab without it, and one with a page of its own.
    run("await chrome.sidePanel.setOptions({ tabId, enabled: false })");
    assert_eq!((panel(), shown(None)), (None, is("/panel.html")));
    run("await chrome.sidePanel.setOptions({ tabId, enabled: true })");
    assert_eq!(panel(), is("/panel.html"));
    let global = extensions.side_panel(WINDOW, Some(tab)).unwrap().id;
    run("await chrome.sidePanel.setOptions({ tabId, path: 'panel.html?own' })");
    assert_eq!((panel(), shown(None)), (is("/panel.html?own"), is("/panel.html")));
    let own = extensions.side_panel(WINDOW, Some(tab)).unwrap().id;
    assert_ne!(own, global);
    assert!(extensions.is_panel_open(WINDOW, &own) && extensions.is_panel_open(WINDOW, &global));

    // Switching it off closes it for good.
    run("await chrome.sidePanel.setOptions({ enabled: false }); await chrome.sidePanel.setOptions({ enabled: true })");
    assert_eq!((panel(), shown(None)), (None, None));
    assert!(!extensions.is_panel_open(WINDOW, &own));

    // Only for the tab.
    run("await chrome.sidePanel.open({ tabId })");
    assert_eq!((panel(), shown(None)), (is("/panel.html?own"), None));
    run("await chrome.sidePanel.close({ tabId }); await chrome.sidePanel.close({ tabId })");
    assert_eq!(panel(), None);
    let heard = [
        r#"["onOpened","panel.html",false]"#,
        r#"["onClosed","panel.html",false]"#,
        r#"["onOpened","panel.html?own",true]"#,
        r#"["onClosed","panel.html?own",true]"#,
    ];
    let heard = format!("[{}]", heard.join(","));
    browser.wait_until("the events", || browser.text("JSON.stringify(heard)") == heard);

    // The button opens and closes it if the extension wants that, and is a normal one otherwise.
    assert_eq!(extensions.click(id), None);
    browser.wait_until("the click", || browser.text("String(heard.at(-1))") == "clicked");
    assert_eq!(panel(), None);
    run("await chrome.sidePanel.setPanelBehavior({ openPanelOnActionClick: true })");
    let behavior = ask("await chrome.sidePanel.getPanelBehavior()");
    assert_eq!(behavior, r#"{"openPanelOnActionClick":true}"#);
    assert_eq!(extensions.click(id), None);
    assert_eq!(panel(), is("/panel.html?own"));
    assert_eq!(extensions.shows_side_panel(id), Some(true));
    assert_eq!(extensions.click(id), None);
    assert_eq!(panel(), None);
    extensions.toggle_side_panel(id);
    assert_eq!(panel(), is("/panel.html?own"));
    // By its cross.
    extensions.close_side_panel(WINDOW, Some(tab));
    assert_eq!((panel(), extensions.shows_side_panel(id)), (None, Some(false)));
    let refused = browser.text_soon("await chrome.sidePanel.setOptions({ path: 'https://a.example/' }); return ''");
    assert!(refused.contains("must be in the extension"), "{refused}");
}
