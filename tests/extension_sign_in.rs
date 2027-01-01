//! `chrome.identity.launchWebAuthFlow`, and the other functions for tabs, windows and data that need
//! tabs which open and close.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

use sanderling::extensions::{Extension, Extensions, Past, PastQuery, Tabs, Visited};
use serde_json::json;
use servo::{
    JSValue, LoadStatus, Opts, Preferences, Servo, ServoBuilder, SoftwareRenderingContext,
    StringRequest, UserContentManager, WebView, WebViewBuilder, WebViewDelegate, WebViewId,
    WorldDocumentId, WorldMessage,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(90);

const SCRIPT: &str = r#"
    const flow = (path, options) => chrome.identity.launchWebAuthFlow({ url: SITE + path, ...options });
    const back = chrome.identity.getRedirectURL("done");
    const failure = (promise) => promise.then((it) => `worked: ${it}`, (error) => error.message);
"#;

/// Answers websites. It hears of what they send in no other way.
const BACKGROUND: &str = r#"
    chrome.runtime.onMessage.addListener((message, sender, answer) => answer("taken for its own"));
    chrome.runtime.onConnect.addListener((port) => port.disconnect());
    chrome.runtime.onMessageExternal.addListener((message, sender, answer) => {
        const path = new URL(sender.url).pathname;
        if (message) setTimeout(() => answer([message.name, path, sender.id, typeof sender.tab.id].join()), 10);
        return Boolean(message);
    });
    chrome.runtime.onConnectExternal.addListener((port) => {
        port.onMessage.addListener((message) => {
            port.postMessage(`${port.name}: ${message}`);
            if (message === "last") port.disconnect();
        });
    });
"#;

/// What a page finds that opens as small as the one of the extension's button.
const SMALL: &str = r#"
    const sizes = () => [innerWidth, innerHeight, document.documentElement.clientWidth].join();
    const first = sizes();
    const blob = (text) => URL.createObjectURL(new Blob([text], { type: "text/javascript" }));
    const work = (text) => new Promise((done) => {
        const worker = new Worker(blob(text));
        worker.onmessage = ({ data }) => done(data);
        worker.onerror = () => done("no worker");
    });
"#;

/// Gives the address of a site. It answers each request with its path, and `/go?ADDRESS` sends the
/// browser to that address.
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            thread::spawn(move || {
                let mut request = [0; 4096];
                let length = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..length]).into_owned();
                let path = request.split(' ').nth(1).unwrap_or("/");
                let first = match path.strip_prefix("/go?") {
                    Some(address) => format!("302 Found\r\nLocation: {address}"),
                    None => "200 OK".into(),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {first}\r\nContent-Type: text/html\r\nCache-Control: no-store\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{path}",
                    path.len()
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

struct OpenTabs {
    all: RefCell<Vec<WebView>>,
    open: Box<dyn Fn(Url) -> WebView>,
    extensions: Rc<Extensions>,
}

impl Tabs for OpenTabs {
    fn all(&self) -> Vec<WebView> {
        self.all.borrow().clone()
    }

    fn active(&self) -> Option<WebViewId> {
        Some(self.all.borrow().last()?.id())
    }

    fn open(&self, url: Url, _: bool) -> Result<WebView, String> {
        let tab = (self.open)(url);
        self.all.borrow_mut().push(tab.clone());
        Ok(tab)
    }

    fn activate(&self, tab: WebViewId) -> Result<(), String> {
        let mut all = self.all.borrow_mut();
        let index = all.iter().position(|it| it.id() == tab).unwrap();
        let tab = all.remove(index);
        all.push(tab);
        Ok(())
    }

    fn close(&self, tab: WebViewId) -> Result<(), String> {
        self.extensions.tab_closed(tab);
        self.all.borrow_mut().retain(|it| it.id() != tab);
        Ok(())
    }

    fn search(&self, words: &str) -> Option<Url> {
        let site = self.all.borrow()[0].url()?.join("/").ok()?;
        site.join(&format!("search/{words}")).ok()
    }

    fn open_popup(&self, _: &str) -> Result<(), String> {
        Err("not in this test".into())
    }
}

struct Favorite;

impl Past for Favorite {
    fn favorites(&self, count: usize) -> Vec<(String, String)> {
        vec![("https://example.com/".into(), format!("one of {count}"))]
    }

    fn clear(&self, _: Option<Duration>) {}

    fn find(&self, query: PastQuery, answer: Sender<Vec<Visited>>) {
        // What an extension does not name has the same values as in Chrome.
        assert_eq!((query.most, query.to), (100, i64::MAX));
        let page = Visited {
            url: "https://example.com/".into(),
            title: query.text,
            last: 1000,
            visits: 3,
            typed: 1,
        };
        let _ = answer.send(vec![page]);
    }

    fn visits(&self, _: &str, answer: Sender<Vec<i64>>) {
        let _ = answer.send(vec![500, 1000]);
    }

    fn add(&self, _: &Url) {}

    fn forget(&self, _: &str) {}

    fn forget_between(&self, _: i64, _: i64) {}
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
fn sites_send_the_browser_back_to_an_extension() {
    // As in the browser, pages are in another process.
    // SAFETY: no other thread is running yet that reads it.
    unsafe {
        std::env::set_var(
            "SANDERLING_CONTENT_PROGRAM",
            env!("CARGO_BIN_EXE_sanderling"),
        );
    }
    sanderling_crypto::provider().install_default().unwrap();
    let storage = std::env::temp_dir().join(format!("sanderling-sign-in-{}", std::process::id()));
    let site = serve();
    let folder = storage.join("extension");
    fs::create_dir_all(&folder).unwrap();
    let manifest = json!({
        "manifest_version": 3, "name": "Test", "version": "1.0", "action": {},
        "background": { "service_worker": "background.js" },
        "externally_connectable": { "matches": ["http://127.0.0.1/friend*"] },
        "permissions": ["browsingData", "history", "identity", "management", "search", "tabs", "topSites"],
    });
    let script = format!("const SITE = '{site}';{SCRIPT}");
    for (name, text) in [
        ("manifest.json", manifest.to_string().as_str()),
        ("page.html", "<!DOCTYPE html><script src=page.js></script>"),
        ("page.js", &script),
        (
            "small.html",
            "<!DOCTYPE html><style>body { margin: 0; min-width: 210px; height: 120px }</style>
             <body><script src=small.js></script>",
        ),
        ("small.js", SMALL),
        ("background.js", BACKGROUND),
    ] {
        fs::write(folder.join(name), text).unwrap();
    }
    let extension = Extension::load(&folder, "en-US").unwrap();
    assert_eq!(extension.missing_parts(), "");
    let id = extension.id.clone();
    let extensions = Rc::new(Extensions::new(storage.join("data"), "en-US".into()));
    extensions.add(extension).unwrap();
    extensions.set_history(Rc::new(Favorite));

    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 300)).unwrap());
    let servo = ServoBuilder::default()
        .opts(Opts {
            multiprocess: true,
            ..Opts::default()
        })
        .preferences(Preferences {
            dom_indexeddb_enabled: true,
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
    let open = {
        let (servo, context) = (servo.clone(), context.clone());
        let (content, page) = (content.clone(), page.clone());
        move |url| {
            let tab = WebViewBuilder::new(&servo, context.clone())
                .user_content_manager(content.clone())
                .delegate(page.clone())
                .url(url)
                .build();
            tab.show();
            tab
        }
    };
    let web = open(Url::parse(&site).unwrap());
    let own = open(Url::parse("about:blank").unwrap());
    let tabs = Rc::new(OpenTabs {
        all: RefCell::new(vec![web.clone(), own.clone()]),
        open: Box::new(open),
        extensions: extensions.clone(),
    });
    extensions.start(&servo, context, content, tabs.clone());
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
    let count = || tabs.all.borrow().len();

    // Its address comes back whole, and the tab closes.
    let ours = format!("https://{id}.chromiumapp.org/done");
    let go = "flow('go?' + back + '?code=1', { interactive: true })";
    assert_eq!(browser.text(&own, go), format!("{ours}?code=1"));
    assert_eq!(count(), 2);
    // Without the user too, in a page that is not a tab.
    let go = "flow('go?' + back + '#token=2')";
    assert_eq!(browser.text(&own, go), format!("{ours}#token=2"));

    // One where the user has to do something, which then does it with a script.
    browser.start(&own, "flow('form', { interactive: true })");
    browser.wait_until("a tab", || count() == 3);
    let tab = tabs.all.borrow()[2].clone();
    browser.wait_until("the form", || {
        page.loaded.borrow().get(&tab.id()) == Some(&true)
    });
    browser.evaluate(&tab, &format!("location.href = '{ours}?by=script'; 0"));
    assert_eq!(browser.answer(&own), format!("{ours}?by=script"));
    assert_eq!(count(), 2);

    // The user closes it, or would have to see it.
    browser.start(&own, "failure(flow('form', { interactive: true }))");
    browser.wait_until("a tab", || count() == 3);
    let tab = tabs.all.borrow()[2].id();
    tabs.close(tab).unwrap();
    assert_eq!(browser.answer(&own), "The user did not approve access.");
    let refused = "User interaction required.";
    assert_eq!(browser.text(&own, "failure(flow('form'))"), refused);
    let waiting = "failure(flow('form', { abortOnLoadForNonInteractive: false, \
                   timeoutMsForNonInteractive: 300 }))";
    assert_eq!(browser.text(&own, waiting), refused);
    // Files of the user's are not pages to sign in at.
    let elsewhere = "failure(chrome.identity.launchWebAuthFlow({ url: 'file:///etc/passwd' }))";
    let failed = "Authorization page could not be loaded.";
    assert_eq!(browser.text(&own, elsewhere), failed);

    // Windows, tabs and searches.
    let window = "chrome.windows.create({ url: SITE + 'window' }).then(({ id }) => id)";
    assert_eq!(browser.text(&own, window), "1");
    assert_eq!(count(), 3);
    assert_eq!(browser.text(&own, "chrome.windows.remove(1)"), "undefined");
    assert_eq!(count(), 2);
    let again = browser.text(&own, "failure(chrome.windows.remove(1))");
    assert!(again.contains("only close windows"), "{again}");
    // A small window is a tab here, but the tab below it is still the active one of its window.
    let popup = "(async () => {
        // Another window, which has to stay when the small one is closed.
        await chrome.windows.create({ url: SITE + 'window' });
        const { id, tabs } = await chrome.windows.create({ url: SITE + 'window', type: 'popup' });
        const removed = new Promise((done) => chrome.windows.onRemoved.addListener(done));
        const same = [(await chrome.windows.get(id)).type === 'popup', tabs[0].windowId === id,
            (await chrome.tabs.get(tabs[0].id)).windowId === id,
            (await chrome.tabs.query({ windowId: id })).map((tab) => tab.id).join() === `${tabs[0].id}`];
        const many = async (query) => (await chrome.tabs.query({ active: true, ...query })).length;
        const found = [await many({}), await many({ windowType: 'normal' }),
            await many({ windowType: 'popup' }), await many({ currentWindow: true })];
        await chrome.windows.remove(id);
        const rest = [await many({}), await removed === id, ...same];
        await chrome.windows.remove(1);
        return [...found, ...rest];
    })()";
    assert_eq!(browser.text(&own, popup), "2,1,1,1,1,true,true,true,true,true");
    let highlight = "chrome.tabs.highlight({ tabs: [0] })";
    assert_eq!(browser.text(&own, highlight), "undefined");
    assert_eq!(tabs.active(), Some(web.id()));
    tabs.activate(own.id()).unwrap();
    let search = "chrome.search.query({ text: 'birds', disposition: 'NEW_TAB' })";
    assert_eq!(browser.text(&own, search), "undefined");
    assert_eq!(count(), 3);
    let searched = || tabs.all.borrow()[2].url();
    let results = format!("{site}search/birds");
    browser.wait_until("the search", || {
        searched().is_some_and(|url| url.as_str() == results)
    });

    // Messages from websites, only from those that the extension names.
    assert_eq!(browser.text(&web, "typeof window.chrome"), "undefined");
    browser.open(&web, &format!("{site}friend"));
    let names = "Object.keys(window).filter((name) => /sanderling|chrome/i.test(name))";
    assert_eq!(browser.text(&web, names), "chrome");
    let send = format!("chrome.runtime.sendMessage('{id}', {{ name: 'site' }})");
    assert_eq!(browser.text(&web, &send), "site,/friend,,number");
    let stranger = "a".repeat(32);
    let send = format!("chrome.runtime.sendMessage('{stranger}', 1)");
    let nobody = "failed: Could not establish connection. Receiving end does not exist.";
    assert_eq!(browser.text(&web, &send), nobody);
    let call = format!(
        "new Promise((done) => chrome.runtime.sendMessage('{stranger}', 1, () =>
            done(`failed: ${{chrome.runtime.lastError.message}}`)))"
    );
    assert_eq!(browser.text(&web, &call), nobody);
    let talk = format!(
        "new Promise((done) => {{
            const heard = [];
            const port = chrome.runtime.connect('{id}', {{ name: 'talk' }});
            port.onMessage.addListener((message) => heard.push(message));
            port.onDisconnect.addListener(() => done(heard));
            port.postMessage('first');
            port.postMessage('last');
        }})"
    );
    assert_eq!(browser.text(&web, &talk), "talk: first,talk: last");

    // Data.
    let all = "chrome.management.getAll().then((all) => all.map(({ id }) => id))";
    assert_eq!(browser.text(&own, all), id);
    let top = "chrome.topSites.get().then(([{ url, title }]) => url + ' ' + title)";
    assert_eq!(browser.text(&own, top), "https://example.com/ one of 10");
    let found = "chrome.history.search({ text: 'some' }).then(([page]) =>
        [page.title, page.lastVisitTime, page.visitCount].join())";
    assert_eq!(browser.text(&own, found), "some,1000,3");
    let visits = "chrome.history.getVisits({ url: 'https://example.com/' }).then((all) =>
        all.map((visit) => visit.visitTime))";
    assert_eq!(browser.text(&own, visits), "500,1000");
    browser.evaluate(&web, "document.cookie = 'a=1; max-age=1000'; 0");
    let late = "failure(chrome.browsingData.removeCookies({ since: Date.now() - 1000 }))";
    assert!(browser.text(&own, late).contains("how old cookies"));
    assert_eq!(
        browser.evaluate(&web, "document.cookie"),
        JSValue::String("a=1".into())
    );
    let remove = "chrome.browsingData.remove({ since: 0 }, { cookies: true, cache: true })";
    assert_eq!(browser.text(&own, remove), "undefined");
    let is_empty = JSValue::String(String::new());
    browser.wait_until("no cookie", || {
        browser.evaluate(&web, "document.cookie") == is_empty
    });
    let make = "new Promise((done) => {
        const open = indexedDB.open('kept', 1);
        open.onsuccess = () => { open.result.close(); done('made'); };
        open.onerror = () => done(String(open.error));
    })";
    assert_eq!(browser.text(&web, make), "made");
    let names = "indexedDB.databases().then((all) => all.map((one) => one.name).join())";
    assert_eq!(browser.text(&web, names), "kept");
    let other = "chrome.browsingData.removeIndexedDB({ origins: ['https://other.example'] })";
    assert_eq!(browser.text(&own, other), "undefined");
    assert_eq!(browser.text(&web, names), "kept");
    let remove = "chrome.browsingData.removeIndexedDB({ since: 0 })";
    assert_eq!(browser.text(&own, remove), "undefined");
    assert_eq!(browser.text(&web, names), "");
    let names = "caches.keys().then((all) => all.join())";
    assert_eq!(
        browser.text(&web, "caches.open('kept').then(() => 'made')"),
        "made"
    );
    let other = "chrome.browsingData.removeCacheStorage({ origins: ['https://other.example'] })";
    assert_eq!(browser.text(&own, other), "undefined");
    assert_eq!(browser.text(&web, names), "kept");
    let remove = "chrome.browsingData.remove({}, { cacheStorage: true, serviceWorkers: true })";
    assert_eq!(browser.text(&own, remove), "undefined");
    assert_eq!(browser.text(&web, names), "");

    // The page of a button has the size of its content as soon as it asks. After it has grown it
    // sees the real one.
    own.resize(PhysicalSize::new(25, 25));
    browser.open(&own, &format!("chrome-extension://{id}/small.html"));
    assert_eq!(browser.text(&own, "first"), "210,120,210");
    own.resize(PhysicalSize::new(260, 250));
    browser.wait_until("the real size", || {
        browser.text(&own, "sizes()") == "260,250,260"
    });
    // Workers can come from blobs, but no other scripts, as in Chrome.
    assert_eq!(browser.text(&own, "work('postMessage(7)')"), "7");
    let other = "work(`try { importScripts('${blob('1')}'); postMessage('ran') }
        catch { postMessage('refused') }`)";
    assert_eq!(browser.text(&own, other), "refused");
    let code = "work(`try { eval('1'); postMessage('ran') } catch { postMessage('refused') }`)";
    assert_eq!(browser.text(&own, code), "refused");

    extensions.stop();
    drop(browser);
    fs::remove_dir_all(storage).unwrap();
}
