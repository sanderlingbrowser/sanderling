//! Looks into pages for whoever asks: the developer tools, and programs that speak Chrome's
//! protocol. Methods, parameters and answers have the names and shapes of that protocol.
//!
//! What answers for the page is `page.js` and the scripts beside it. They run in an isolated world,
//! so the page can neither see nor falsify them. A tab gets them once somebody watches it, and
//! nobody else pays for them.

mod cookies;
pub mod debugger;
pub mod network;
pub mod performance;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::{Rc, Weak};
use std::sync::LazyLock;
use std::time::Instant;

use serde::Deserialize;
use serde_json::{Value, json};
use servo::user_contents::{UserScriptRunAt, UserScriptWorld};
use servo::{
    PipelineId, StringRequest, UserContentManager, UserScript, WebView, WebViewId, WorldDocumentId,
    WorldMessage,
};

/// The name of the scripts' world. No extension can have it, as theirs are 32 letters long.
pub const WORLD: &str = "inspector";

/// It begins with what [`Inspector::script`] puts in front.
const SCRIPT: &str = concat!(
    include_str!("page.js"),
    "\n",
    include_str!("dom.js"),
    "\n",
    include_str!("css.js"),
    "\n",
    include_str!("storage.js"),
    "\n",
    include_str!("performance.js"),
    "\n",
    include_str!("runtime.js"),
    "\n",
    include_str!("accessibility.js"),
    "\ninspector.start();\n})()",
);

/// Every document gets a range of this many node ids, so that an id says where it belongs. All of
/// them are exact in JavaScript.
const IDS_OF_DOCUMENT: u64 = 1 << 32;
const MOST_DOCUMENTS: u64 = 1 << 20;
/// A client that does not read its events loses the oldest.
const MOST_EVENTS: usize = 5000;
/// Of what one page may say at once. It is not to be trusted with the browser's memory.
const LONGEST_MESSAGE: usize = 64 * 1024 * 1024;

/// As in JSON-RPC, which Chrome's protocol follows.
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub code: i32,
    pub message: String,
}

impl Failure {
    pub fn new(message: impl Into<String>) -> Self {
        Self { code: -32000, message: message.into() }
    }

    pub fn unknown_method(method: &str) -> Self {
        Self { code: -32601, message: format!("'{method}' wasn't found") }
    }
}

pub type Answer = Result<Value, Failure>;
type Done = Box<dyn FnOnce(Answer)>;

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub tab: WebViewId,
    pub method: String,
    pub params: Value,
}

#[derive(Default)]
struct Feed {
    events: RefCell<VecDeque<Event>>,
}

/// Somebody who watches a tab. Dropping it ends that.
pub struct Client {
    tab: WebViewId,
    feed: Rc<Feed>,
}

impl Client {
    pub fn tab(&self) -> WebViewId {
        self.tab
    }

    pub fn take_events(&self) -> VecDeque<Event> {
        self.feed.events.take()
    }
}

/// From `page.js`.
#[derive(Deserialize)]
struct Message {
    id: Option<u64>,
    value: Option<Value>,
    error: Option<String>,
    event: Option<String>,
    #[serde(default)]
    params: Value,
    /// Whether the script does not wait for more with this message.
    #[serde(default, rename = "isLate")]
    is_late: bool,
    /// Whether the script has just started.
    #[serde(default, rename = "isFirst")]
    is_first: bool,
}

/// A page or a frame with the scripts in it.
struct Document {
    tab: WebViewId,
    number: u64,
    is_top_level: bool,
    url: String,
    /// Which frame it is, as `__sanderlingFrame` says, and the one around it.
    frame: Option<String>,
    parent: Option<String>,
    /// Whether the programs that drive this tab have heard of the frame.
    is_announced: bool,
    name: String,
    /// The number that its script has for itself.
    token: u64,
    /// The request that it came with, or something else that no other document has.
    loader: String,
    /// The worlds in it that scripts can run in, as `Runtime` describes them.
    contexts: Vec<Value>,
    /// How far it has loaded, with the names of `Page.lifecycleEvent`, and when.
    stages: Vec<(String, f64)>,
    /// Answering this gives the script something to do.
    waiting: Option<StringRequest>,
    calls: VecDeque<String>,
    running: HashMap<u64, Done>,
}

impl Document {
    /// As `Page` describes it.
    fn description(&self) -> Value {
        let (url, fragment) = match self.url.split_once('#') {
            Some((url, fragment)) => (url, Some(format!("#{fragment}"))),
            None => (self.url.as_str(), None),
        };
        let mut frame = json!({
            "id": self.frame,
            "loaderId": self.loader,
            "name": self.name,
            "url": url,
            "domainAndRegistry": "",
            "securityOrigin": origin_of(&self.url).unwrap_or_default(),
            "mimeType": "text/html",
        });
        if let Some(fragment) = fragment {
            frame["urlFragment"] = fragment.into();
        }
        if !self.is_top_level {
            frame["parentId"] = json!(self.parent);
        }
        frame
    }

    fn stage(&self, name: &str, time: f64) -> Value {
        json!({ "frameId": self.frame, "loaderId": self.loader, "name": name, "timestamp": time })
    }

    fn go_on(&mut self) {
        if !self.calls.is_empty()
            && let Some(waiting) = self.waiting.take()
            && let Some(call) = self.calls.pop_front()
        {
            waiting.success(call);
        }
    }
}

/// A call for the top document of a tab whose scripts have not started yet.
struct Early {
    tab: WebViewId,
    method: String,
    params: Value,
    done: Done,
}

pub struct Inspector {
    content: Rc<UserContentManager>,
    clients: RefCell<HashMap<WebViewId, Vec<Weak<Feed>>>>,
    documents: RefCell<HashMap<WorldDocumentId, Document>>,
    early: RefCell<Vec<Early>>,
    /// The scripts for the pages and frames that are still to come.
    later: RefCell<Option<Rc<UserScript>>>,
    last_call: Cell<u64>,
    last_document: Cell<u64>,
    /// What the names of all frames start with.
    frames_start: String,
    /// What new documents start with, for `inspector.prepare` in `runtime.js`.
    preparation: RefCell<Option<(Value, Rc<UserScript>)>>,
    pub network: network::Network,
    pub debugger: debugger::Debugger,
    /// Set when there may be something to read.
    pub is_changed: Cell<bool>,
}

impl Inspector {
    pub fn new(content: Rc<UserContentManager>) -> Self {
        Self::named(content, String::new())
    }

    /// One whose frames have names that start with this, so that no other browser has them.
    pub fn named(content: Rc<UserContentManager>, frames_start: String) -> Self {
        Self {
            content,
            clients: RefCell::default(),
            documents: RefCell::default(),
            early: RefCell::default(),
            later: RefCell::default(),
            last_call: Cell::default(),
            last_document: Cell::default(),
            preparation: RefCell::default(),
            network: network::Network::named(frames_start.clone()),
            frames_start,
            debugger: Default::default(),
            is_changed: Cell::default(),
        }
    }

    // Watching

    pub fn watch(&self, page: &WebView) -> Client {
        let feed = Rc::<Feed>::default();
        let is_first = !self.is_watched(page.id());
        self.clients
            .borrow_mut()
            .entry(page.id())
            .or_default()
            .push(Rc::downgrade(&feed));
        if is_first {
            self.add_scripts(page.id());
        }
        Client { tab: page.id(), feed }
    }

    pub fn is_watched(&self, tab: WebViewId) -> bool {
        let mut clients = self.clients.borrow_mut();
        let Some(feeds) = clients.get_mut(&tab) else {
            return false;
        };
        feeds.retain(|feed| feed.strong_count() > 0);
        if feeds.is_empty() {
            clients.remove(&tab);
            return false;
        }
        true
    }

    /// Running them again in a document does nothing. Those for later pages and frames run in all
    /// tabs while somebody watches one, and stop at once where nobody does.
    fn add_scripts(&self, tab: WebViewId) {
        let world = UserScriptWorld {
            name: WORLD.into(),
            prelude: Default::default(),
            in_page: false,
        };
        let start = json!(self.frames_start);
        let source = format!("(() => {{\nconst FRAMES = {start};\n{SCRIPT}");
        let script = || UserScript::new(source.clone(), None).in_world(world.clone());
        self.content.add_script(Rc::new(script().now_in(tab)));
        self.later.borrow_mut().get_or_insert_with(|| {
            let later = Rc::new(script().with_run_at(UserScriptRunAt::DocumentStart));
            self.content.add_script(later.clone());
            later
        });
    }

    /// What every document of the tabs starts with, before its own scripts: other scripts, and names
    /// that scripts can call. From then on, `Runtime` and `Page` tell about the documents.
    ///
    /// Only for tabs whose documents all want the same, and only while somebody watches.
    pub fn prepare(&self, config: Value) {
        let world = UserScriptWorld {
            name: WORLD.into(),
            prelude: Default::default(),
            in_page: false,
        };
        let source = format!("inspector.prepare({config})");
        let script = UserScript::new(source, None).in_world(world);
        let script = Rc::new(script.with_run_at(UserScriptRunAt::DocumentStart));
        self.content.add_script(script.clone());
        if let Some((_, before)) = self.preparation.replace(Some((config, script))) {
            self.content.remove_script(before);
        }
    }

    /// Takes the scripts out when nobody watches anything any more. Call this now and then.
    pub fn tidy_up(&self) {
        self.network.keep(|tab| self.is_watched(tab));
        let documents: Vec<_> = self.documents.borrow().values().map(|it| it.tab).collect();
        for tab in documents.into_iter().filter(|tab| !self.is_watched(*tab)) {
            self.forget(|_, document| document.tab == tab);
        }
        if self.later.borrow().is_none() {
            return;
        }
        let tabs: Vec<_> = self.clients.borrow().keys().copied().collect();
        if tabs.into_iter().filter(|tab| self.is_watched(*tab)).count() > 0 {
            return;
        }
        if let Some(later) = self.later.take() {
            self.content.remove_script(later);
        }
        if let Some((_, script)) = self.preparation.take() {
            self.content.remove_script(script);
        }
        self.forget(|_, _| true);
    }

    pub fn tab_closed(&self, tab: WebViewId) {
        self.clients.borrow_mut().remove(&tab);
        self.network.stop(tab);
        self.debugger.stop(tab);
        self.forget(|_, document| document.tab == tab);
        let (gone, early) = (self.early.take().into_iter()).partition(|early| early.tab == tab);
        self.early.replace(early);
        let gone: Vec<Early> = gone;
        for early in gone {
            (early.done)(Err(page_is_gone()));
        }
    }

    pub fn emit(&self, tab: WebViewId, method: &str, params: Value) {
        if !self.is_watched(tab) {
            return;
        }
        for feed in self.clients.borrow().get(&tab).into_iter().flatten() {
            let Some(feed) = feed.upgrade() else { continue };
            let mut events = feed.events.borrow_mut();
            if events.len() >= MOST_EVENTS {
                events.pop_front();
            }
            events.push_back(Event { tab, method: method.into(), params: params.clone() });
        }
        self.is_changed.set(true);
    }

    /// Tells one client alone.
    pub fn emit_to(&self, client: &Client, method: &str, params: Value) {
        let event = Event { tab: client.tab, method: method.into(), params };
        client.feed.events.borrow_mut().push_back(event);
    }

    /// Passes on what the network has said. Call this after its waker has woken the event loop. It
    /// costs next to nothing if there is no news.
    pub fn hear_network(&self) {
        let frame_of = |id| self.documents.borrow().get(&id)?.frame.clone();
        self.network.drain(frame_of, |tab, method, params| self.emit(tab, method, params));
    }

    /// Passes on what scripts that stand still have said. Call this in each turn of the event loop:
    /// it also lets them go on once nobody watches the tab any more.
    pub fn hear_debugger(&self) {
        self.debugger.keep(|tab| self.is_watched(tab));
        self.debugger.drain(|tab, method, params| self.emit(tab, method, params));
    }

    fn clients_of(&self, tab: WebViewId) -> usize {
        let clients = self.clients.borrow();
        let feeds = clients.get(&tab).into_iter().flatten();
        feeds.filter(|feed| feed.strong_count() > 0).count()
    }

    // Asking

    /// Asks the document that the parameters name by `nodeId` or `frameId`, or else the page. `done`
    /// is always called, mostly later.
    pub fn call(
        &self,
        tab: WebViewId,
        method: &str,
        params: Value,
        done: impl FnOnce(Answer) + 'static,
    ) {
        let done = performance::shaped(method, Box::new(done));
        if !self.is_watched(tab) {
            return done(Err(Failure::new("Nobody watches this tab")));
        }
        if network::Network::answers(method) {
            // The others still want to know.
            if method == "Network.disable" && self.clients_of(tab) > 1 {
                return done(Ok(json!({})));
            }
            return self.network.call(tab, method, &params, done);
        }
        if debugger::Debugger::answers(method, &params) {
            return self.debugger.call(tab, method, &params, done);
        }
        if cookies::answers(method) {
            let pages: Vec<_> = self.frames(tab).into_iter().map(|(_, url)| url).collect();
            return done(cookies::call(method, params, &pages));
        }
        let id = match self.document_for(tab, &params) {
            Ok(Some(id)) => id,
            Ok(None) => {
                return self.early.borrow_mut().push(Early {
                    tab,
                    method: method.into(),
                    params,
                    done,
                });
            }
            Err(failure) => return done(Err(failure)),
        };
        self.send(id, method, params, done);
    }

    fn document_for(
        &self,
        tab: WebViewId,
        params: &Value,
    ) -> Result<Option<WorldDocumentId>, Failure> {
        let documents = self.documents.borrow();
        let find = |is_meant: &dyn Fn(&Document) -> bool| {
            let mut found = documents.iter().filter(|(_, it)| it.tab == tab && is_meant(it));
            found.next().map(|(id, _)| *id)
        };
        if let Some(node) = params.get("nodeId").or(params.get("backendNodeId")) {
            let number = node.as_u64().unwrap_or_default() / IDS_OF_DOCUMENT;
            return match find(&|document| document.number == number) {
                Some(id) => Ok(Some(id)),
                None => Err(Failure::new("Could not find node with given id")),
            };
        }
        // See `contextOf` in `runtime.js`.
        let object = params.get("objectId").map(|id| {
            id.as_str().and_then(|id| id.split_once('.')?.0.parse::<u64>().ok())
        });
        let context = params.get("contextId").or(params.get("executionContextId"));
        if let Some(context) = object.or_else(|| context.map(Value::as_u64)) {
            let token = context.unwrap_or_default() / 1000;
            return match find(&|document| document.token == token) {
                Some(id) => Ok(Some(id)),
                None => Err(Failure::new("Cannot find context with specified id")),
            };
        }
        if let Some(frame) = params.get("frameId").and_then(Value::as_str) {
            return match find(&|document| document.frame.as_deref() == Some(frame)) {
                Some(id) => Ok(Some(id)),
                None => Err(Failure::new("Frame with the given id was not found.")),
            };
        }
        // The page's script says so if there is none with this origin.
        if let Some(origin) = origin_in(params) {
            let is_of = |it: &Document| origin_of(&it.url).as_deref() == Some(origin);
            let found = find(&|it| it.is_top_level && is_of(it)).or_else(|| find(&is_of));
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(find(&|document| document.is_top_level))
    }

    fn send(&self, id: WorldDocumentId, method: &str, params: Value, done: Done) {
        let call = self.last_call.get() + 1;
        self.last_call.set(call);
        let mut documents = self.documents.borrow_mut();
        let Some(document) = documents.get_mut(&id) else {
            drop(documents);
            return done(Err(page_is_gone()));
        };
        document.running.insert(call, done);
        let text = json!({ "id": call, "method": method, "params": params }).to_string();
        document.calls.push_back(text);
        document.go_on();
    }

    /// The frames of a tab that can be asked: their ids and addresses, the page itself first.
    pub fn frames(&self, tab: WebViewId) -> Vec<(Option<String>, String)> {
        let documents = self.documents.borrow();
        let mut found: Vec<_> = documents.values().filter(|it| it.tab == tab).collect();
        found.sort_by_key(|it| (!it.is_top_level, it.number));
        found.iter().map(|it| (it.frame.clone(), it.url.clone())).collect()
    }

    /// The page and its frames, as `Page.getFrameTree` has them.
    pub fn frame_tree(&self, tab: WebViewId) -> Option<Value> {
        fn tree(document: &Document, all: &[&Document]) -> Value {
            let mut answer = json!({ "frame": document.description() });
            let inside: Vec<_> = (all.iter())
                .filter(|it| !it.is_top_level && it.parent == document.frame)
                .filter(|it| it.number != document.number && it.parent != it.frame)
                .map(|it| tree(it, all))
                .collect();
            if !inside.is_empty() {
                answer["childFrames"] = inside.into();
            }
            answer
        }
        let documents = self.documents.borrow();
        let mut all: Vec<_> = documents.values().filter(|it| it.tab == tab).collect();
        all.sort_by_key(|it| it.number);
        // Two for the same frame are there while one takes the place of the other.
        let mut last = Vec::new();
        for (index, it) in all.iter().enumerate() {
            if !all[index + 1..].iter().any(|later| later.frame == it.frame) {
                last.push(*it);
            }
        }
        let top = last.iter().find(|it| it.is_top_level)?;
        Some(tree(top, &last))
    }

    /// The frame around another.
    pub fn parent_of(&self, tab: WebViewId, frame: &str) -> Option<String> {
        let documents = self.documents.borrow();
        let is_meant = |it: &&Document| it.tab == tab && it.frame.as_deref() == Some(frame);
        documents.values().find(is_meant)?.parent.clone()
    }

    /// The frame of what the parameters are about, or that of the page.
    pub fn frame_for(&self, tab: WebViewId, params: &Value) -> Option<String> {
        let id = self.document_for(tab, params).ok()??;
        self.documents.borrow().get(&id)?.frame.clone()
    }

    /// The addresses of a frame and of all around it. None if there is no such frame.
    pub fn addresses_around(&self, tab: WebViewId, frame: &str) -> Option<Vec<String>> {
        let documents = self.documents.borrow();
        let (mut found, mut names) = (Vec::new(), vec![frame.to_owned()]);
        let mut next = 0;
        // Two documents for the same frame are there while one takes the place of the other.
        while let Some(name) = names.get(next).cloned() {
            next += 1;
            for it in documents.values().filter(|it| it.tab == tab) {
                if it.frame.as_ref() == Some(&name) {
                    found.push(it.url.clone());
                    let around = it.parent.clone().filter(|parent| !names.contains(parent));
                    names.extend(around);
                }
            }
        }
        (!found.is_empty()).then_some(found)
    }

    /// The same for the document that [`Self::call`] would ask, or that an event is about.
    pub fn addresses_for(&self, tab: WebViewId, params: &Value) -> Option<Vec<String>> {
        let id = self.document_for(tab, params).ok()??;
        let (url, frame) = {
            let documents = self.documents.borrow();
            let document = documents.get(&id)?;
            (document.url.clone(), document.frame.clone())
        };
        let mut found = vec![url];
        found.extend(frame.and_then(|frame| self.addresses_around(tab, &frame)).unwrap_or_default());
        Some(found)
    }

    /// The frame that a document is in.
    pub fn frame_of(&self, document: PipelineId) -> Option<String> {
        self.documents.borrow().get(&WorldDocumentId(document))?.frame.clone()
    }

    /// The worlds that scripts can run in, for `Runtime.executionContextCreated`.
    pub fn contexts(&self, tab: WebViewId) -> Vec<Value> {
        let documents = self.documents.borrow();
        let mut found: Vec<_> = documents.values().filter(|it| it.tab == tab).collect();
        found.sort_by_key(|it| (!it.is_top_level, it.number));
        found.iter().flat_map(|it| it.contexts.iter().cloned()).collect()
    }

    /// The page's own world.
    pub fn main_context(&self, tab: WebViewId) -> Option<u64> {
        let documents = self.documents.borrow();
        let page = documents.values().find(|it| it.tab == tab && it.is_top_level)?;
        page.contexts.first()?["id"].as_u64()
    }

    /// What `Page.lifecycleEvent` has said of the documents that are there.
    pub fn stages(&self, tab: WebViewId) -> Vec<Value> {
        let documents = self.documents.borrow();
        let found = documents.values().filter(|it| it.tab == tab);
        found.flat_map(|it| it.stages.iter().map(|(name, time)| it.stage(name, *time))).collect()
    }

    // What the pages say

    /// Call this from `WebViewDelegate::handle_world_message` for messages from [`WORLD`].
    pub fn handle(&self, page: &WebView, message: WorldMessage, request: StringRequest) {
        let tab = page.id();
        if message.body.len() > LONGEST_MESSAGE {
            return request.failure("too long".into());
        }
        let Ok(content) = serde_json::from_str::<Message>(&message.body) else {
            return request.failure("not understood".into());
        };
        if !self.is_watched(tab) {
            // Not answering would keep the script for as long as the page is there.
            self.document_closed(message.document);
            return request.failure("nobody watches any more".into());
        }
        if content.is_first {
            self.start_document(tab, &message, content.params.clone());
        }
        let mut documents = self.documents.borrow_mut();
        let Some(document) = documents.get_mut(&message.document).filter(|it| it.tab == tab) else {
            // The page has been left.
            return request.failure("gone".into());
        };
        let done = content.id.and_then(|id| document.running.remove(&id));
        if content.is_late {
            request.success(String::new());
        } else {
            document.waiting = Some(request);
            document.go_on();
        }
        drop(documents);
        if let Some(done) = done {
            self.is_changed.set(true);
            done(match content.error {
                Some(error) => Err(Failure::new(error)),
                None => Ok(content.value.unwrap_or_default()),
            });
        }
        if let Some(event) = content.event {
            let params = self.note(message.document, &event, content.params);
            self.emit(tab, &event, params);
        }
    }

    /// Keeps what somebody may ask for later, and adds what the script does not know.
    fn note(&self, id: WorldDocumentId, event: &str, params: Value) -> Value {
        let mut documents = self.documents.borrow_mut();
        let Some(document) = documents.get_mut(&id) else {
            return params;
        };
        match event {
            "Runtime.executionContextCreated" => document.contexts.push(params["context"].clone()),
            "Page.navigatedWithinDocument" => {
                if let Some(url) = params["url"].as_str() {
                    document.url = url.to_owned();
                }
            }
            "Page.lifecycleEvent" => {
                let name = params["name"].as_str().unwrap_or_default().to_owned();
                let time = since_start();
                if document.stages.len() > 20 {
                    document.stages.drain(1..10);
                }
                document.stages.push((name.clone(), time));
                return document.stage(&name, time);
            }
            _ => {}
        }
        params
    }

    fn start_document(&self, tab: WebViewId, message: &WorldMessage, params: Value) {
        let id = message.document;
        // A tab that starts empty is the same document for the page that follows. A new page takes
        // the place of all that was in the tab. The first one does not: its frames may have been
        // quicker to start.
        let is_known = |it: &Document| it.tab == tab && it.is_top_level;
        let is_next = message.is_top_level && self.documents.borrow().values().any(is_known);
        self.forget(|other, document| document.tab == tab && (*other == id || is_next));
        let number = self.last_document.get() % (MOST_DOCUMENTS - 1) + 1;
        self.last_document.set(number);
        let text = |name: &str| params.get(name).and_then(Value::as_str).map(str::to_owned);
        let frame = text("frameId");
        let token = params.get("token").and_then(Value::as_u64).unwrap_or_default();
        let loader = net::inspector::loader_of(id.0);
        // What was in this frame before has not said yet that it is gone.
        let mut left = Vec::new();
        let mut is_known = false;
        for other in self.documents.borrow_mut().values_mut() {
            if other.tab == tab && other.frame == frame {
                is_known |= other.is_announced;
                left.append(&mut other.contexts);
            }
        }
        self.tell_of_left(tab, left);
        let parent = text("parentId");
        // A frame can be gone from its page before this message of it arrives. Playwright takes a
        // frame whose parent it does not know for the main one, and loses the page with it.
        let is_announced = message.is_top_level || is_known || {
            let documents = self.documents.borrow();
            let mut here = documents.values().filter(|it| it.tab == tab).peekable();
            parent.is_some() && (here.peek().is_none() || here.any(|it| it.frame == parent))
        };
        let mut document = Document {
            tab,
            number,
            is_top_level: message.is_top_level,
            url: message.url.to_string(),
            frame: frame.clone(),
            parent,
            is_announced,
            name: text("name").unwrap_or_default(),
            token,
            loader: loader.map_or_else(|| format!("document-{token}"), |loader| loader.to_string()),
            contexts: Vec::new(),
            stages: Vec::new(),
            waiting: None,
            calls: VecDeque::new(),
            running: HashMap::new(),
        };
        let first_id = number * IDS_OF_DOCUMENT;
        document.calls.push_back(json!({ "firstId": first_id }).to_string());
        let is_prepared = self.preparation.borrow().is_some();
        if let Some((config, _)) = &*self.preparation.borrow() {
            // Those that were there before the script for it have not run it.
            let call = json!({ "id": 0, "method": "Runtime.prepare", "params": config });
            document.calls.push_back(call.to_string());
        }
        let description = document.description();
        self.documents.borrow_mut().insert(id, document);
        if is_prepared && is_announced {
            if !message.is_top_level && !is_known {
                let params = json!({ "frameId": frame, "parentFrameId": description["parentId"] });
                self.emit(tab, "Page.frameAttached", params);
            }
            let params = json!({ "frame": description, "type": "Navigation" });
            self.emit(tab, "Page.frameNavigated", params);
        }
        if message.is_top_level {
            let (due, early): (Vec<_>, Vec<_>) =
                (self.early.take().into_iter()).partition(|early| early.tab == tab);
            self.early.replace(early);
            for call in due {
                self.send(id, &call.method, call.params, call.done);
            }
            self.emit(tab, "DOM.documentUpdated", json!({}));
        } else if !is_prepared && is_announced {
            let params = json!({ "frame": { "id": frame, "url": message.url.as_str() } });
            self.emit(tab, "Page.frameNavigated", params);
        }
    }

    pub fn document_closed(&self, id: WorldDocumentId) {
        self.forget(|other, _| *other == id);
    }

    fn tell_of_left(&self, tab: WebViewId, contexts: Vec<Value>) {
        for context in contexts {
            let params = json!({
                "executionContextId": context["id"], "executionContextUniqueId": context["uniqueId"],
            });
            self.emit(tab, "Runtime.executionContextDestroyed", params);
        }
    }

    fn forget(&self, is_gone: impl Fn(&WorldDocumentId, &Document) -> bool) {
        let gone: Vec<_> = (self.documents.borrow_mut())
            .extract_if(|id, document| is_gone(id, document))
            .collect();
        for (_, mut document) in gone {
            if let Some(waiting) = document.waiting.take() {
                waiting.failure("gone".into());
            }
            for (_, done) in document.running.drain() {
                done(Err(page_is_gone()));
            }
            self.tell_of_left(document.tab, std::mem::take(&mut document.contexts));
            let is_replaced = (self.documents.borrow().values())
                .any(|other| other.tab == document.tab && other.frame == document.frame);
            if document.is_announced && !document.is_top_level && !is_replaced {
                let params = json!({ "frameId": document.frame, "reason": "remove" });
                self.emit(document.tab, "Page.frameDetached", params);
            }
        }
    }
}

/// Methods for the cookies of this whole process, for which no page is needed.
pub fn cookies(method: &str, params: Value) -> Answer {
    cookies::call(method, params, &[])
}

/// The origin that a method for storage names. A storage key is the origin with a slash.
fn origin_in(params: &Value) -> Option<&str> {
    let params = params.get("storageId").unwrap_or(params);
    let named = params.get("securityOrigin").or(params.get("storageKey"))?;
    Some(named.as_str()?.trim_end_matches('/'))
}

fn origin_of(address: &str) -> Option<String> {
    Some(url::Url::parse(address).ok()?.origin().ascii_serialization())
}

/// Seconds since some moment, for times in events.
fn since_start() -> f64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_secs_f64()
}

fn page_is_gone() -> Failure {
    Failure::new("The page is gone")
}
