//! One extension while the browser runs: which of its documents listen for what, the messages
//! between them, and its background page, which is open only while there is something for it to do.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::error::Error;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Value, json};
use servo::{StringRequest, WebView, WebViewId, WorldDocumentId};
use url::Url;

use super::locks::Locks;
use super::manifest::Extension;
use super::storage::{Items, Limits, StorageArea};
use super::{requests, scripting};

/// The events for a new port, from the extension's own scripts and from the user's.
pub const CONNECT: &str = "runtime.onConnect";
pub const USER_CONNECT: &str = "runtime.onUserScriptConnect";
pub const NO_RECEIVER: &str = "Could not establish connection. Receiving end does not exist.";
const CLOSED: &str = "The message channel closed before a response was received.";

/// How many events wait for a document before it is taken to be gone.
const MAX_WAITING_EVENTS: usize = 16384;
/// Sanderling: maximum passive events buffered per extension while startup wakeups are deferred.
const MAX_DEFERRED_EVENTS: usize = 256;
/// Sanderling: cap for non-blocking `webRequest.*` events inside `deferred` so noisy initial loads
/// cannot evict lifecycle events (`runtime.onStartup`, `tabs.*`, `webNavigation.*`).
const MAX_DEFERRED_REQUESTS: usize = 128;
/// How long a background page may take to load.
const START_LIMIT: Duration = Duration::from_secs(30);
/// How long a page may take to get its first script of the extension's.
const SCRIPT_LIMIT: Duration = Duration::from_secs(5);
/// How long the frames in it have after that.
const FRAMES_DELAY: Duration = Duration::from_millis(50);

/// Opens the extension's background page.
pub type Open<'a> = &'a dyn Fn(&Extension) -> Option<WebView>;

pub struct Session {
    pub extension: Arc<Extension>,
    /// What the button looks like and does, by property and then by tab.
    pub action: HashMap<(String, Option<u64>), Value>,
    documents: HashMap<ScriptId, Document>,
    /// The names that were seen of worlds for `chrome.userScripts`.
    user_worlds: Vec<String>,
    background: Background,
    responses: HashMap<u64, PendingResponse>,
    /// Scripts that are running in pages for `chrome.scripting`.
    executions: HashMap<u64, Execution>,
    /// For pages where the extension has no script yet that could run them.
    delayed: Vec<Delayed>,
    pub locks: Locks,
    last_message_id: u64,
    /// The scripts choose the names.
    ports: HashMap<String, Port>,
    /// The pages that talk to programs on this computer.
    with_programs: HashSet<ScriptId>,
    /// The version whose background page last ran. None if none has.
    version: Option<String>,
    /// Whether another browser had it, with the data that it has now.
    was_moved: bool,
    /// The events that the background page listens for, so that it need not run to find out.
    background_events: BTreeSet<String>,
    alarms: BTreeMap<String, Alarm>,
    /// Keeps the three above.
    saved: StorageArea,
    /// Whether what `request_events` returns may have changed.
    request_events_changed: bool,
    /// Sanderling: passive events queued while startup service-worker wakeups are deferred.
    deferred: Vec<Event>,
    /// Sanderling: number of non-blocking `webRequest.*` events currently in `deferred`.
    deferred_requests: usize,
}

/// Tells a service worker that a page has messages for it.
pub const WORKER_MESSAGE: &str = "_worker.message";
/// What the name begins with that a page is known to its service worker by.
const WORKER_CLIENT: &str = "_worker.client.";

/// The scripts of one world in a document.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub struct ScriptId {
    pub document: WorldDocumentId,
    /// Which of the worlds for `chrome.userScripts`, as `Session::user_world` numbers them. None
    /// for the extension's own scripts.
    pub user_world: Option<usize>,
}

/// A document with a script that has added a listener or has a port.
struct Document {
    webview: WebViewId,
    is_top_level: bool,
    /// Whether this is one of the extension's own pages, not a content script.
    is_page: bool,
    /// Whether the extension may run other scripts there.
    has_access: bool,
    /// The address when it first sent something.
    url: Url,
    /// See [`servo::WorldMessage::site`].
    site: Url,
    events: HashSet<String>,
    /// The script's request, which is answered when there is an event.
    request: Option<StringRequest>,
    /// Events, as JSON, from between two requests.
    waiting: Vec<String>,
}

impl Document {
    /// A page chooses its id and listens for an event with that in its name.
    fn client_id(&self) -> Option<&str> {
        (self.events.iter()).find_map(|name| name.strip_prefix(WORKER_CLIENT))
    }
}

enum Background {
    Asleep,
    Starting {
        webview: WebView,
        since: Instant,
        waiting: Vec<Event>,
    },
    Awake {
        webview: WebView,
        document: ScriptId,
        last_used: Instant,
    },
}

#[derive(Clone)]
struct Event {
    kind: Kind,
    json: String,
}

#[derive(Clone)]
enum Kind {
    Named(String),
    /// Something with an answer, by its id, and the event's name.
    Message(u64, String),
    /// A port, and the event's name.
    Connect(String, String),
    /// A message through a port or its end, or a script to run.
    Port,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Target {
    Document(ScriptId),
    /// The background page before its scripts have run.
    Background,
}

struct PendingResponse {
    /// Who could still answer.
    waiting_for: HashSet<Target>,
    asker: Asker,
}

enum Asker {
    Script(StringRequest),
    /// A request to a site, which goes on without an answer if this is dropped.
    Network(requests::Answer),
}

struct Execution {
    waiting_for: HashSet<ScriptId>,
    /// What `chrome.scripting.executeScript` returns, one for each frame.
    results: Vec<Value>,
    /// `insertCSS` and `removeCSS` return nothing.
    has_results: bool,
    request: StringRequest,
}

struct Delayed {
    webview: WebViewId,
    target: scripting::Target,
    task: Value,
    request: StringRequest,
    until: Instant,
    /// Whether there is such a script in the page now.
    is_there: bool,
}

struct Port {
    opener: ScriptId,
    others: HashSet<Target>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Alarm {
    pub name: String,
    /// In milliseconds since 1970.
    pub scheduled_time: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub period_in_minutes: Option<f64>,
}

/// Where a script that sent something runs.
#[derive(Clone, Copy)]
pub struct Place<'a> {
    pub url: &'a Url,
    pub site: &'a Url,
    pub webview: WebViewId,
    pub document: ScriptId,
    pub is_top_level: bool,
    pub is_page: bool,
    /// Whether the extension has permission for the document's site.
    pub has_access: bool,
}

/// The documents that a message is for.
pub enum Audience {
    /// The extension's own pages.
    Pages,
    Tab {
        webview: WebViewId,
        frame: Option<u64>,
        document: Option<String>,
    },
}

impl Session {
    pub fn new(extension: Arc<Extension>, folder: &Path) -> Result<Self, Box<dyn Error>> {
        let saved = StorageArea::open(folder.join("background.json"), Limits::default())
            .map_err(|error| format!("the extension's saved state cannot be read: {error}"))?;
        let items = saved.items()?;
        Ok(Self {
            extension,
            action: HashMap::new(),
            documents: HashMap::new(),
            user_worlds: Vec::new(),
            background: Background::Asleep,
            responses: HashMap::new(),
            executions: HashMap::new(),
            delayed: Vec::new(),
            locks: Locks::default(),
            last_message_id: 0,
            ports: HashMap::new(),
            with_programs: HashSet::new(),
            version: load(&items, "version"),
            was_moved: load(&items, "moved"),
            background_events: load(&items, "events"),
            alarms: load(&items, "alarms"),
            saved,
            request_events_changed: true,
            deferred: Vec::new(),
            deferred_requests: 0,
        })
    }

    /// Tells the background page if it is new. Runs one that never sleeps.
    pub fn installed(&mut self, open: Open) {
        if self.extension.background.is_none() {
            return;
        }
        let version = Some(&self.extension.version);
        if self.version.as_ref() != version {
            let details = match &self.version {
                // It has all its data. Many would start anew, or welcome the user, if they were told
                // that they are new.
                None if self.was_moved => json!({
                    "reason": "update",
                    "previousVersion": version,
                }),
                None => json!({ "reason": "install" }),
                Some(previous) => json!({ "reason": "update", "previousVersion": previous }),
            };
            // The new version may listen for other things. It says so when it runs.
            self.background_events.clear();
            if self.wake(open) {
                let event = Event::named("runtime.onInstalled", &json!([details]).to_string());
                self.send(Target::Background, event);
            }
        } else if self.is_persistent() {
            self.wake(open);
        }
    }

    fn is_persistent(&self) -> bool {
        let background = self.extension.background.as_ref();
        background.is_some_and(|background| background.persistent)
    }

    // Events

    /// Sends an event to everything that listens for it. `args` is a JSON array.
    pub fn fire(&mut self, name: &str, args: &str, open: Open) {
        for target in self.listeners(name, None, &Audience::Pages, open) {
            self.send(target, Event::named(name, args));
        }
    }

    /// Sanderling: like `fire`, but when `defer` is true and the background page is asleep, queues
    /// the event instead of spawning the background page during initial page load.
    pub fn fire_deferred(&mut self, name: &str, args: &str, defer: bool, open: Open) {
        if defer && self.defer_if_asleep(name, Event::named(name, args), false) {
            return;
        }
        self.fire(name, args, open);
    }

    /// Like `fire`, for content scripts too.
    pub fn fire_everywhere(&mut self, name: &str, args: &str, open: Open) {
        self.fire(name, args, open);
        let scripts: Vec<_> = self
            .documents
            .iter()
            .filter(|(_, document)| !document.is_page && document.events.contains(name))
            .map(|(id, _)| Target::Document(*id))
            .collect();
        for target in scripts {
            self.send(target, Event::named(name, args));
        }
    }

    /// Sends an event of `chrome.webRequest`. `details` is JSON.
    pub fn fire_request(
        &mut self,
        name: &str,
        details: &str,
        answer: Option<requests::Answer>,
        defer: bool,
        open: Open,
    ) {
        // Sanderling: never defer blocking requests (`answer.is_some()`), only passive observation.
        if answer.is_none() && defer {
            let quoted = json!(name);
            let json = format!(r#"{{"type":"event","name":{quoted},"args":[{details}]}}"#);
            let event = Event {
                kind: Kind::Named(name.to_owned()),
                json,
            };
            if self.defer_if_asleep(name, event, true) {
                return;
            }
        }
        let targets = self.listeners(name, None, &Audience::Pages, open);
        if targets.is_empty() {
            return;
        }
        let quoted = json!(name);
        let Some(answer) = answer else {
            let json = format!(r#"{{"type":"event","name":{quoted},"args":[{details}]}}"#);
            for target in targets {
                let kind = Kind::Named(name.to_owned());
                let json = json.clone();
                self.send(target, Event { kind, json });
            }
            return;
        };
        let id = self.ask(&targets, Asker::Network(answer));
        let json = format!(r#"{{"type":"request","id":{id},"name":{quoted},"details":{details}}}"#);
        for target in targets {
            let kind = Kind::Message(id, name.to_owned());
            let json = json.clone();
            self.send(target, Event { kind, json });
        }
    }

    /// Sanderling: if the background page is asleep, delivers `event` to any already-open
    /// extension pages and queues it for the background page without waking it. Returns `true`
    /// when deferral handled the event.
    fn defer_if_asleep(&mut self, name: &str, event: Event, is_request: bool) -> bool {
        if !matches!(self.background, Background::Asleep) {
            return false;
        }
        if !self.extension.may_call(name) {
            return true;
        }
        let pages: Vec<_> = self
            .documents
            .iter()
            .filter(|(_, document)| document.is_page && document.events.contains(name))
            .map(|(id, _)| Target::Document(*id))
            .collect();
        for target in pages {
            self.send(target, event.clone());
        }
        if self.extension.background.is_some() && self.background_events.contains(name) {
            let has_room = if is_request {
                self.deferred_requests < MAX_DEFERRED_REQUESTS
                    && self.deferred.len() < MAX_DEFERRED_EVENTS
            } else {
                self.deferred.len() < MAX_DEFERRED_EVENTS
            };
            if has_room {
                if is_request {
                    self.deferred_requests += 1;
                }
                self.deferred.push(event);
            }
        }
        true
    }

    /// Sanderling: wakes the background page (if asleep) to deliver passive events queued while
    /// startup wakeups were deferred.
    pub fn flush_deferred(&mut self, open: Open) {
        if self.deferred.is_empty() {
            return;
        }
        match &mut self.background {
            Background::Asleep => {
                if !self.wake(open) {
                    self.deferred.clear();
                    self.deferred_requests = 0;
                }
            }
            Background::Starting { waiting, .. } => {
                waiting.extend(std::mem::take(&mut self.deferred));
                self.deferred_requests = 0;
            }
            Background::Awake { document, .. } => {
                let document = *document;
                let events = std::mem::take(&mut self.deferred);
                self.deferred_requests = 0;
                for event in events {
                    self.send(Target::Document(document), event);
                }
            }
        }
    }

    /// The events of `chrome.webRequest` that something listens for, if they may have changed
    /// since this was last called.
    pub fn take_request_events(&mut self) -> Option<BTreeSet<String>> {
        if !std::mem::take(&mut self.request_events_changed) {
            return None;
        }
        // A background page that runs has said what it listens for.
        let sleeping = (!matches!(self.background, Background::Awake { .. }))
            .then_some(&self.background_events);
        let events = self
            .documents
            .values()
            .filter(|document| document.is_page)
            .flat_map(|document| &document.events)
            .chain(sleeping.into_iter().flatten())
            .filter(|name| name.starts_with(requests::PREFIX))
            .cloned()
            .collect();
        Some(events)
    }

    /// Has [`Session::take_request_events`] give them again.
    pub fn check_request_events(&mut self) {
        self.request_events_changed = true;
    }

    pub fn has_listeners(&self, name: &str) -> bool {
        self.background_events.contains(name)
            || self
                .documents
                .values()
                .any(|document| document.events.contains(name))
    }

    /// The pages that a service worker knows as its clients.
    pub fn clients(&self) -> Value {
        self.documents
            .values()
            .filter_map(|document| {
                let kind = if document.is_top_level {
                    "top-level"
                } else {
                    "nested"
                };
                Some(json!({
                    "id": document.client_id()?,
                    "url": document.url.as_str(),
                    "frameType": kind,
                }))
            })
            .collect()
    }

    pub fn client_id(&self, document: WorldDocumentId) -> Option<String> {
        let script = ScriptId {
            document,
            user_world: None,
        };
        let id = self.documents.get(&script)?.client_id()?;
        Some(id.to_owned())
    }

    /// Wakes the background page if it listens for this.
    fn listeners(
        &mut self,
        name: &str,
        except: Option<ScriptId>,
        audience: &Audience,
        open: Open,
    ) -> Vec<Target> {
        let mut targets = Vec::new();
        // They may have begun to listen before a permission was taken back.
        if !self.extension.may_call(name) {
            return targets;
        }
        if matches!(audience, Audience::Pages) {
            let wanted = self.background_events.contains(name);
            if matches!(self.background, Background::Starting { .. })
                || (wanted && matches!(self.background, Background::Asleep) && self.wake(open))
            {
                targets.push(Target::Background);
            }
        }
        // The background page gets what waits for it once all its scripts have run.
        let starting = match &self.background {
            Background::Starting { webview, .. } => Some(webview.id()),
            _ => None,
        };
        targets.extend(
            self.documents
                .iter()
                .filter(|(id, document)| {
                    Some(**id) != except
                        && Some(document.webview) != starting
                        && document.events.contains(name)
                        && audience.includes(**id, document)
                })
                .map(|(id, _)| Target::Document(*id)),
        );
        targets
    }

    fn send(&mut self, target: Target, event: Event) {
        match target {
            Target::Background => {
                if let Background::Starting { waiting, .. } = &mut self.background {
                    waiting.push(event);
                }
            }
            Target::Document(id) => {
                self.used(id);
                let Some(document) = self.documents.get_mut(&id) else {
                    return;
                };
                if document.waiting.len() < MAX_WAITING_EVENTS {
                    document.waiting.push(event.json);
                    document.deliver();
                } else {
                    self.forget(|document_id, _| document_id == id);
                }
            }
        }
    }

    pub fn listen(&mut self, place: Place<'_>, request: StringRequest) {
        let document = self.document(place);
        document.request = Some(request);
        document.deliver();
    }

    pub fn subscribe(&mut self, place: Place<'_>, event: String) {
        self.request_events_changed = true;
        if self.is_background(place.webview) && self.background_events.insert(event.clone()) {
            self.save("events", &self.background_events.clone());
        }
        self.document(place).events.insert(event);
    }

    pub fn unsubscribe(&mut self, place: Place<'_>, event: &str) {
        self.request_events_changed = true;
        if self.is_background(place.webview) && self.background_events.remove(event) {
            self.save("events", &self.background_events.clone());
        }
        if let Some(document) = self.documents.get_mut(&place.document) {
            document.events.remove(event);
        }
    }

    fn document(&mut self, place: Place<'_>) -> &mut Document {
        if place.is_top_level && !self.documents.contains_key(&place.document) {
            // The page that was in this tab before is gone. If the user goes back to it, its
            // script asks again.
            self.forget(|id, document| {
                document.webview == place.webview
                    && document.is_top_level
                    && id.document != place.document.document
            });
        }
        self.documents
            .entry(place.document)
            .or_insert_with(|| Document {
                webview: place.webview,
                is_top_level: place.is_top_level,
                is_page: place.is_page,
                has_access: place.has_access,
                url: place.url.clone(),
                site: place.site.clone(),
                events: HashSet::new(),
                request: None,
                waiting: Vec::new(),
            })
    }

    pub fn leave(&mut self, document: ScriptId) {
        self.forget(|id, _| id == document);
        if document.user_world.is_none() {
            self.locks.document_closed(document.document);
        }
    }

    pub fn document_closed(&mut self, document: WorldDocumentId) {
        self.forget(|id, _| id.document == document);
        self.locks.document_closed(document);
    }

    pub fn webview_closed(&mut self, webview: WebViewId) {
        self.forget(|_, document| document.webview == webview);
        self.locks.webview_closed(webview);
    }

    fn forget(&mut self, is_gone: impl Fn(ScriptId, &Document) -> bool) {
        let gone: Vec<_> = self
            .documents
            .iter()
            .filter(|(id, document)| is_gone(**id, document))
            .map(|(id, _)| *id)
            .collect();
        self.request_events_changed |= !gone.is_empty();
        for id in gone {
            self.documents.remove(&id);
            self.will_not_answer(Target::Document(id), CLOSED);
            for execution in self.executions.values_mut() {
                execution.waiting_for.remove(&id);
            }
            let ports: Vec<_> = self.ports.keys().cloned().collect();
            for port in ports {
                self.disconnect(&port, Target::Document(id), None);
            }
        }
        self.finish_executions();
    }

    /// The frames of a tab that have a script of this extension in them, as the details of
    /// `chrome.webNavigation`.
    pub fn frames(&self, webview: WebViewId) -> Vec<Value> {
        let mut seen = HashSet::new();
        self.documents
            .iter()
            .filter(|(id, document)| document.webview == webview && seen.insert(id.document))
            .map(|(id, document)| {
                json!({
                    "frameId": frame_id(id.document, document.is_top_level),
                    // Which other frame a frame is in is not known here.
                    "parentFrameId": if document.is_top_level { -1 } else { 0 },
                    "url": document.url,
                    "documentId": document_id(id.document),
                    "documentLifecycle": "active",
                    "frameType": if document.is_top_level { "outermost_frame" } else { "sub_frame" },
                    "errorOccurred": false,
                    "processId": -1,
                })
            })
            .collect()
    }

    // Scripts and styles for open pages

    /// `task` is for `api.js`.
    pub fn execute(
        &mut self,
        webview: WebViewId,
        target: &scripting::Target,
        mut task: Value,
        request: StringRequest,
    ) {
        let extension = &self.extension;
        let documents: Vec<_> = self
            .documents
            .iter()
            .filter(|(id, document)| {
                document.webview == webview
                    && !document.is_page
                    && id.user_world == target.user_world
                    && (document.has_access || extension.may_use(webview, &document.site))
                    && match (&target.frame_ids, &target.document_ids) {
                        (Some(ids), _) => {
                            ids.contains(&frame_id(id.document, document.is_top_level))
                        }
                        (None, Some(ids)) => ids.contains(&document_id(id.document)),
                        (None, None) => target.all_frames || document.is_top_level,
                    }
            })
            .map(|(id, _)| *id)
            .collect();
        if documents.is_empty() {
            return request.failure(
                "Cannot access contents of the page. Extension manifest must request permission \
                 to access the respective host."
                    .into(),
            );
        }
        self.last_message_id += 1;
        let id = self.last_message_id;
        task["type"] = json!("execute");
        task["id"] = json!(id);
        let json = task.to_string();
        let execution = Execution {
            waiting_for: documents.iter().copied().collect(),
            results: Vec::new(),
            has_results: task["action"] == "executeScript",
            request,
        };
        self.executions.insert(id, execution);
        for document in documents {
            let kind = Kind::Port;
            let json = json.clone();
            self.send(Target::Document(document), Event { kind, json });
        }
    }

    /// Whether the page of a tab has a script of the extension's that can run others.
    pub fn has_script_in(&self, webview: WebViewId, user_world: Option<usize>) -> bool {
        self.documents.iter().any(|(id, document)| {
            document.webview == webview
                && document.is_top_level
                && !document.is_page
                && id.user_world == user_world
        })
    }

    /// Sanderling: whether any frame (top-level or subframe) of `webview` already has a script for
    /// this world registered.
    fn has_any_script_in(&self, webview: WebViewId, user_world: Option<usize>) -> bool {
        self.documents.iter().any(|(id, document)| {
            document.webview == webview && !document.is_page && id.user_world == user_world
        })
    }

    /// Sanderling: whether every frame/document targeted by `target` already has a script world in
    /// `webview`. `all_frames: true` returns false because subframes may need lazy world creation.
    pub fn has_targets_in(&self, webview: WebViewId, target: &scripting::Target) -> bool {
        if target.all_frames {
            return false;
        }
        if let Some(frame_ids) = &target.frame_ids {
            return frame_ids.iter().all(|wanted| {
                self.documents.iter().any(|(id, document)| {
                    document.webview == webview
                        && !document.is_page
                        && id.user_world == target.user_world
                        && frame_id(id.document, document.is_top_level) == *wanted
                })
            });
        }
        if let Some(document_ids) = &target.document_ids {
            return document_ids.iter().all(|wanted| {
                self.documents.iter().any(|(id, document)| {
                    document.webview == webview
                        && !document.is_page
                        && id.user_world == target.user_world
                        && document_id(id.document) == *wanted
                })
            });
        }
        self.has_script_in(webview, target.user_world)
    }

    /// The number of a world for `chrome.userScripts`.
    pub fn user_world(&mut self, name: &str) -> usize {
        let known = self.user_worlds.iter().position(|known| known == name);
        known.unwrap_or_else(|| {
            self.user_worlds.push(name.to_owned());
            self.user_worlds.len() - 1
        })
    }

    /// Like `execute`, for a page that is only now getting a script which can do that.
    pub fn execute_soon(
        &mut self,
        webview: WebViewId,
        target: scripting::Target,
        task: Value,
        request: StringRequest,
    ) {
        let now = Instant::now();
        // Sanderling: if a frame already has this world (e.g. top frame ran a content script) and
        // we are lazily creating worlds in subframes via `now_in`, wait a brief window for
        // subframes to evaluate `api.js` and register via `listen`.
        let already_has_frame =
            !target.is_only_top() && self.has_any_script_in(webview, target.user_world);
        let (until, is_there) = if already_has_frame {
            (now + FRAMES_DELAY * 2, true)
        } else {
            (now + SCRIPT_LIMIT, false)
        };
        self.delayed.push(Delayed {
            webview,
            target,
            task,
            request,
            until,
            is_there,
        });
    }

    /// Returns when to call this again.
    fn execute_delayed(&mut self, now: Instant) -> Option<Instant> {
        for mut delayed in std::mem::take(&mut self.delayed) {
            if self.has_targets_in(delayed.webview, &delayed.target) {
                delayed.is_there = true;
                delayed.until = now;
            } else if !delayed.is_there
                && !delayed.target.is_only_top()
                && self.has_any_script_in(delayed.webview, delayed.target.user_world)
            {
                delayed.is_there = true;
                // The frames in the page can take a little longer.
                delayed.until = now + FRAMES_DELAY;
            }
            if delayed.until <= now {
                self.execute(
                    delayed.webview,
                    &delayed.target,
                    delayed.task,
                    delayed.request,
                );
            } else {
                self.delayed.push(delayed);
            }
        }
        self.delayed.iter().map(|delayed| delayed.until).min()
    }

    /// `result` is null if there is none.
    pub fn executed(&mut self, from: Place, id: u64, result: Value) {
        if let Some(execution) = self.executions.get_mut(&id)
            && execution.waiting_for.remove(&from.document)
        {
            let result = json!({
                "frameId": frame_id(from.document.document, from.is_top_level),
                "documentId": document_id(from.document.document),
                "result": result,
            });
            // The top frame's is always the first.
            let index = if from.is_top_level {
                0
            } else {
                execution.results.len()
            };
            execution.results.insert(index, result);
            self.finish_executions();
        }
    }

    fn finish_executions(&mut self) {
        for (_, execution) in self
            .executions
            .extract_if(|_, execution| execution.waiting_for.is_empty())
        {
            execution.request.success(if execution.has_results {
                json!({ "value": execution.results }).to_string()
            } else {
                "{}".into()
            });
        }
    }

    // Messages with one answer

    /// `message` and `sender` are JSON.
    pub fn send_message(
        &mut self,
        from: ScriptId,
        event: &str,
        audience: &Audience,
        message: &str,
        sender: &str,
        request: StringRequest,
        open: Open,
    ) {
        let targets = self.listeners(event, Some(from), audience, open);
        if targets.is_empty() {
            return request.success(error(NO_RECEIVER));
        }
        let id = self.ask(&targets, Asker::Script(request));
        let json = format!(
            r#"{{"type":"message","event":"{event}","id":{id},"message":{message},"sender":{sender}}}"#
        );
        for target in targets {
            let kind = Kind::Message(id, event.into());
            let json = json.clone();
            self.send(target, Event { kind, json });
        }
    }

    /// Returns the id for the answer.
    fn ask(&mut self, targets: &[Target], asker: Asker) -> u64 {
        self.last_message_id += 1;
        let pending = PendingResponse {
            waiting_for: targets.iter().copied().collect(),
            asker,
        };
        self.responses.insert(self.last_message_id, pending);
        self.last_message_id
    }

    /// The first answer counts. `response` is the JSON that the sender's script expects.
    pub fn reply(&mut self, from: ScriptId, id: u64, response: String) {
        let is_asked = self
            .responses
            .get(&id)
            .is_some_and(|pending| pending.waiting_for.contains(&Target::Document(from)));
        if is_asked && let Some(pending) = self.responses.remove(&id) {
            pending.asker.answer(response);
        }
    }

    /// A listener that does not answer.
    pub fn no_reply(&mut self, from: ScriptId, id: u64) {
        self.did_not_answer(Target::Document(from), id);
    }

    fn did_not_answer(&mut self, target: Target, id: u64) {
        let Some(pending) = self.responses.get_mut(&id) else {
            return;
        };
        if pending.waiting_for.remove(&target)
            && pending.waiting_for.is_empty()
            && let Some(pending) = self.responses.remove(&id)
        {
            pending.asker.answer("{}".into());
        }
    }

    fn will_not_answer(&mut self, target: Target, reason: &str) {
        let ids: Vec<_> = self
            .responses
            .iter_mut()
            .filter_map(|(id, pending)| {
                (pending.waiting_for.remove(&target) && pending.waiting_for.is_empty())
                    .then_some(*id)
            })
            .collect();
        for id in ids {
            if let Some(pending) = self.responses.remove(&id) {
                pending.asker.answer(error(reason));
            }
        }
    }

    // Ports

    pub fn connect(
        &mut self,
        from: Place,
        event: &str,
        port: String,
        name: &str,
        audience: &Audience,
        sender: &str,
        open: Open,
    ) -> Result<(), &'static str> {
        if self.ports.contains_key(&port) {
            return Err("There is a port with this id.");
        }
        let targets = self.listeners(event, Some(from.document), audience, open);
        if targets.is_empty() {
            return Err(NO_RECEIVER);
        }
        // The script has not asked for events yet, and there may be some for it before it does.
        self.document(from);
        let json = format!(
            r#"{{"type":"connect","event":"{event}","port":{},"name":{},"sender":{sender}}}"#,
            json!(port),
            json!(name)
        );
        self.ports.insert(
            port.clone(),
            Port {
                opener: from.document,
                others: targets.iter().copied().collect(),
            },
        );
        for target in targets {
            let kind = Kind::Connect(port.clone(), event.to_owned());
            let json = json.clone();
            self.send(target, Event { kind, json });
        }
        Ok(())
    }

    pub fn port_message(&mut self, from: ScriptId, id: &str, message: &str) {
        let Some(port) = self.ports.get(id) else {
            return;
        };
        let targets: Vec<_> = if port.opener == from {
            port.others.iter().copied().collect()
        } else if port.others.contains(&Target::Document(from)) {
            vec![Target::Document(port.opener)]
        } else {
            return;
        };
        let json = format!(
            r#"{{"type":"port_message","port":{},"message":{message}}}"#,
            json!(id)
        );
        for target in targets {
            let kind = Kind::Port;
            let json = json.clone();
            self.send(target, Event { kind, json });
        }
    }

    pub fn port_disconnect(&mut self, from: ScriptId, id: &str) {
        self.disconnect(id, Target::Document(from), None);
    }

    /// Takes one end off a port. The port is gone when only one end is left.
    fn disconnect(&mut self, id: &str, end: Target, reason: Option<&str>) {
        let Some(port) = self.ports.get_mut(id) else {
            return;
        };
        let targets: Vec<_> = if Target::Document(port.opener) == end {
            port.others.iter().copied().collect()
        } else if port.others.remove(&end) && port.others.is_empty() {
            vec![Target::Document(port.opener)]
        } else {
            return;
        };
        self.ports.remove(id);
        let json = json!({ "type": "port_disconnect", "port": id, "error": reason }).to_string();
        for target in targets {
            let kind = Kind::Port;
            let json = json.clone();
            self.send(target, Event { kind, json });
        }
    }

    // Programs on this computer

    /// Lets a page get events that it has not asked for yet.
    pub fn know(&mut self, place: Place<'_>) {
        self.document(place);
    }

    pub fn has_document(&self, id: ScriptId) -> bool {
        self.documents.contains_key(&id)
    }

    /// In bytes, of the events that wait for a page.
    pub fn unfetched(&self, id: ScriptId) -> usize {
        let document = self.documents.get(&id);
        document.map_or(0, |it| it.waiting.iter().map(String::len).sum())
    }

    pub fn set_companions(&mut self, pages: impl Iterator<Item = ScriptId>) {
        self.with_programs.clear();
        self.with_programs.extend(pages);
    }

    /// `message` is JSON.
    pub fn message_from_program(&mut self, page: ScriptId, port: &str, message: &str) {
        let port = json!(port);
        let json = format!(r#"{{"type":"port_message","port":{port},"message":{message}}}"#);
        let kind = Kind::Port;
        self.send(Target::Document(page), Event { kind, json });
    }

    pub fn program_ended(&mut self, page: ScriptId, port: &str, reason: &str) {
        let json = json!({ "type": "port_disconnect", "port": port, "error": reason }).to_string();
        let kind = Kind::Port;
        self.send(Target::Document(page), Event { kind, json });
    }

    // The background page

    pub fn is_background(&self, webview: WebViewId) -> bool {
        match &self.background {
            Background::Asleep => false,
            Background::Starting { webview: own, .. } | Background::Awake { webview: own, .. } => {
                own.id() == webview
            }
        }
    }

    /// Whether the background page is open.
    pub fn is_awake(&self) -> bool {
        !matches!(self.background, Background::Asleep)
    }

    /// Returns whether the background page is starting.
    fn wake(&mut self, open: Open) -> bool {
        if matches!(self.background, Background::Asleep)
            && let Some(webview) = open(&self.extension)
        {
            // Sanderling: prepend any passive events queued while startup wakeups were deferred so
            // the background page receives them in order when waking for any reason.
            let waiting = std::mem::take(&mut self.deferred);
            self.deferred_requests = 0;
            self.background = Background::Starting {
                webview,
                since: Instant::now(),
                waiting,
            };
        }
        matches!(self.background, Background::Starting { .. })
    }

    /// The background page's scripts have run, so it listens for all that it wants.
    pub fn ready(&mut self, place: Place<'_>) {
        if !self.is_background(place.webview) || !place.is_top_level {
            return;
        }
        let waiting = match std::mem::replace(&mut self.background, Background::Asleep) {
            Background::Starting {
                webview, waiting, ..
            } => {
                self.background = Background::Awake {
                    webview,
                    document: place.document,
                    last_used: Instant::now(),
                };
                waiting
            }
            other => {
                self.background = other;
                return;
            }
        };
        self.request_events_changed = true;
        if self.version.as_ref() != Some(&self.extension.version) {
            self.version = Some(self.extension.version.clone());
            self.save("version", &self.version.clone());
        }
        let events = self
            .documents
            .get(&place.document)
            .map(|document| document.events.clone())
            .unwrap_or_default();
        let target = Target::Document(place.document);
        for event in waiting {
            let is_wanted = match &event.kind {
                Kind::Named(name) => events.contains(name),
                Kind::Message(id, name) => {
                    let listens = events.contains(name);
                    if listens && let Some(pending) = self.responses.get_mut(id) {
                        pending.waiting_for.insert(target);
                    }
                    self.did_not_answer(Target::Background, *id);
                    listens
                }
                Kind::Connect(id, name) => {
                    let listens = events.contains(name);
                    if listens && let Some(port) = self.ports.get_mut(id) {
                        port.others.insert(target);
                    }
                    self.disconnect(id, Target::Background, Some(NO_RECEIVER));
                    listens
                }
                // Also if the port has ended by now, which this event may be about.
                Kind::Port => [CONNECT, USER_CONNECT]
                    .iter()
                    .any(|name| events.contains(*name)),
            };
            if is_wanted {
                self.send(target, event);
            }
        }
    }

    /// Closes the background page.
    pub fn sleep(&mut self) {
        self.deferred.clear();
        self.deferred_requests = 0;
        let (Background::Starting { webview, .. } | Background::Awake { webview, .. }) =
            std::mem::replace(&mut self.background, Background::Asleep)
        else {
            return;
        };
        self.request_events_changed = true;
        self.webview_closed(webview.id());
        self.will_not_answer(Target::Background, NO_RECEIVER);
        let ports: Vec<_> = self.ports.keys().cloned().collect();
        for port in ports {
            self.disconnect(&port, Target::Background, Some(NO_RECEIVER));
        }
    }

    /// Puts off the background page's sleep, if this is it.
    pub fn used(&mut self, id: ScriptId) {
        if let Background::Awake {
            document,
            last_used,
            ..
        } = &mut self.background
            && *document == id
        {
            *last_used = Instant::now();
        }
    }

    /// Does what is due, and returns when to call this again.
    pub fn tick(
        &mut self,
        now: Instant,
        idle_limit: Duration,
        defer_wakeups: bool,
        open: Open,
    ) -> Option<Instant> {
        let next_execution = self.execute_delayed(now);
        let deadline = match &self.background {
            Background::Asleep => None,
            Background::Starting { since, .. } => Some(*since + START_LIMIT),
            Background::Awake { .. } if self.is_persistent() => None,
            Background::Awake {
                document,
                last_used,
                ..
            } => {
                let is_asked = self
                    .responses
                    .values()
                    .any(|pending| pending.waiting_for.contains(&Target::Document(*document)));
                // As in Chrome, a program keeps the background page open.
                let is_busy = is_asked || self.with_programs.contains(document);
                (!is_busy).then_some(*last_used + idle_limit)
            }
        };
        let deadline = deadline.filter(|deadline| {
            let is_over = *deadline <= now;
            if is_over {
                self.sleep();
            }
            !is_over
        });

        let time = milliseconds();
        let due: Vec<_> = self
            .alarms
            .values()
            .filter(|alarm| alarm.scheduled_time <= time)
            .cloned()
            .collect();
        for alarm in &due {
            self.fire_deferred(
                "alarms.onAlarm",
                &json!([alarm]).to_string(),
                defer_wakeups,
                open,
            );
            match alarm.period_in_minutes {
                Some(minutes) => {
                    // Not once for each time that was missed.
                    let next = (alarm.scheduled_time + minutes * 60_000.0).max(time);
                    if let Some(alarm) = self.alarms.get_mut(&alarm.name) {
                        alarm.scheduled_time = next;
                    }
                }
                None => {
                    self.alarms.remove(&alarm.name);
                }
            }
        }
        if !due.is_empty() {
            self.save("alarms", &self.alarms.clone());
        }
        let next_alarm = self
            .alarms
            .values()
            .map(|alarm| alarm.scheduled_time)
            .min_by(f64::total_cmp)
            .map(|time_of_alarm| {
                // An alarm can be years away, which is too far for some clocks.
                let wait = (time_of_alarm - time).clamp(1.0, 86_400_000.0);
                now + Duration::from_secs_f64(wait / 1000.0)
            });
        let next = deadline.into_iter().chain(next_alarm);
        next.chain(next_execution).min()
    }

    // Alarms

    pub fn alarms(&self) -> &BTreeMap<String, Alarm> {
        &self.alarms
    }

    pub fn change_alarms<T>(
        &mut self,
        change: impl FnOnce(&mut BTreeMap<String, Alarm>) -> T,
    ) -> T {
        let result = change(&mut self.alarms);
        self.save("alarms", &self.alarms.clone());
        result
    }

    fn save(&mut self, key: &str, value: &impl Serialize) {
        let saved = serde_json::value::to_raw_value(value)
            .map_err(|error| error.to_string())
            .and_then(|value| {
                let items = Items::from([(key.to_owned(), value)]);
                let result = self.saved.set(items, false);
                result.map(drop).map_err(str::to_owned)
            });
        if let Err(error) = saved {
            eprintln!("sanderling: {}: {error}", self.extension.name);
        }
    }
}

impl Asker {
    fn answer(self, json: String) {
        match self {
            Self::Script(request) => request.success(json),
            // The request may have ended by now.
            Self::Network(answer) => drop(answer.send(json)),
        }
    }
}

impl Audience {
    fn includes(&self, id: ScriptId, document: &Document) -> bool {
        match self {
            Self::Pages => document.is_page,
            Self::Tab {
                webview,
                frame,
                document: wanted,
            } => {
                document.webview == *webview
                    && frame
                        .is_none_or(|frame| frame == frame_id(id.document, document.is_top_level))
                    && wanted
                        .as_ref()
                        .is_none_or(|wanted| *wanted == document_id(id.document))
            }
        }
    }
}

impl Document {
    fn deliver(&mut self) {
        if self.waiting.is_empty() {
            return;
        }
        if let Some(request) = self.request.take() {
            request.success(format!("[{}]", self.waiting.join(",")));
            self.waiting.clear();
        }
    }
}

impl Event {
    fn named(name: &str, args: &str) -> Self {
        Self {
            kind: Kind::Named(name.to_owned()),
            json: format!(r#"{{"type":"event","name":"{name}","args":{args}}}"#),
        }
    }
}

/// As Chrome shows it to extensions: 32 digits.
pub fn document_id(document: WorldDocumentId) -> String {
    format!("{:032X}", u64::from(document.0))
}

pub fn frame_id(document: WorldDocumentId, is_top_level: bool) -> u64 {
    if is_top_level {
        0
    } else {
        // Scripts expect it to fit in 31 bits.
        u64::from(document.0) % 0x7fff_fffe + 1
    }
}

/// Since 1970.
pub fn milliseconds() -> f64 {
    let time = SystemTime::now().duration_since(UNIX_EPOCH);
    time.map_or(0.0, |time| time.as_secs_f64() * 1000.0)
}

pub fn error(message: &str) -> String {
    json!({ "error": message }).to_string()
}

fn load<T: Default + for<'de> Deserialize<'de>>(items: &Items, key: &str) -> T {
    items
        .get(key)
        .map(Box::<RawValue>::as_ref)
        .and_then(|json| serde_json::from_str(json.get()).ok())
        .unwrap_or_default()
}
