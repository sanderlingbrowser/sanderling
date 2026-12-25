//! Chromium extensions: content scripts and stylesheets, background pages, the extensions' own
//! pages, and the part of the `chrome` API that `api.js` and `calls.rs` have.
//!
//! Content scripts run in an isolated world, a JavaScript global of their own that shares the
//! page's DOM. The worlds are in our changed copy of Servo, under `engine/`. The API is built by
//! `api.js`, which talks to [`Extensions`] in JSON over one function.
//!
//! A service worker runs as a script in a hidden page, which is closed when it has nothing to do.

mod bookmarks;
mod calls;
mod cookies;
mod downloads;
mod idle;
mod locks;
mod manifest;
mod menus;
mod notifications;
mod offscreen;
mod permissions;
mod protocol;
mod requests;
pub(crate) mod rules;
mod rulesets;
mod scripting;
mod session;
mod storage;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, Instant};

use net::request_filter::set_request_filter;
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use servo::protocol_handler::ProtocolRegistry;
use servo::user_contents::{
    UserScriptFallback, UserScriptFilter, UserScriptRunAt, UserScriptWorld, UserStyleSheet,
};
use servo::{
    ConsoleLogLevel, ContextMenuElementInformation, EventLoopWaker, LoadStatus, RenderingContext,
    Servo, StringRequest, UserContentManager, UserScript, WebView, WebViewDelegate, WebViewId,
    WorldDocumentId, WorldMessage,
};
use url::Url;

use crate::ad_block::AdBlocker;
use crate::downloads::Downloads;

use self::bookmarks::Bookmarks;
pub use self::bookmarks::{BookmarkChange, BookmarkItem};
use self::cookies::CookieChanges;
pub use self::manifest::Extension;
use self::manifest::{Access, ContentScript, ScriptPlace, SourceFile};
use self::menus::Menus;
pub use self::menus::{MenuEntry, MenuKind};
use self::notifications::Notifications;
pub use self::notifications::{Icon, Notification};
use self::offscreen::Offscreen;
use self::permissions::Question;
pub use self::protocol::SCHEME;
use self::protocol::Served;
use self::rules::Rules;
use self::rulesets::RuleSets;
use self::scripting::{Content, Origin, Registered};
use self::session::{Audience, CONNECT, Place, ScriptId, Session, USER_CONNECT};
use self::storage::{Changes, Items, Limits, StorageArea};

/// How long the first page has to load before extensions that want to run at startup do.
const STARTUP_DELAY: Duration = Duration::from_secs(3);

/// How long a background page stays open with nothing to do. The same as in Chrome.
const IDLE_LIMIT: Duration = Duration::from_secs(30);
/// How long the engine may take to close a background page.
const RELEASE_DELAY: Duration = Duration::from_secs(2);

/// What extensions can do with the browser's tabs. There is one window.
pub trait Tabs {
    /// The ids of the windows, and that of the one that was used last.
    fn windows(&self) -> (Vec<u64>, u64) {
        (vec![1], 1)
    }
    /// None if there is only one window, for which `all` and `active` say it.
    fn place(&self, _tab: WebViewId) -> Option<TabPlace> {
        None
    }
    /// From left to right, those of one window after those of the other.
    fn all(&self) -> Vec<WebView>;
    /// That of the window that was used last.
    fn active(&self) -> Option<WebViewId>;
    /// The address and the title of a tab whose page has been let go to save memory. It comes back
    /// when the tab is chosen.
    fn asleep(&self, _tab: WebViewId) -> Option<(Url, String)> {
        None
    }
    fn open(&self, url: Url, active: bool) -> Result<WebView, String>;
    fn activate(&self, tab: WebViewId) -> Result<(), String>;
    fn close(&self, tab: WebViewId) -> Result<(), String>;
    /// Opens the page of an extension's button.
    fn open_popup(&self, extension_id: &str) -> Result<(), String>;
}

/// Where a tab is.
pub struct TabPlace {
    pub window: u64,
    /// Among the tabs of the window.
    pub index: usize,
    /// Whether it shows in its window.
    pub is_active: bool,
}

/// The extensions that are switched on.
pub struct Extensions {
    language: String,
    storage_folder: PathBuf,
    by_id: HashMap<String, Installed>,
    /// The ids, in the order they were added.
    ids: Vec<String>,
    served: Served,
    environment: RefCell<Option<Environment>>,
    /// Numbers for tabs, which scripts use.
    tab_ids: RefCell<HashMap<WebViewId, u64>>,
    last_tab_id: Cell<u64>,
    /// When to tell extensions that the browser has started. None once they know.
    startup_at: Cell<Option<Instant>>,
    idle_limit: Cell<Duration>,
    /// When to give the memory of a closed background page back to the system.
    release_at: Cell<Option<Instant>>,
    /// For blocking requests. Shared with the network's threads.
    rules: Arc<Rules>,
    buttons_changed: Cell<bool>,
    notifications_changed: Cell<bool>,
    /// None if no extension may use them.
    bookmarks: RefCell<Option<Bookmarks>>,
    /// Filled by the network's threads if an extension may use cookies.
    cookie_changes: Arc<CookieChanges>,
    /// What extensions have heard about.
    known_downloads: RefCell<downloads::Known>,
    /// When the user has last done something in the window.
    last_input: Cell<Instant>,
    /// The oldest first.
    questions: RefCell<Vec<Question>>,
    last_question: Cell<u64>,
}

/// What it takes to open background pages.
#[derive(Clone)]
struct Environment {
    servo: Servo,
    rendering_context: Rc<dyn RenderingContext>,
    content: Rc<UserContentManager>,
    delegate: Rc<BackgroundPages>,
    tabs: Rc<dyn Tabs>,
}

struct Installed {
    extension: Arc<Extension>,
    session: RefCell<Session>,
    offscreen: RefCell<Option<Offscreen>>,
    /// Opened on first use.
    areas: RefCell<HashMap<Area, StorageArea>>,
    /// The areas that content scripts may use.
    open_areas: RefCell<HashSet<Area>>,
    /// None without the permission.
    rule_sets: RefCell<Option<RuleSets>>,
    /// None without the permission.
    registered: RefCell<Option<Registered>>,
    /// The scripts of `chrome.userScripts`. None without the permission.
    user_scripts: RefCell<Option<Registered>>,
    /// What runs first in the worlds of those: the second one for worlds that can send messages.
    user_preludes: [OnceCell<Arc<String>>; 2],
    notifications: RefCell<Notifications>,
    idle: RefCell<idle::Watch>,
    /// None without the permission.
    menus: RefCell<Option<Menus>>,
    /// Where its content scripts run.
    world: UserScriptWorld,
    /// For the scripts that `api.js` adds to the background page.
    nonce: String,
    /// The scripts of [`Installed::install_worlds`].
    worlds: RefCell<Vec<Rc<UserScript>>>,
}

/// What to draw for an extension's button.
pub struct Button {
    pub title: String,
    pub icon: Option<Icon>,
    /// A few letters or digits to draw over the icon. Empty for none.
    pub badge: String,
    /// A CSS color, or an array with red, green, blue and alpha up to 255. Null for the usual one.
    pub badge_background: Value,
    pub enabled: bool,
}

/// A keyboard shortcut that an extension asks for.
pub struct Shortcut {
    pub extension_id: String,
    pub command: String,
    /// Such as `Alt+Shift+D`.
    pub keys: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Area {
    Local,
    Sync,
    /// For the extension's own pages, until the browser closes.
    Session,
}

/// What `api.js` asks for: `{"name": {fields}}`. Another form would keep `RawValue` from working.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Request {
    Listen {},
    Leave {},
    Ready {},
    Subscribe {
        event: String,
    },
    Unsubscribe {
        event: String,
    },
    Message {
        message: Box<RawValue>,
    },
    TabMessage {
        target: TabTarget,
        message: Box<RawValue>,
    },
    Reply {
        id: u64,
        response: Box<RawValue>,
    },
    NoReply {
        id: u64,
    },
    Connect {
        port: String,
        name: String,
        /// None for the extension's own pages.
        target: Option<TabTarget>,
    },
    PortMessage {
        port: String,
        message: Box<RawValue>,
    },
    PortDisconnect {
        port: String,
    },
    /// A script from `chrome.scripting.executeScript` has run.
    Executed {
        id: u64,
        result: Option<Value>,
    },
    Call {
        api: String,
        args: Vec<Value>,
    },
    /// For `navigator.locks`.
    Lock(locks::Wish),
    Unlock {
        id: u64,
    },
    Locks {},
    /// The extension's pages, for its service worker.
    Clients {},
    /// Has the service worker fetch the messages of this page.
    WakeWorker {
        client: String,
    },
    StorageGet {
        area: Area,
        keys: Option<Vec<String>>,
    },
    StorageGetKeys {
        area: Area,
    },
    StorageBytesInUse {
        area: Area,
        keys: Option<Vec<String>>,
    },
    StorageSet {
        area: Area,
        items: Items,
    },
    StorageRemove {
        area: Area,
        keys: Vec<String>,
    },
    StorageClear {
        area: Area,
    },
    StorageAccessLevel {
        area: Area,
        level: AccessLevel,
    },
}

const MESSAGE: &str = "runtime.onMessage";
const USER_MESSAGE: &str = "runtime.onUserScriptMessage";

/// Between the id of an extension and the name of one of its worlds for `chrome.userScripts`.
const USER_WORLD: char = '/';

const STORAGE_CHANGED: &str = "storage.onChanged";

/// Who may use an area of the storage.
impl Request {
    /// Scripts for `chrome.userScripts` have hardly any of the extension's powers.
    fn is_for_user_scripts(&self) -> bool {
        match self {
            Self::Subscribe { event } | Self::Unsubscribe { event } => {
                [MESSAGE, CONNECT].contains(&event.as_str())
            }
            Self::Connect { target, .. } => target.is_none(),
            Self::Listen {}
            | Self::Leave {}
            | Self::Message { .. }
            | Self::Reply { .. }
            | Self::NoReply { .. }
            | Self::PortMessage { .. }
            | Self::PortDisconnect { .. }
            | Self::Executed { .. } => true,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum AccessLevel {
    TrustedContexts,
    TrustedAndUntrustedContexts,
}

#[derive(Deserialize)]
struct TabTarget {
    tab: u64,
    frame: Option<u64>,
    document: Option<String>,
}

impl Extensions {
    /// `language` is the user's, such as `en-US`. The extensions' own data is kept in
    /// `storage_folder`.
    pub fn new(storage_folder: PathBuf, language: String) -> Self {
        let rules = Arc::<Rules>::default();
        Self {
            language,
            storage_folder,
            by_id: HashMap::new(),
            ids: Vec::new(),
            served: Served::new(rules.clone()),
            environment: RefCell::default(),
            tab_ids: RefCell::default(),
            last_tab_id: Cell::default(),
            startup_at: Cell::default(),
            idle_limit: Cell::new(IDLE_LIMIT),
            release_at: Cell::new(None),
            rules,
            buttons_changed: Cell::new(true),
            notifications_changed: Cell::default(),
            bookmarks: RefCell::default(),
            cookie_changes: Arc::default(),
            known_downloads: RefCell::default(),
            last_input: Cell::new(Instant::now()),
            questions: RefCell::default(),
            last_question: Cell::default(),
        }
    }

    pub fn add(&mut self, extension: Extension) -> Result<(), Box<dyn Error>> {
        if self.by_id.contains_key(&extension.id) {
            return Err(format!("{} is already loaded", extension.name).into());
        }
        let extension = Arc::new(extension);
        let folder = self.storage_folder.join(&extension.id);
        let installed = Installed::new(extension.clone(), &folder, &self.rules, &self.language);
        let installed = installed.map_err(|error| format!("{}: {error}", extension.name))?;
        if installed.rule_sets.borrow().is_some() {
            set_request_filter(Some(self.rules.clone()));
        }
        self.served.add(extension.clone(), installed.nonce.clone());
        self.ids.push(extension.id.clone());
        self.use_permissions(&extension);
        installed.update_request_events(&self.rules);
        self.by_id.insert(extension.id.clone(), installed);
        Ok(())
    }

    /// Blocks ads on all pages. Extensions see the requests first.
    pub fn set_ad_blocker(&self, blocker: Arc<AdBlocker>) {
        // This can only fail the second time, and there is one blocker.
        let _ = self.rules.ad_blocker.set(blocker);
        set_request_filter(Some(self.rules.clone()));
    }

    /// Starts what the extension's permissions need, if it does not run yet.
    fn use_permissions(&self, extension: &Extension) {
        if extension.has_permission("webRequest") {
            set_request_filter(Some(self.rules.clone()));
        }
        if extension.has_permission("bookmarks") && self.bookmarks.borrow().is_none() {
            let ids = self.storage_folder.join("bookmark-ids.json");
            *self.bookmarks.borrow_mut() = Some(Bookmarks::open(&ids));
        }
        if extension.has_permission("cookies") {
            self.cookie_changes.watch();
        }
    }

    /// Sites on the internet cannot reach the local network, except for `sites`.
    pub fn set_local_network(&self, sites: &[String], proxies: &[&str]) {
        self.rules.local_network.set_up(sites, proxies);
        set_request_filter(Some(self.rules.clone()));
    }

    /// Their ids, in the order they were added.
    pub fn ids(&self) -> &[String] {
        &self.ids
    }

    /// Serves the extensions' files. For [`servo::ServoBuilder::protocol_registry`].
    pub fn protocols(&self) -> ProtocolRegistry {
        let mut protocols = ProtocolRegistry::default();
        if protocols.register(SCHEME, self.served.clone()).is_err() {
            unreachable!("the scheme is allowed and there is no other handler");
        }
        protocols
    }

    /// Gives the content scripts and stylesheets to every page that uses this content manager,
    /// and the API to the extensions' own pages.
    pub fn install(&self, content: &UserContentManager) -> Result<(), Box<dyn Error>> {
        for installed in self.by_id.values() {
            installed.install(content, &self.language)?;
        }
        Ok(())
    }

    /// Lets extensions save files, and know about others that are saved.
    pub fn set_downloads(&self, downloads: Downloads) {
        self.served.set_downloads(downloads);
    }

    /// How to have [`Extensions::tick`] called soon, for requests that wait for an extension.
    pub fn set_waker(&self, waker: Arc<dyn EventLoopWaker>) {
        self.cookie_changes.set_waker(waker.clone());
        self.rules.web_requests.set_waker(waker);
    }

    /// Lets background pages run. `content` is the content manager that has the scripts. They
    /// need a rendering context, but draw nothing.
    pub fn start(
        self: &Rc<Self>,
        servo: &Servo,
        rendering_context: Rc<dyn RenderingContext>,
        content: Rc<UserContentManager>,
        tabs: Rc<dyn Tabs>,
    ) {
        *self.environment.borrow_mut() = Some(Environment {
            servo: servo.clone(),
            rendering_context,
            content,
            delegate: Rc::new(BackgroundPages {
                extensions: Rc::downgrade(self),
            }),
            tabs,
        });
        for installed in self.by_id.values() {
            installed.session.borrow_mut().installed(&|e| self.open(e));
        }
        self.startup_at.set(Some(Instant::now() + STARTUP_DELAY));
    }

    /// Closes the background pages. Call this before Servo is dropped.
    pub fn stop(&self) {
        for installed in self.by_id.values() {
            installed.close_offscreen(self);
            installed.session.borrow_mut().sleep();
        }
        *self.environment.borrow_mut() = None;
    }

    /// Does what is due, such as alarms, and returns when to call this again. That can change
    /// with every message.
    pub fn tick(&self) -> Option<Instant> {
        self.pass_on_requests();
        self.pass_on_cookies();
        self.pass_on_downloads();
        let now = Instant::now();
        let startup_at = self.startup_at.get().filter(|startup_at| {
            let is_due = *startup_at <= now;
            if is_due {
                self.browser_started();
            }
            !is_due
        });
        let release_at = self.release_at.get().filter(|release_at| {
            let is_due = *release_at <= now;
            if is_due {
                self.release_at.set(None);
                servo_allocator::release_memory();
            }
            !is_due
        });
        self.by_id
            .values()
            .filter_map(|installed| {
                let mut session = installed.session.borrow_mut();
                let was_awake = session.is_awake();
                let next = session.tick(now, self.idle_limit.get(), &|e| self.open(e));
                if was_awake && !session.is_awake() {
                    self.release_at.set(Some(now + RELEASE_DELAY));
                    return next.into_iter().chain(self.release_at.get()).min();
                }
                next
            })
            .chain(self.close_old_notifications(now))
            .chain(self.look_for_user(now))
            .chain(startup_at)
            .chain(release_at)
            .min()
    }

    /// Tells extensions about requests, and the network's threads who listens.
    fn pass_on_requests(&self) {
        for event in self.rules.web_requests.take_events() {
            let Some(installed) = self.by_id.get(&event.extension_id) else {
                continue;
            };
            let tab = event
                .webview
                .filter(|webview| self.is_tab(*webview))
                .map_or(-1, |webview| self.tab_id(webview) as i64);
            if event.wanted_tab.is_some_and(|wanted| wanted != tab) {
                continue;
            }
            let client = (event.document)
                .filter(|_| event.name == requests::FETCH)
                .and_then(|document| installed.session.borrow().client_id(document));
            let details = match client {
                Some(client) => format!(r#"{},"clientId":{}}}"#, event.details, json!(client)),
                None => format!(r#"{},"tabId":{tab}}}"#, event.details),
            };
            installed.session.borrow_mut().fire_request(
                &event.name,
                &details,
                event.answer,
                &|e| self.open(e),
            );
        }
        for installed in self.by_id.values() {
            installed.update_request_events(&self.rules);
        }
    }

    fn pass_on_cookies(&self) {
        for change in self.cookie_changes.take() {
            let mut args = None;
            for installed in self.by_id.values() {
                if cookies::is_open_to(&installed.extension, &change.cookie) {
                    let args = args.get_or_insert_with(|| cookies::describe_change(&change));
                    installed.fire(self, "cookies.onChanged", args);
                }
            }
        }
    }

    fn pass_on_downloads(&self) {
        let Some(downloads) = self.served.downloads() else {
            return;
        };
        let events = self.known_downloads.borrow_mut().update(downloads);
        for (name, args) in events {
            let (name, args) = (format!("downloads.{name}"), args.to_string());
            for installed in self.by_id.values() {
                if installed.extension.has_permission("downloads") {
                    installed.fire(self, &name, &args);
                }
            }
        }
    }

    /// Tells extensions that want to know whether the user is there. Returns when to look again.
    fn look_for_user(&self, now: Instant) -> Option<Instant> {
        const EVENT: &str = "idle.onStateChanged";
        let mut soonest = None;
        for installed in self.by_id.values() {
            if !installed.session.borrow().has_listeners(EVENT) {
                continue;
            }
            let (state, next) = (installed.idle.borrow_mut()).tick(self.last_input.get(), now);
            if let Some(state) = state {
                installed.fire(self, EVENT, &json!([state.name()]).to_string());
            }
            soonest = soonest.into_iter().chain(next).min();
        }
        soonest
    }

    /// The user has done something in the window.
    pub fn note_input(&self, at: Instant) {
        self.last_input.set(at);
    }

    /// Whether an extension's background page is open.
    pub fn is_awake(&self, extension_id: &str) -> bool {
        let installed = self.by_id.get(extension_id);
        installed.is_some_and(|installed| installed.session.borrow().is_awake())
    }

    /// Changes how long a background page stays open with nothing to do.
    pub fn set_idle_limit(&self, limit: Duration) {
        self.idle_limit.set(limit);
    }

    /// Runs the extensions that want to run at startup. The first page goes first.
    fn browser_started(&self) {
        if self.startup_at.take().is_some() {
            self.fire("runtime.onStartup", "[]");
        }
    }

    /// Call this from [`WebViewDelegate::handle_world_document_closed`].
    pub fn document_closed(&self, document: WorldDocumentId) {
        for installed in self.by_id.values() {
            installed.session.borrow_mut().document_closed(document);
            installed.update_request_events(&self.rules);
        }
    }

    /// Call this from [`WebViewDelegate::handle_world_message`].
    pub fn handle(&self, webview: &WebView, message: WorldMessage, request: StringRequest) {
        let id = message.world.split(USER_WORLD).next().unwrap_or_default();
        let Some(installed) = self.by_id.get(id) else {
            return request.failure("This extension is not loaded.".into());
        };
        match serde_json::from_str(&message.body) {
            Ok(operation) => installed.handle(self, webview, message, operation, request),
            Err(error) => request.failure(format!("Invalid arguments: {error}")),
        }
    }

    // What happens in the browser

    /// Call this for each new load status of a tab.
    pub fn tab_load_status(&self, tab: &WebView, status: LoadStatus) {
        self.navigation_events(tab, status);
        let status = match status {
            LoadStatus::Started => "loading",
            LoadStatus::Complete | LoadStatus::Stopped => {
                self.browser_started();
                "complete"
            }
            LoadStatus::HeadParsed => return,
        };
        self.tab_event(
            tab,
            "tabs.onUpdated",
            |id, tab| json!([id, { "status": status }, tab]),
        );
    }

    /// `chrome.webNavigation`. Only for whole pages, not for the frames in them.
    fn navigation_events(&self, tab: &WebView, status: LoadStatus) {
        let names: &[&str] = match status {
            LoadStatus::Started => &["onBeforeNavigate"],
            LoadStatus::HeadParsed => &["onCommitted"],
            LoadStatus::Complete => &["onDOMContentLoaded", "onCompleted"],
            LoadStatus::Stopped => &["onErrorOccurred"],
        };
        for name in names {
            self.tab_event(tab, &format!("webNavigation.{name}"), |id, details| {
                let mut event = json!({
                    "tabId": id,
                    "frameId": 0,
                    "parentFrameId": -1,
                    "frameType": "outermost_frame",
                    "documentLifecycle": "active",
                    "processId": -1,
                    "timeStamp": session::milliseconds(),
                    // The permission for these events covers the address.
                    "url": tab.url().map(String::from).or_else(|| {
                        details["url"].as_str().map(str::to_owned)
                    }),
                });
                match *name {
                    "onCommitted" => {
                        event["transitionType"] = json!("link");
                        event["transitionQualifiers"] = json!([]);
                    }
                    "onErrorOccurred" => event["error"] = json!("net::ERR_ABORTED"),
                    _ => {}
                }
                json!([event])
            });
        }
    }

    pub fn tab_closed(&self, tab: WebViewId) {
        let window = self.window_of(tab);
        self.page_closed(tab);
        let id = self.tab_ids.borrow_mut().remove(&tab);
        if let Some(id) = id {
            let details = json!([id, { "windowId": window, "isWindowClosing": false }]);
            self.fire("tabs.onRemoved", &details.to_string());
        }
    }

    /// Forgets the scripts of a closed tab or popup.
    pub fn page_closed(&self, webview: WebViewId) {
        self.rules.page_closed(webview);
        if let Some(blocker) = self.rules.ad_blocker.get() {
            blocker.page_closed(webview);
        }
        for installed in self.by_id.values() {
            installed.session.borrow_mut().webview_closed(webview);
        }
    }

    /// What an extension's button looks like for the active tab.
    pub fn button(&self, extension_id: &str) -> Option<Button> {
        self.describe_button(self.by_id.get(extension_id)?)
    }

    /// Whether a button may look different since this was last called. That it also does when
    /// another tab becomes active is left to the caller.
    pub fn take_buttons_changed(&self) -> bool {
        self.rules.take_has_blocked() | self.buttons_changed.replace(false)
    }

    pub fn shortcuts(&self) -> Vec<Shortcut> {
        self.by_id
            .values()
            .flat_map(|installed| {
                installed.extension.commands.iter().map(|command| Shortcut {
                    extension_id: installed.extension.id.clone(),
                    command: command.name.clone(),
                    keys: command.shortcut.clone(),
                })
            })
            .filter(|shortcut| !shortcut.keys.is_empty())
            .collect()
    }

    /// Runs a command for its shortcut. Returns a page to show as a popup, if that is what it is
    /// for.
    pub fn run_command(&self, extension_id: &str, command: &str) -> Option<Url> {
        if matches!(
            command,
            "_execute_action" | "_execute_browser_action" | "_execute_page_action"
        ) {
            return self.click(extension_id);
        }
        let installed = self.by_id.get(extension_id)?;
        let tab = self.used_tab(&installed.extension);
        installed.fire(
            self,
            "commands.onCommand",
            &json!([command, tab]).to_string(),
        );
        None
    }

    /// Clicks an extension's button. Returns the page to show as a popup, if it has one.
    pub fn click(&self, extension_id: &str) -> Option<Url> {
        let installed = self.by_id.get(extension_id)?;
        let popup = self.popup(installed);
        let tab = self.used_tab(&installed.extension);
        if popup.is_none() {
            installed.fire(self, "action.onClicked", &json!([tab]).to_string());
        }
        popup
    }

    /// What extensions add to the menu of a right click on a page.
    pub fn menu(&self, info: &ContextMenuElementInformation) -> Vec<MenuEntry> {
        let installed = self.ids.iter().filter_map(|id| self.by_id.get(id));
        installed
            .flat_map(|installed| {
                let menus = installed.menus.borrow();
                menus
                    .as_ref()
                    .map(|menus| menus.entries(&installed.extension, info))
                    .unwrap_or_default()
            })
            .collect()
    }

    /// What an extension adds to the menu of its button.
    pub fn button_menu(&self, extension_id: &str) -> Vec<MenuEntry> {
        let Some(installed) = self.by_id.get(extension_id) else {
            return Vec::new();
        };
        let menus = installed.menus.borrow();
        let entries = menus
            .as_ref()
            .map(|menus| menus.button_entries(&installed.extension));
        entries.unwrap_or_default()
    }

    /// An extension's name, and the page with its options if it has one.
    pub fn about(&self, extension_id: &str) -> Option<(String, Option<Url>)> {
        let extension = &self.by_id.get(extension_id)?.extension;
        let options = extension.options_page.as_ref();
        Some((
            extension.name.clone(),
            options.and_then(|page| extension.url(page)),
        ))
    }

    /// The user has chosen an item of [`Extensions::menu`], by its extension and id.
    pub fn menu_clicked(
        &self,
        tab: WebViewId,
        extension_id: &str,
        item: &Value,
        info: &ContextMenuElementInformation,
    ) {
        let Some(installed) = self.by_id.get(extension_id) else {
            return;
        };
        let data = {
            let mut menus = installed.menus.borrow_mut();
            menus.as_mut().and_then(|menus| menus.click(item, info))
        };
        if let Some(data) = data {
            let tab = self.tab(self.tab_id(tab)).ok();
            if let Some(tab) = &tab {
                installed.extension.used_on(tab);
            }
            let tab = tab.map(|tab| self.describe_tab(&tab, &installed.extension));
            let args = json!([data, tab]).to_string();
            installed.fire(self, "contextMenus.onClicked", &args);
        }
    }

    /// Whether an extension may use the user's bookmarks, and [`Extensions::set_bookmarks`] is of
    /// any use.
    pub fn wants_bookmarks(&self) -> bool {
        self.bookmarks.borrow().is_some()
    }

    /// Tells extensions what bookmarks there are now, on the bar and elsewhere. Call this at the
    /// start and after every change.
    pub fn set_bookmarks(&self, bar: Vec<BookmarkItem>, other: Vec<BookmarkItem>) {
        let events = match &mut *self.bookmarks.borrow_mut() {
            Some(bookmarks) => bookmarks.update(bar, other),
            None => return,
        };
        self.bookmark_events(&events);
    }

    /// What extensions have done to the bookmarks. The browser's own are to change in the same way
    /// before anything else changes them.
    pub fn take_bookmark_changes(&self) -> Vec<BookmarkChange> {
        let mut bookmarks = self.bookmarks.borrow_mut();
        let changes = bookmarks.as_mut().map(Bookmarks::take_changes);
        changes.unwrap_or_default()
    }

    fn bookmark_events(&self, events: &[bookmarks::Event]) {
        for installed in self.by_id.values() {
            if installed.extension.has_permission("bookmarks") {
                for (name, args) in events {
                    installed.fire(self, name, &args.to_string());
                }
            }
        }
    }

    /// The notifications to show, the oldest of each extension first.
    pub fn notifications(&self) -> Vec<Rc<Notification>> {
        let installed = self.ids.iter().filter_map(|id| self.by_id.get(id));
        installed
            .flat_map(|installed| installed.notifications.borrow().all().collect::<Vec<_>>())
            .collect()
    }

    /// Whether [`Extensions::notifications`] may have others since this was last called.
    pub fn take_notifications_changed(&self) -> bool {
        self.notifications_changed.take()
    }

    pub fn notification_clicked(&self, extension_id: &str, id: &str) {
        if let Some(installed) = self.by_id.get(extension_id) {
            installed.fire(self, "notifications.onClicked", &json!([id]).to_string());
        }
    }

    pub fn notification_button_clicked(&self, extension_id: &str, id: &str, button: usize) {
        if let Some(installed) = self.by_id.get(extension_id) {
            let args = json!([id, button]).to_string();
            installed.fire(self, "notifications.onButtonClicked", &args);
        }
    }

    /// The user has closed a notification.
    pub fn close_notification(&self, extension_id: &str, id: &str) {
        if let Some(installed) = self.by_id.get(extension_id)
            && installed.notifications.borrow_mut().remove(id)
        {
            self.notifications_closed(installed, &[id.to_owned()], true);
        }
    }

    fn close_old_notifications(&self, now: Instant) -> Option<Instant> {
        let mut soonest = None;
        for installed in self.by_id.values() {
            let (closed, next) = installed.notifications.borrow_mut().tick(now);
            if !closed.is_empty() {
                self.notifications_closed(installed, &closed, false);
            }
            soonest = soonest.into_iter().chain(next).min();
        }
        soonest
    }

    fn notifications_closed(&self, installed: &Installed, ids: &[String], by_user: bool) {
        self.notifications_changed.set(true);
        for id in ids {
            let args = json!([id, by_user]).to_string();
            installed.fire(self, "notifications.onClosed", &args);
        }
    }

    /// The extension's name and what it wants to do, for each time one waits for the user to allow
    /// more, with a number for [`Extensions::answer_question`].
    pub fn questions(&self) -> Vec<(u64, String, String)> {
        let questions = self.questions.borrow();
        questions
            .iter()
            .filter_map(|question| {
                let name = self
                    .by_id
                    .get(&question.extension_id)?
                    .extension
                    .name
                    .clone();
                Some((question.id, name, permissions::describe(&question.access)))
            })
            .collect()
    }

    /// The user has allowed an extension to do what it asked for, or not.
    pub fn answer_question(&self, id: u64, is_allowed: bool) {
        let question = {
            let mut questions = self.questions.borrow_mut();
            let index = questions.iter().position(|question| question.id == id);
            index.map(|index| questions.remove(index))
        };
        let Some(question) = question else { return };
        self.notifications_changed.set(true);
        let Some(installed) = self.by_id.get(&question.extension_id) else {
            return question.request.failure("The extension is gone.".into());
        };
        if is_allowed {
            let mut access = installed.extension.granted_access();
            access
                .permissions
                .extend(question.access.permissions.iter().cloned());
            access
                .origins
                .extend(question.access.origins.iter().cloned());
            if let Err(error) = self.change_access(installed, access) {
                return question.request.failure(error);
            }
            let args = json!([question.access]).to_string();
            installed.fire(self, "permissions.onAdded", &args);
        }
        question
            .request
            .success(json!({ "value": is_allowed }).to_string());
    }

    fn change_access(&self, installed: &Installed, access: Access) -> Result<(), String> {
        let extension = &installed.extension;
        extension.set_granted_access(access);
        permissions::save(extension, &self.storage_folder.join(&extension.id))?;
        self.use_permissions(extension);
        if let Some(environment) = self.environment() {
            installed
                .install_worlds(&environment.content, &self.language)
                .map_err(|error| error.to_string())?;
            installed.install_registered(&environment.content);
        }
        Ok(())
    }

    /// `chrome.permissions.request`.
    fn ask_for_access(&self, installed: &Installed, details: &Value, request: StringRequest) {
        let extension = &installed.extension;
        let wanted = permissions::wanted(details);
        let missing = wanted.map(|wanted| permissions::missing(extension, wanted));
        let missing = missing.and_then(|missing| {
            permissions::check(extension, &missing)?;
            Ok(missing)
        });
        match missing {
            Err(error) => request.failure(error),
            Ok(missing) if missing.is_empty() => request.success(r#"{"value":true}"#.into()),
            Ok(access) => {
                let mut questions = self.questions.borrow_mut();
                // Asking again takes the place of asking before.
                let old = questions
                    .iter()
                    .position(|question| question.extension_id == extension.id);
                if let Some(old) = old {
                    let old = questions.remove(old);
                    old.request.success(r#"{"value":false}"#.into());
                }
                let id = self.last_question.get() + 1;
                self.last_question.set(id);
                questions.push(Question {
                    id,
                    extension_id: extension.id.clone(),
                    access,
                    request,
                });
                self.notifications_changed.set(true);
            }
        }
    }

    /// The page that an extension has for new tabs. The last one that was added goes first.
    pub fn new_tab_page(&self) -> Option<Url> {
        let installed = self.ids.iter().rev().filter_map(|id| self.by_id.get(id));
        let mut pages = installed.filter_map(|installed| {
            let extension = &installed.extension;
            extension.url(extension.new_tab.as_ref()?)
        });
        pages.next()
    }

    // Shared by the above

    fn environment(&self) -> Option<Environment> {
        self.environment.borrow().clone()
    }

    fn fire(&self, event: &str, args: &str) {
        for installed in self.by_id.values() {
            installed.fire(self, event, args);
        }
    }

    fn tab_event(&self, tab: &WebView, name: &str, args: impl Fn(u64, Value) -> Value) {
        for installed in self.by_id.values() {
            if installed.session.borrow().has_listeners(name) {
                let details = self.describe_tab(tab, &installed.extension);
                let args = args(self.tab_id(tab.id()), details);
                installed.fire(self, name, &args.to_string());
            }
        }
    }

    /// Opens an extension's background page.
    fn open(&self, extension: &Extension) -> Option<WebView> {
        let background = extension.background.as_ref()?;
        self.open_hidden(extension.url(&background.page)?)
    }
}

/// Receives what background pages say.
struct BackgroundPages {
    extensions: Weak<Extensions>,
}

impl WebViewDelegate for BackgroundPages {
    fn notify_load_status_changed(&self, webview: WebView, status: LoadStatus) {
        if let Some(extensions) = self.extensions.upgrade() {
            for installed in extensions.by_id.values() {
                installed.offscreen_load_status(webview.id(), status);
            }
        }
    }

    fn handle_world_message(
        &self,
        webview: WebView,
        message: WorldMessage,
        request: StringRequest,
    ) {
        if let Some(extensions) = self.extensions.upgrade() {
            extensions.handle(&webview, message, request);
        }
    }

    fn handle_world_document_closed(&self, _: WebView, document: WorldDocumentId) {
        if let Some(extensions) = self.extensions.upgrade() {
            extensions.document_closed(document);
        }
    }

    fn show_console_message(&self, _: WebView, level: ConsoleLogLevel, message: String) {
        if matches!(level, ConsoleLogLevel::Error | ConsoleLogLevel::Warn) {
            eprintln!("sanderling: from an extension: {message}");
        }
    }
}

impl Extension {
    /// The address of a file in the extension.
    pub fn url(&self, path: &str) -> Option<Url> {
        let base = Url::parse(&format!("{SCHEME}://{}/", self.id)).ok()?;
        // `join` can lead anywhere, which a manifest or script could use.
        base.join(path)
            .ok()
            .filter(|url| url.as_str().starts_with(base.as_str()))
    }

    /// Whether the address is one of the extension's own pages.
    fn owns(&self, url: &Url) -> bool {
        url.scheme() == SCHEME && url.host_str() == Some(&self.id)
    }

    /// `api.js` with what it needs to know. `more` is only for some of the contexts.
    fn api(&self, language: &str, more: Value) -> Result<String, serde_json::Error> {
        let mut details = json!({
            "id": self.id,
            "manifest": self.manifest,
            // As text, so that it is not parsed until it is needed.
            "messages": serde_json::to_string(&self.messages)?,
            "language": language,
            "permissions": self.access().permissions,
        });
        if let (Value::Object(details), Value::Object(more)) = (&mut details, more) {
            details.extend(more);
        }
        let (code, end) = include_str!("api.js")
            .rsplit_once("__EXTENSION__")
            .expect("the last line has it");
        if details["context"] != "page" {
            let (start, rest) = code.split_once("// PAGES").expect("it is marked");
            let (_, rest) = rest.split_once("// END OF PAGES").expect("it is marked");
            return Ok(format!("{start}{rest}{details}{end}"));
        }
        Ok(format!("{code}{details}{end}"))
    }
}

impl Installed {
    /// `folder` is for its data.
    fn new(
        extension: Arc<Extension>,
        folder: &Path,
        rules: &Arc<Rules>,
        language: &str,
    ) -> Result<Self, Box<dyn Error>> {
        permissions::load(&extension, folder)?;
        let has_rules = [
            "declarativeNetRequest",
            "declarativeNetRequestWithHostAccess",
        ]
        .iter()
        .any(|name| extension.can_have_permission(name));
        let rule_sets = has_rules
            .then(|| RuleSets::new(extension.clone(), rules.clone(), folder))
            .transpose()?;
        let registered = extension
            .can_have_permission("scripting")
            .then(|| Registered::new(extension.clone(), folder, Origin::Extension))
            .transpose()?;
        let user_scripts = extension
            .can_have_permission("userScripts")
            .then(|| Registered::new(extension.clone(), folder, Origin::User))
            .transpose()?;
        let menus = extension
            .can_have_permission("contextMenus")
            .then(|| Menus::new(&extension, folder))
            .transpose()?;
        Ok(Self {
            menus: RefCell::new(menus),
            notifications: RefCell::default(),
            idle: RefCell::default(),
            session: RefCell::new(Session::new(extension.clone(), folder)?),
            offscreen: RefCell::default(),
            areas: RefCell::default(),
            open_areas: RefCell::new(HashSet::from([Area::Local, Area::Sync])),
            rule_sets: RefCell::new(rule_sets),
            registered: RefCell::new(registered),
            user_scripts: RefCell::new(user_scripts),
            user_preludes: Default::default(),
            world: UserScriptWorld {
                name: extension.id.clone(),
                prelude: Arc::new(extension.api(language, json!({ "context": "content" }))?),
                in_page: false,
            },
            nonce: random_name()?,
            worlds: RefCell::default(),
            extension,
        })
    }

    /// A world for `chrome.userScripts`, which can at most send messages to the extension.
    fn user_world(&self, id: &str, can_send: bool) -> Result<UserScriptWorld, String> {
        let prelude = &self.user_preludes[usize::from(can_send)];
        let prelude = match prelude.get() {
            Some(prelude) => prelude.clone(),
            None => {
                let details = json!({ "context": "user", "canSend": can_send });
                let api = self.extension.api("", details);
                let api = Arc::new(api.map_err(|error| error.to_string())?);
                prelude.get_or_init(|| api).clone()
            }
        };
        Ok(UserScriptWorld {
            name: format!("{}{USER_WORLD}{id}", self.extension.id),
            prelude,
            in_page: false,
        })
    }

    /// A content script as the engine takes it.
    fn prepare(&self, script: &ContentScript) -> Result<Content, String> {
        let address = |file: &SourceFile| {
            let url = self.extension.url(&file.name);
            url.ok_or_else(|| format!("{}: not a valid name", file.name))
        };
        let mut content = Content::default();
        for file in &script.css {
            let sheet = UserStyleSheet::new(file.text.clone(), address(file)?);
            content
                .stylesheets
                .push(Rc::new(sheet.with_filter(script.filter.clone())));
        }
        for file in &script.js {
            let path = PathBuf::from(String::from(address(file)?));
            let mut user_script = UserScript::new(file.text.clone(), Some(path))
                .with_run_at(script.run_at)
                .with_filter(script.filter.clone());
            user_script = match &script.place {
                ScriptPlace::Page => user_script,
                ScriptPlace::Isolated => user_script.in_world(self.world.clone()),
                ScriptPlace::User { id, can_send } => {
                    user_script.in_world(self.user_world(id, *can_send)?)
                }
            };
            content.scripts.push(Rc::new(user_script));
        }
        Ok(content)
    }

    fn install(&self, content: &UserContentManager, language: &str) -> Result<(), Box<dyn Error>> {
        self.install_worlds(content, language)?;
        self.install_registered(content);
        for script in &self.extension.content_scripts {
            self.prepare(script)?.add_to(content);
        }
        Ok(())
    }

    /// Gives the scripts that the extension has added to pages, in place of those from before.
    fn install_registered(&self, content: &UserContentManager) {
        for registered in [&self.registered, &self.user_scripts] {
            if let Some(registered) = &mut *registered.borrow_mut() {
                registered.install(content, &|script| self.prepare(script));
            }
        }
    }

    /// Gives the API to the extension's own pages, and to those where it may run scripts when it
    /// wants to. Takes the place of what this did before.
    fn install_worlds(
        &self,
        content: &UserContentManager,
        language: &str,
    ) -> Result<(), Box<dyn Error>> {
        let extension = &self.extension;
        let mut scripts = Vec::new();
        if self.registered.borrow().is_some() {
            // Makes a world in each page, so that there is one when the extension wants to run a
            // script in it.
            let everywhere = UserScriptFilter {
                matches: manifest::parse_patterns(&extension.access().origins)?,
                all_frames: true,
                fallback: UserScriptFallback::Origin,
                ..UserScriptFilter::default()
            };
            scripts.push(Rc::new(
                UserScript::new(String::new(), None)
                    .with_filter(everywhere)
                    .in_world(self.world.clone()),
            ));
        }

        // The API for the extension's own pages comes with an empty script.
        let base = Url::parse(&format!("{SCHEME}://{}/", extension.id))?;
        let background = extension.background.as_ref();
        let details = json!({
            "context": "page",
            "background": background.map(|background| &background.page),
            "worker": background.and_then(|background| background.worker.as_ref()),
            "nonce": self.nonce,
            "hosts": !(extension.hosts.is_empty() && extension.optional.origins.is_empty()),
        });
        let own_pages = UserScriptFilter {
            matches: vec![format!("{base}*").parse()?],
            all_frames: true,
            ..UserScriptFilter::default()
        };
        scripts.push(Rc::new(
            UserScript::new(String::new(), None)
                .with_run_at(UserScriptRunAt::DocumentStart)
                .with_filter(own_pages)
                .in_world(UserScriptWorld {
                    name: extension.id.clone(),
                    prelude: Arc::new(extension.api(language, details)?),
                    in_page: true,
                }),
        ));
        for script in &scripts {
            content.add_script(script.clone());
        }
        for script in self.worlds.replace(scripts) {
            content.remove_script(script);
        }
        Ok(())
    }

    fn fire(&self, extensions: &Extensions, event: &str, args: &str) {
        let mut session = self.session.borrow_mut();
        session.fire(event, args, &|e| extensions.open(e));
    }

    fn handle(
        &self,
        extensions: &Extensions,
        webview: &WebView,
        from: WorldMessage,
        operation: Request,
        request: StringRequest,
    ) {
        let open = |extension: &Extension| extensions.open(extension);
        let mut session = self.session.borrow_mut();
        let user_world = from.world.split_once(USER_WORLD);
        let user_world = user_world.map(|(_, name)| session.user_world(name));
        if user_world.is_some() && !operation.is_for_user_scripts() {
            return request.failure("User scripts cannot do this.".into());
        }
        let place = Place {
            url: &from.url,
            site: &from.site,
            webview: webview.id(),
            document: ScriptId {
                document: from.document,
                user_world,
            },
            is_top_level: from.is_top_level,
            is_page: user_world.is_none() && self.extension.owns(&from.url),
            has_access: self.extension.has_access_to(&from.site),
        };
        session.used(place.document);
        match operation {
            Request::Listen {} => return session.listen(place, request),
            Request::Leave {} => session.leave(place.document),
            Request::Ready {} => session.ready(place),
            Request::Subscribe { event } => {
                if event.starts_with(requests::PREFIX)
                    && let Err(error) = requests::check(&self.extension, &event)
                {
                    return request.failure(error);
                }
                if event.starts_with("webNavigation.")
                    && !self.extension.has_permission("webNavigation")
                {
                    return request.failure(
                        "The extension does not have the webNavigation permission.".into(),
                    );
                }
                session.subscribe(place, event);
                drop(session);
                // Now, because the script can start a request right away.
                self.update_request_events(&extensions.rules);
            }
            Request::Unsubscribe { event } => session.unsubscribe(place, &event),
            Request::Message { message } => {
                let sender = extensions.sender(&self.extension, webview, &from);
                let event = if user_world.is_some() {
                    USER_MESSAGE
                } else {
                    MESSAGE
                };
                return session.send_message(
                    place.document,
                    event,
                    &Audience::Pages,
                    message.get(),
                    &sender,
                    request,
                    &open,
                );
            }
            Request::TabMessage { target, message } if place.is_page => {
                let Some(audience) = extensions.audience(target) else {
                    return request.success(session::error(session::NO_RECEIVER));
                };
                let sender = extensions.sender(&self.extension, webview, &from);
                return session.send_message(
                    place.document,
                    MESSAGE,
                    &audience,
                    message.get(),
                    &sender,
                    request,
                    &open,
                );
            }
            Request::Reply { id, response } => {
                session.reply(place.document, id, response.get().to_owned());
            }
            Request::NoReply { id } => session.no_reply(place.document, id),
            Request::Connect { port, name, target } => {
                let audience = match target {
                    None => Some(Audience::Pages),
                    Some(target) if place.is_page => extensions.audience(target),
                    Some(_) => None,
                };
                let sender = extensions.sender(&self.extension, webview, &from);
                let event = if user_world.is_some() {
                    USER_CONNECT
                } else {
                    CONNECT
                };
                let result = audience
                    .ok_or(session::NO_RECEIVER)
                    .and_then(|to| session.connect(place, event, port, &name, &to, &sender, &open));
                if let Err(error) = result {
                    return request.failure(error.into());
                }
            }
            Request::PortMessage { port, message } => {
                session.port_message(place.document, &port, message.get());
            }
            Request::PortDisconnect { port } => session.port_disconnect(place.document, &port),
            Request::Executed { id, result } => {
                session.executed(place, id, result.unwrap_or_default());
            }
            Request::Lock(wish) if place.is_page => {
                return (session.locks).ask(place.webview, from.document, wish, request);
            }
            Request::Unlock { id } => session.locks.release(from.document, id),
            Request::Clients {} if place.is_page => {
                return request.success(session.clients().to_string());
            }
            Request::WakeWorker { client } if place.is_page => {
                let args = json!([{ "id": client, "url": place.url.as_str() }]).to_string();
                session.fire(session::WORKER_MESSAGE, &args, &open);
            }
            Request::Locks {} if place.is_page => {
                return request.success(session.locks.describe().to_string());
            }
            Request::Call { api, args } if place.is_page => {
                if let Some(name) = api.strip_prefix("scripting.")
                    && matches!(name, "executeScript" | "insertCSS" | "removeCSS")
                {
                    let details = args.first().unwrap_or(&Value::Null);
                    let injection = scripting::injection(&self.extension, name, details);
                    return match injection {
                        Ok((target, task)) => {
                            let world = self.world.clone();
                            self.inject(extensions, &mut session, target, task, world, request)
                        }
                        Err(error) => request.failure(error),
                    };
                }
                if api == "userScripts.execute" {
                    let details = args.first().unwrap_or(&Value::Null);
                    return match self.user_injection(&mut session, details) {
                        Ok((target, task, world)) => {
                            self.inject(extensions, &mut session, target, task, world, request)
                        }
                        Err(error) => request.failure(error),
                    };
                }
                // Calls can lead to events, which need the session.
                drop(session);
                if api == "permissions.request" {
                    let details = args.first().unwrap_or(&Value::Null);
                    return extensions.ask_for_access(self, details, request);
                }
                if let Some(name) = api.strip_prefix("offscreen.") {
                    let details = args.first().unwrap_or(&Value::Null);
                    return self.call_offscreen(extensions, name, details, request);
                }
                if api == "tabs.captureVisibleTab" {
                    return extensions.capture(&self.extension, &args, request);
                }
                return match self.call(extensions, webview, &api, &args) {
                    Ok(None) => request.success("{}".into()),
                    Ok(Some(value)) => request.success(json!({ "value": value }).to_string()),
                    Err(error) => request.failure(error),
                };
            }
            Request::TabMessage { .. }
            | Request::Call { .. }
            | Request::Lock(_)
            | Request::Locks {}
            | Request::Clients {}
            | Request::WakeWorker { .. } => {
                return request.failure("Content scripts cannot do this.".into());
            }
            storage => {
                drop(session);
                return match self.use_storage(extensions, place, storage) {
                    Ok(json) => request.success(json),
                    Err(error) => request.failure(error),
                };
            }
        }
        request.success("null".into());
    }

    /// What `chrome.userScripts.execute` is to do, and the world for it.
    fn user_injection(
        &self,
        session: &mut Session,
        details: &Value,
    ) -> Result<(scripting::Target, Value, UserScriptWorld), String> {
        let registered = self.user_scripts.borrow();
        let registered = registered
            .as_ref()
            .filter(|_| self.extension.has_permission("userScripts"))
            .ok_or("The extension does not have the permission for this.")?;
        let (mut target, task, name) = scripting::user_injection(&self.extension, details)?;
        let world = match name {
            // The extension's own script there runs it in the page's world.
            None => self.world.clone(),
            Some(name) => {
                target.user_world = Some(session.user_world(&name));
                self.user_world(&name, registered.can_send(&name))?
            }
        };
        Ok((target, task, world))
    }

    /// Has a script or style put into the documents of a tab, by the script of `world` there.
    fn inject(
        &self,
        extensions: &Extensions,
        session: &mut Session,
        target: scripting::Target,
        task: Value,
        world: UserScriptWorld,
        request: StringRequest,
    ) {
        let tab = match extensions.tab(target.tab_id) {
            Ok(tab) => tab.id(),
            Err(error) => return request.failure(error),
        };
        if session.has_script_in(tab, target.user_world)
            || !extensions.may_use_tab(&self.extension, target.tab_id)
        {
            return session.execute(tab, &target, task, request);
        }
        // The page has none of the extension's scripts yet that could do this.
        if let Some(environment) = extensions.environment() {
            environment.content.add_script(Rc::new(
                UserScript::new(String::new(), None)
                    .in_world(world)
                    .now_in(tab),
            ));
        }
        session.execute_soon(tab, target, task, request);
    }

    fn update_request_events(&self, rules: &Rules) {
        if let Some(events) = self.session.borrow_mut().take_request_events()
            && self.extension.has_permission("webRequest")
        {
            rules.web_requests.set_listeners(&self.extension, &events);
        }
    }

    fn use_storage(
        &self,
        extensions: &Extensions,
        place: Place,
        operation: Request,
    ) -> Result<String, String> {
        if !self.extension.has_permission("storage") {
            return Err("The extension does not have the storage permission.".into());
        }
        let name = match &operation {
            Request::StorageGet { area, .. }
            | Request::StorageGetKeys { area }
            | Request::StorageBytesInUse { area, .. }
            | Request::StorageSet { area, .. }
            | Request::StorageRemove { area, .. }
            | Request::StorageClear { area }
            | Request::StorageAccessLevel { area, .. } => *area,
            _ => return Err("This is not about storage.".into()),
        };
        let is_set_level = matches!(operation, Request::StorageAccessLevel { .. });
        if !place.is_page && (is_set_level || !self.open_areas.borrow().contains(&name)) {
            return Err("Access to storage is not allowed from this context.".into());
        }
        if let Request::StorageAccessLevel { level, .. } = operation {
            let mut open_areas = self.open_areas.borrow_mut();
            if level == AccessLevel::TrustedAndUntrustedContexts {
                open_areas.insert(name);
            } else {
                open_areas.remove(&name);
            }
            return Ok("null".into());
        }
        let wanted = self.session.borrow().has_listeners(STORAGE_CHANGED);
        let mut areas = self.areas.borrow_mut();
        let area = self.area(&mut areas, name, extensions)?;
        let changes = match operation {
            Request::StorageGet { keys, .. } => return Ok(area.get(keys.as_deref())),
            Request::StorageGetKeys { .. } => return to_json(&area.keys()),
            Request::StorageBytesInUse { keys, .. } => {
                return to_json(&area.bytes_in_use(keys.as_deref()));
            }
            Request::StorageSet { items, .. } => area.set(items, wanted)?,
            Request::StorageRemove { keys, .. } => area.remove(Some(&keys), wanted),
            _ => area.remove(None, wanted),
        };
        drop(areas);
        self.storage_changed(extensions, name, &changes)?;
        Ok("null".into())
    }

    fn area<'a>(
        &self,
        areas: &'a mut HashMap<Area, StorageArea>,
        area: Area,
        extensions: &Extensions,
    ) -> Result<&'a mut StorageArea, String> {
        use std::collections::hash_map::Entry;

        let entry = match areas.entry(area) {
            Entry::Occupied(entry) => return Ok(entry.into_mut()),
            Entry::Vacant(entry) => entry,
        };
        let ten_megabytes = Limits {
            total_bytes: Some(10 * 1024 * 1024),
            ..Limits::default()
        };
        let (file, limits) = match area {
            Area::Session => return Ok(entry.insert(StorageArea::in_memory(ten_megabytes))),
            Area::Local if self.extension.has_permission("unlimitedStorage") => {
                ("local.json", Limits::default())
            }
            Area::Local => ("local.json", ten_megabytes),
            // There is nothing to sync with yet, so this is a second local area.
            Area::Sync => (
                "sync.json",
                Limits {
                    total_bytes: Some(100 * 1024),
                    item_bytes: Some(8 * 1024),
                    items: Some(512),
                },
            ),
        };
        let path = extensions
            .storage_folder
            .join(&self.extension.id)
            .join(file);
        let area = StorageArea::open(path, limits)
            .map_err(|error| format!("The extension's data cannot be read: {error}"))?;
        Ok(entry.insert(area))
    }

    fn storage_changed(
        &self,
        extensions: &Extensions,
        area: Area,
        changes: &Changes,
    ) -> Result<(), String> {
        let mut session = self.session.borrow_mut();
        if changes.is_empty() {
            return Ok(());
        }
        let area_name = match area {
            Area::Local => "local",
            Area::Sync => "sync",
            Area::Session => "session",
        };
        let args = format!(r#"[{},"{area_name}"]"#, to_json(changes)?);
        let open = |extension: &Extension| extensions.open(extension);
        if self.open_areas.borrow().contains(&area) {
            session.fire_everywhere(STORAGE_CHANGED, &args, &open);
        } else {
            session.fire(STORAGE_CHANGED, &args, &open);
        }
        Ok(())
    }
}

fn to_json(value: &impl serde::Serialize) -> Result<String, String> {
    serde_json::to_string(value).map_err(|error| error.to_string())
}

/// 128 random bits, that a page cannot guess.
fn random_name() -> Result<String, Box<dyn Error>> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}
