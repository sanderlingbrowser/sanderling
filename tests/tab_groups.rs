//! `chrome.tabGroups`, and the functions of `chrome.tabs` that group and move tabs.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use sanderling::extensions::{Extension, Extensions, Tabs};
use serde_json::json;
use servo::{
    JSValue, LoadStatus, Opts, Preferences, Servo, ServoBuilder, SoftwareRenderingContext,
    StringRequest, UserContentManager, WebView, WebViewBuilder, WebViewDelegate, WebViewId,
    WorldDocumentId, WorldMessage,
};
use url::Url;
use winit::dpi::PhysicalSize;

const TIMEOUT: Duration = Duration::from_secs(20);

const SCRIPT: &str = r#"
    const heard = [];
    const take = () => heard.splice(0).join(" ");
    chrome.tabs.onUpdated.addListener((id, change, tab) => {
        if ("groupId" in change) heard.push(`${id}:${change.groupId === tab.groupId && change.groupId !== -1 ? "in" : "out"}`);
    });
    chrome.tabs.onMoved.addListener((id, { fromIndex, toIndex }) => heard.push(`${id}:${fromIndex}>${toIndex}`));
    for (const name of ["onCreated", "onUpdated", "onRemoved", "onMoved"]) {
        chrome.tabGroups?.[name].addListener((group) => heard.push(`${name}:${group.title || "-"}:${group.color}:${group.collapsed}`));
    }
    const failure = (promise) => promise.then((it) => `worked: ${it}`, (error) => error.message);
    const order = async () => (await chrome.tabs.query({})).sort((a, b) => a.index - b.index).map(({ id }) => id).join("");
    const members = async (groupId) => (await chrome.tabs.query({ groupId })).map(({ id }) => id).join("");
    let first, second;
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
    shown: Cell<usize>,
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

    fn move_to(&self, tab: WebViewId, index: usize) -> Result<(), String> {
        let mut all = self.all.borrow_mut();
        let from = all.iter().position(|it| it.id() == tab).unwrap();
        let tab = all.remove(from);
        let index = index.min(all.len());
        all.insert(index, tab);
        Ok(())
    }

    fn groups_changed(&self) {
        self.shown.set(self.shown.get() + 1);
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
fn extensions_put_tabs_into_groups() {
    sanderling_crypto::provider().install_default().unwrap();
    let storage = std::env::temp_dir().join(format!("sanderling-groups-{}", std::process::id()));
    let extensions = Rc::new(Extensions::new(storage.join("data"), "en-US".into()));
    let mut ids = Vec::new();
    for (name, permissions) in [("one", json!(["tabGroups"])), ("other", json!(["tabs"]))] {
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
    let all: Vec<_> = (0..6)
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
        shown: Cell::new(0),
    });
    extensions.start(&servo, context, content, row.clone());
    let browser = Browser {
        servo,
        page: page.clone(),
    };
    browser.wait_until("first pages", || {
        let loaded = page.loaded.borrow();
        all.iter().all(|tab| loaded.get(&tab.id()) == Some(&true))
    });
    let (own, other) = (&all[0], &all[1]);
    browser.open(own, &format!("chrome-extension://{}/page.html", ids[0]));
    browser.open(other, &format!("chrome-extension://{}/page.html", ids[1]));
    let text = |promise: &str| browser.text(own, promise);
    // The tabs are 1 to 6, in the order of their places.
    assert_eq!(text("order()"), "123456");
    assert_eq!(
        text("chrome.tabs.get(3).then(({ groupId }) => groupId)"),
        "-1"
    );

    // A new one. Its tabs come next to each other, where the first of them is.
    assert_eq!(
        text("chrome.tabs.group({ tabIds: [3, 5] }).then((id) => typeof (first = id))"),
        "number"
    );
    assert_eq!(text("order()"), "123546");
    assert_eq!(text("take()"), "onCreated:-:grey:false 3:in 5:in 5:4>3");
    assert_eq!(text("members(first)"), "35");
    assert_eq!(text("members(-1)"), "1246");
    assert!(row.shown.get() > 0);
    let look = || extensions.group_look(Some(all[2].id()), 0);
    assert_eq!(look().unwrap().color, "grey");
    assert_eq!(extensions.group_look(Some(own.id()), 0), None);

    // What it looks like.
    let change =
        "chrome.tabGroups.update(first, { title: 'Claude', color: chrome.tabGroups.Color.ORANGE })";
    assert_eq!(
        text(&format!(
            "{change}.then(({{ title, color, windowId }}) => [title, color, windowId])"
        )),
        "Claude,orange,1"
    );
    assert_eq!(text("take()"), "onUpdated:Claude:orange:false");
    text(change);
    assert_eq!(text("take()"), "", "nothing has changed");
    let look = look().unwrap();
    assert_eq!((look.title.as_str(), look.color), ("Claude", "orange"));
    assert_eq!(
        text("chrome.tabGroups.query({ title: 'Cl*' }).then((all) => all.length)"),
        "1"
    );
    assert_eq!(
        text("chrome.tabGroups.query({ color: 'blue' }).then((all) => all.length)"),
        "0"
    );
    assert_eq!(
        text("chrome.tabGroups.query({ windowId: -2 }).then(([{ id }]) => id === first)"),
        "true"
    );

    // One more, from before it, and one that is there already.
    assert_eq!(
        text("chrome.tabs.group({ tabIds: 1, groupId: first }).then((id) => id === first)"),
        "true"
    );
    assert_eq!(
        text("chrome.tabs.group({ tabIds: [3], groupId: first }).then((id) => id === first)"),
        "true"
    );
    assert_eq!(text("order()"), "235146");
    assert_eq!(text("take()"), "1:in 1:0>3");

    // One in the middle leaves, and goes to the end.
    text("chrome.tabs.ungroup(5)");
    assert_eq!(text("order()"), "231546");
    assert_eq!(text("take()"), "5:out 5:2>3");

    // Moving tabs. Between two of a group they are part of it, and away from it they are not.
    assert_eq!(
        text(
            "chrome.tabs.move(6, { index: 2 }).then(({ index, groupId }) => [index, groupId === first])"
        ),
        "2,true"
    );
    assert_eq!(text("order()"), "236154");
    assert_eq!(
        text(
            "chrome.tabs.move([6], { index: -1 }).then(([{ index, groupId }]) => [index, groupId])"
        ),
        "5,-1"
    );
    assert_eq!(text("order()"), "231546");
    text("take()");
    // All of them.
    text("chrome.tabGroups.move(first, { index: -1 })");
    assert_eq!(text("order()"), "254631");
    assert_eq!(text("members(first)"), "31");
    assert_eq!(text("take()"), "1:2>5 3:1>4 onMoved:Claude:orange:false");
    text("chrome.tabGroups.move(first, { index: 1 })");
    assert_eq!(text("order()"), "231546");
    text("take()");

    // What the user does with the mouse: a tab into it, and one out.
    let drop = |tab: usize, from: usize, to: usize| {
        row.move_to(all[tab - 1].id(), to).unwrap();
        extensions.tab_dropped(all[tab - 1].id(), from);
    };
    drop(4, 4, 2);
    assert_eq!(text("members(first)"), "341");
    assert_eq!(text("take()"), "4:4>2 4:in");
    drop(4, 2, 5);
    assert_eq!(text("members(first)"), "31");
    assert_eq!(text("take()"), "4:2>5 4:out");
    // A link in one of its tabs opens another tab.
    extensions.tab_opened(all[2].id(), all[4].id());
    assert_eq!(text("members(first)"), "315");
    extensions.ungroup(all[4].id());
    assert_eq!(text("members(first)"), "31");
    text("take()");

    // What does not work.
    for (wrong, message) in [
        ("chrome.tabs.group({ tabIds: [] })", "No tabs given."),
        ("chrome.tabs.group({ tabIds: 99 })", "No tab with id: 99."),
        (
            "chrome.tabs.group({ tabIds: 2, groupId: 5 })",
            "No group with id: 5.",
        ),
        (
            "chrome.tabs.group({ tabIds: 2, groupId: first, createProperties: {} })",
            "Cannot specify 'createProperties' along with a 'groupId'.",
        ),
        ("chrome.tabs.ungroup([2, 99])", "No tab with id: 99."),
        ("chrome.tabGroups.get(5)", "No group with id: 5."),
        (
            "chrome.tabGroups.update(first, { color: 'black' })",
            "Invalid color for a tab group.",
        ),
    ] {
        assert_eq!(text(&format!("failure({wrong})")), message, "{wrong}");
    }
    assert_eq!(text("take()"), "");

    // Without the permission there are only the functions for tabs.
    assert_eq!(browser.text(other, "typeof chrome.tabGroups"), "undefined");
    assert_eq!(
        browser.text(
            other,
            "chrome.tabs.group({ tabIds: 2 }).then((id) => second = id) && 1"
        ),
        "1"
    );
    assert_eq!(browser.text(other, "members(second)"), "2");

    // It ends with its last tab.
    text("take()");
    row.close(all[2].id()).unwrap();
    assert_eq!(
        text("chrome.tabGroups.get(first).then(({ title }) => title)"),
        "Claude"
    );
    text("chrome.tabs.ungroup(1)");
    assert_eq!(
        text("failure(chrome.tabGroups.get(first))")
            .split(':')
            .next(),
        Some("No group with id")
    );
    assert_eq!(text("take()"), "1:out onRemoved:Claude:orange:false");
    let _ = fs::remove_dir_all(storage);
}
