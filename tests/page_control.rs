//! Which pages `chrome.debugger` lets an extension control, and what it hears. What answers the
//! protocol is a part of the program, which this takes the place of.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use sanderling::extensions::{
    Allows, ControlAnswer, ControlEvent, Extension, Extensions, PageControl, Tabs,
};
use serde_json::{Value, json};
use servo::{
    InputEventId, JSValue, LoadStatus, Opts, Preferences, Servo, ServoBuilder,
    SoftwareRenderingContext, StringRequest, UserContentManager, WebView, WebViewBuilder,
    WebViewDelegate, WebViewId, WorldDocumentId, WorldMessage,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

const SCRIPT: &str = r#"
    const heard = [];
    const take = () => heard.splice(0).join(" ");
    chrome.debugger.onEvent.addListener((target, method, params) => heard.push(`${target.tabId}:${method}:${params.a}`));
    chrome.debugger.onDetach.addListener((target, reason) => heard.push(`${target.tabId}:${reason}`));
    const failure = (promise) => promise.then(() => "worked", (error) => error.message);
    const attach = (tabId, version = "1.3") => failure(chrome.debugger.attach({ tabId }, version));
    const send = (tabId, method, params) => chrome.debugger.sendCommand({ tabId }, method, params);
"#;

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

struct Row {
    all: RefCell<Vec<WebView>>,
    extensions: Rc<Extensions>,
}

impl Tabs for Row {
    fn all(&self) -> Vec<WebView> {
        self.all.borrow().clone()
    }

    fn active(&self) -> Option<WebViewId> {
        Some(self.all.borrow().first()?.id())
    }

    fn open(&self, _: Url, _: bool) -> Result<WebView, String> {
        Err("not in this test".into())
    }

    fn activate(&self, _: WebViewId) -> Result<(), String> {
        Ok(())
    }

    fn close(&self, tab: WebViewId) -> Result<(), String> {
        self.all.borrow_mut().retain(|it| it.id() != tab);
        self.extensions.tab_closed(tab);
        Ok(())
    }

    fn open_popup(&self, _: &str) -> Result<(), String> {
        Err("not in this test".into())
    }
}

/// Says what it is asked.
#[derive(Default)]
struct Echo {
    /// By their numbers, which are from 1 on.
    sessions: RefCell<Vec<Option<(WebViewId, Allows)>>>,
    events: RefCell<Vec<ControlEvent>>,
    lost: RefCell<Vec<u64>>,
}

impl PageControl for Echo {
    fn start(&self, tab: WebViewId, allows: Allows) -> Result<u64, String> {
        let mut sessions = self.sessions.borrow_mut();
        sessions.push(Some((tab, allows)));
        Ok(sessions.len() as u64)
    }

    fn end(&self, session: u64) {
        let ended = self.sessions.borrow_mut()[session as usize - 1].take();
        assert!(ended.is_some(), "a session ends once");
    }

    fn call(
        &self,
        session: u64,
        method: &str,
        params: Value,
        done: Box<dyn FnOnce(ControlAnswer)>,
    ) {
        done(match method {
            "No.such" => Err(json!({ "code": -32601, "message": "not found" })),
            _ => Ok(json!({ "session": session, "method": method, "params": params })),
        });
    }

    fn target(&self, tab: WebViewId) -> String {
        format!("target {tab:?}")
    }

    fn input_handled(&self, _: InputEventId) {}

    fn turn(&self) -> (Vec<ControlEvent>, Vec<u64>, Option<Instant>) {
        (self.events.take(), self.lost.take(), None)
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
            self.servo.spin_event_loop();
            self.page.extensions.tick();
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[track_caller]
    fn open(&self, tab: &WebView, url: &str) {
        self.page.loaded.borrow_mut().insert(tab.id(), false);
        tab.load(Url::parse(url).unwrap());
        self.wait_until(url, || self.page.loaded.borrow()[&tab.id()]);
    }

    #[track_caller]
    fn evaluate(&self, tab: &WebView, script: &str) -> JSValue {
        let result = Rc::new(RefCell::new(None));
        let result_in_callback = result.clone();
        tab.evaluate_javascript(script, move |value| {
            *result_in_callback.borrow_mut() = Some(value);
        });
        self.wait_until(script, || result.borrow().is_some());
        let value = result.take().unwrap();
        value.unwrap_or_else(|error| panic!("{script}: {error:?}"))
    }

    /// What becomes of a promise in the page.
    #[track_caller]
    fn text(&self, tab: &WebView, promise: &str) -> String {
        self.evaluate(
            tab,
            &format!(
                "window.answer = undefined;
                 (async () => String(await ({promise})))()
                     .catch((error) => `failed: ${{error?.message}}`)
                     .then((text) => window.answer = text); 0"
            ),
        );
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match self.evaluate(tab, "window.answer") {
                JSValue::String(text) => return text,
                _ => assert!(Instant::now() < deadline, "no answer: {promise}"),
            }
        }
    }
}

#[test]
fn extensions_control_pages_of_websites() {
    sanderling_crypto::provider().install_default().unwrap();
    let storage = std::env::temp_dir().join(format!("sanderling-debugger-{}", std::process::id()));
    let extensions = Rc::new(Extensions::new(storage.join("data"), "en-US".into()));
    let mut ids = Vec::new();
    for (name, permissions) in [("one", json!(["debugger"])), ("other", json!(["tabs"]))] {
        let folder = storage.join(name);
        fs::create_dir_all(&folder).unwrap();
        let manifest = json!({
            "manifest_version": 3, "name": name, "version": "1.0", "permissions": permissions,
        });
        fs::write(folder.join("manifest.json"), manifest.to_string()).unwrap();
        fs::write(folder.join("page.js"), SCRIPT).unwrap();
        let page = "<!DOCTYPE html><script src=page.js></script>";
        fs::write(folder.join("page.html"), page).unwrap();
        let extension = Extension::load(&folder, "en-US").unwrap();
        assert_eq!(extension.missing_parts(), "");
        ids.push(extension.id.clone());
        extensions.add(extension).unwrap();
    }

    let context = Rc::new(SoftwareRenderingContext::new(PhysicalSize::new(300, 300)).unwrap());
    let servo = ServoBuilder::default()
        .opts(Opts::default())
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
    let all: Vec<_> = (0..4)
        .map(|_| {
            WebViewBuilder::new(&servo, context.clone())
                .user_content_manager(content.clone())
                .delegate(page.clone())
                .url(Url::parse("about:blank").unwrap())
                .build()
        })
        .collect();
    let row = Rc::new(Row {
        all: RefCell::new(all.clone()),
        extensions: extensions.clone(),
    });
    extensions.start(&servo, context, content, row.clone());
    let echo = Rc::new(Echo::default());
    extensions.set_page_control(echo.clone());
    let browser = Browser {
        servo,
        page: page.clone(),
    };
    browser.wait_until("first pages", || {
        let loaded = page.loaded.borrow();
        all.iter().all(|tab| loaded.get(&tab.id()) == Some(&true))
    });
    let own = &all[0];
    browser.open(own, &format!("chrome-extension://{}/page.html", ids[0]));
    browser.open(&all[1], &format!("chrome-extension://{}/page.html", ids[1]));
    browser.open(&all[2], "data:text/html,a page");
    let text = |promise: &str| browser.text(own, promise);
    let is_controlled = |tab: usize| extensions.is_controlled(all[tab - 1].id());

    // Not the pages of another extension, and nothing without attaching first.
    let refused = text("attach(2)");
    assert!(refused.contains("different extension"), "{refused}");
    assert_eq!(text("attach(99)"), "No tab with given id 99.");
    assert_eq!(
        text("attach(3, '9')"),
        "Requested protocol version is not supported: 9."
    );
    assert_eq!(
        text("failure(chrome.debugger.attach({}, '1.3'))"),
        "Either tab id or target id must be specified."
    );
    assert_eq!(
        text("failure(send(3, 'Page.enable'))"),
        "Debugger is not attached to the tab with id: 3."
    );
    assert!(!is_controlled(3));

    assert_eq!(text("attach(3)"), "worked");
    assert!(is_controlled(3));
    assert_eq!(
        text("attach(3)"),
        "Another debugger is already attached to the tab with id: 3."
    );
    assert_eq!(extensions.controllers(|tab| tab == all[2].id()), ["one"]);
    assert_eq!(extensions.controllers(|tab| tab == all[3].id()), [""; 0]);
    assert_eq!(
        text("send(3, 'A.b', { c: 4 }).then(JSON.stringify)"),
        r#"{"session":1,"method":"A.b","params":{"c":4}}"#
    );
    assert_eq!(
        text("send(3, 'A.b').then(({ params }) => JSON.stringify(params))"),
        "{}"
    );
    let error = "failure(send(3, 'No.such')).then((text) => JSON.parse(text).code)";
    assert_eq!(text(error), "-32601");
    let attached = "chrome.debugger.getTargets().then((all) => all.filter((it) => it.attached).map((it) => it.tabId))";
    assert_eq!(text(attached), "3");

    // Where the page may go while it is controlled.
    {
        let sessions = echo.sessions.borrow();
        let (_, allows) = sessions[0].as_ref().unwrap();
        for (address, is_allowed) in [
            ("https://example.com/", true),
            ("about:blank", true),
            ("file:///etc/passwd", false),
            ("sanderling://settings/", false),
            ("https://chromewebstore.google.com/detail/x", false),
            (&format!("chrome-extension://{}/page.html", ids[0]), true),
            (&format!("chrome-extension://{}/page.html", ids[1]), false),
        ] {
            assert_eq!(
                allows(&Url::parse(address).unwrap()),
                is_allowed,
                "{address}"
            );
        }
    }

    // What happens there.
    echo.events.borrow_mut().push(ControlEvent {
        session: 1,
        method: "Page.b".into(),
        params: json!({ "a": 5 }),
    });
    browser.wait_until("an event", || echo.events.borrow().is_empty());
    assert_eq!(text("take()"), "3:Page.b:5");

    // It ends: by the extension, which hears nothing of it, by the user, and with the page.
    assert_eq!(
        text("failure(chrome.debugger.detach({ tabId: 3 }))"),
        "worked"
    );
    assert!(!is_controlled(3));
    assert!(text("failure(chrome.debugger.detach({ tabId: 3 }))").contains("not attached"));
    assert_eq!(text("take()"), "");
    text("attach(3)");
    extensions.stop_control(|tab| tab == all[3].id());
    assert!(is_controlled(3));
    extensions.stop_control(|tab| tab == all[2].id());
    assert!(!is_controlled(3));
    assert_eq!(text("take()"), "3:canceled_by_user");
    text("attach(3)");
    echo.lost.borrow_mut().push(3);
    browser.wait_until("the end", || !is_controlled(3));
    assert_eq!(text("take()"), "3:target_closed");
    text("attach(3)");
    row.close(all[2].id()).unwrap();
    assert_eq!(text("take()"), "3:target_closed");
    assert!(echo.sessions.borrow().iter().all(Option::is_none));

    // Without the permission there is nothing of it, and it ends with the browser.
    assert_eq!(browser.text(&all[1], "typeof chrome.debugger"), "undefined");
    assert_eq!(text("attach(4)"), "worked");
    extensions.stop();
    assert!(!is_controlled(4));
    assert!(echo.sessions.borrow().iter().all(Option::is_none));
    let _ = fs::remove_dir_all(storage);
}
