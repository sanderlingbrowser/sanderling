//! The browser that `sanderling --remote-debugging-port` starts for each context: what answers
//! Chrome's protocol for its tabs. What is about tabs as a whole is answered by `protocol.rs`, in
//! the process that programs connect to.
//!
//! Each line that comes in is a call with a number, and each line that goes out an answer or an
//! event. A session is one program's view of one tab. The names of the methods that begin with
//! `Sanderling` are ours, and only the other process can use them.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::error::Error;
use std::io::{BufRead, BufReader, Cursor, Write};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use embedder_traits::capture::{CaptureKind, CaptureWish};
use euclid::{Point2D, Rect, Scale, Size2D};
use net::request_filter::{set_request_filter, set_watched_stages};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use servo::{
    CaptureDevicesRequest, CaptureRequest, GenericCallback,
    Servo, BrowsingContextId, Code, ConsoleLogLevel, CreateNewWebViewRequest, DeviceIntPoint,
    DeviceIntRect, DeviceIntSize, EmbedderControl, Epoch, EventLoopWaker, GenericReceiver, ImeEvent, InputEvent,
    InputEventId, InputEventResult, Key, KeyState, KeyboardEvent, Location, Modifiers,
    MouseButton, MouseButtonAction, MouseButtonEvent, MouseMoveEvent, NavigationRequest,
    PipelineId, RenderingContext, ScreenGeometry, SimpleDialog, StringRequest, Theme, TouchEvent,
    TouchEventType, TouchId, TouchPointerType, UrlRequest, UserContentManager,
    WebDriverCommandMsg, WebDriverScriptCommand, WebView, WebViewBuilder, WebViewDelegate,
    WebViewId, WheelDelta, WheelEvent, WheelMode, WorldDocumentId, WorldMessage,
};
use servo_url::ImmutableOrigin;
use url::Url;
use winit::dpi::{LogicalSize, PhysicalSize};

use super::Options;
use super::routes::{self, Paused, Routes};
use crate::agent::{Clipboard, Front, Machine, REQUEST_STAGES, Rules, Shown, Start, take_output};
use crate::capture::{self, Captures};
use crate::inspect::{self, Answer, Client, Failure, Inspector};

/// A page could go on for ever.
const MOST_TABS: usize = 100;
const HIDDEN_SCREEN: (i32, i32) = (1920, 1080);
const CLOSING_LIMIT: Duration = Duration::from_secs(4);
/// How long a click waits until what the page has changed is drawn.
const DRAWING_LIMIT: Duration = Duration::from_secs(1);
/// How often is looked whether it is, and whether the network is quiet.
const SHORT: Duration = Duration::from_millis(1);
const QUIET: Duration = Duration::from_millis(500);
/// The longest side of a picture, in pixels of the screen.
const LARGEST_PICTURE: f64 = 16_384.;
/// Of one file that a program chooses for a page.
const LARGEST_FILE: u64 = 256 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
pub(super) struct Call {
    pub id: u64,
    #[serde(default)]
    pub session: Option<String>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// What a browser says: an answer if it has a number, or else an event.
#[derive(Deserialize, Serialize)]
pub(super) struct Line {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// Of an answer or of an event.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<(i32, String)>,
}

pub fn run_tabs(options: Options) -> Result<(), Box<dyn Error>> {
    let output = take_output()?;
    let mut lines = BufReader::new(std::io::stdin()).lines();
    // What all names of this browser's frames start with.
    let name = lines.next().ok_or("this option is only for the driver")??;
    let front = Front::open(options.show, options.left_monitor)?;
    let waker = front.waker();
    let machine = Start {
        front,
        allow_ads: true,
        rules: Rules { allows_files: options.allow_files, may_lead_back: true },
        skips_animations: false,
        ignores_certificates: options.ignore_certificates,
        // A page that comes back is loaded again, and so says all that programs wait for.
        kept_pages: 0,
    }
    .run()?;
    let is_over = Arc::new(AtomicBool::new(false));
    let (sender, paused) = std::sync::mpsc::channel();
    let routes = Arc::new(Routes::new(machine.requests.clone(), sender, waker.clone_box()));
    set_request_filter(Some(routes.clone()));
    set_watched_stages(REQUEST_STAGES.into_iter().chain(routes::STAGES));
    let (sender, calls) = crossbeam_channel::unbounded();
    {
        let (is_over, waker) = (is_over.clone(), waker.clone());
        std::thread::Builder::new().name("Calls".into()).spawn(move || {
            for line in lines.map_while(Result::ok) {
                if let Ok(call) = serde_json::from_str::<Call>(&line) {
                    let _ = sender.send(call);
                    waker.wake();
                }
            }
            is_over.store(true, Ordering::Relaxed);
            waker.wake();
            std::thread::sleep(CLOSING_LIMIT);
            std::process::exit(0);
        })?;
    }
    let tabs = Rc::new(Tabs {
        name,
        scale: Cell::new(machine.scale),
        size: Cell::new(None),
        routes,
        paused,
        machine,
        clipboard: Rc::default(),
        allows_files: options.allow_files,
        output: RefCell::new(Box::new(output)),
        open: RefCell::default(),
        leaving: RefCell::default(),
        selected: Cell::default(),
        sessions: RefCell::default(),
        inputs: RefCell::default(),
        waiting: RefCell::default(),
        is_frame_ready: Cell::default(),
        is_broken: Cell::default(),
        last_script: Cell::default(),
        fingers: RefCell::default(),
        later: RefCell::default(),
    });
    let is_working = tabs.machine.is_working.clone();
    while !is_over.load(Ordering::Relaxed) && !tabs.is_broken.get() {
        let is_closed = tabs.machine.turn(tabs.pause(), &*tabs);
        while let Ok(call) = calls.try_recv() {
            tabs.take(call);
        }
        tabs.go_on();
        tabs.pass_on();
        is_working.store(!tabs.waiting.borrow().is_empty(), Ordering::Relaxed);
        // Not while Servo is in the middle of something.
        let leaving = tabs.leaving.take();
        drop(leaving);
        tabs.machine.draw(&*tabs);
        if is_closed {
            break;
        }
    }
    let open = tabs.open.take();
    drop(open);
    tabs.machine.proxy_script.take();
    Ok(())
}

/// Who waits for an answer.
#[derive(Clone, Debug)]
struct Asker {
    id: u64,
    session: Option<String>,
}

struct Session {
    tab: WebViewId,
    /// The parts of the protocol whose events it wants.
    domains: BTreeSet<String>,
    has_lifecycle: bool,
}

/// A page that is being opened with `Page.navigate`.
struct Opening {
    asker: Asker,
    frame: String,
    /// The request for it, once there is one.
    request: Option<String>,
    /// Why it failed, and when. The answer waits for the page that says so to the person, as the
    /// next one would otherwise come before it.
    failed: Option<(Value, Instant)>,
}

/// A script for new documents.
struct Script {
    id: String,
    world: Option<String>,
    source: String,
}

/// What keeps a new window from going anywhere: programs first say what they want in it, such as
/// scripts for each document.
#[derive(Default)]
struct Hold {
    /// Whether the other process has told all programs.
    is_known: bool,
    /// Sessions that have not said yet that it may go on.
    sessions: BTreeSet<String>,
    requests: Vec<NavigationRequest>,
}

struct Tab {
    page: WebView,
    /// As programs know it. It is the name of the tab's frame as well.
    target: String,
    opener: Option<String>,
    hold: RefCell<Option<Hold>>,
    inspector: Rc<Inspector>,
    client: Client,
    /// Whether the other process knows of it, and what it knows.
    told: RefCell<Option<Value>>,
    /// Who waits until it does.
    opened: RefCell<Vec<Asker>>,
    scripts: RefCell<Vec<Script>>,
    /// Only in tests, and only made up devices.
    captures: RefCell<Captures>,
    bindings: RefCell<Vec<Value>>,
    openings: RefCell<Vec<Opening>>,
    dialog: RefCell<Option<SimpleDialog>>,
    history: RefCell<(Vec<Url>, usize)>,
    /// Whether programs choose files for the page.
    intercepts_files: Cell<bool>,
    /// The requests on their way, and since when there are none. `None` once that was told.
    requests: RefCell<BTreeSet<String>>,
    quiet_since: Cell<Option<Instant>>,
    has_crashed: Cell<bool>,
}

/// Input that waits until what the page has changed is drawn, as clicks go to what is drawn.
struct Input {
    asker: Asker,
    tab: WebViewId,
    events: Vec<InputEvent>,
    modifiers: Modifiers,
    /// None if it does not matter where things are.
    drawing: Option<Drawing>,
}

/// Waits until what a page has laid out is drawn.
pub(crate) struct Drawing {
    until: Instant,
    step: Step,
    first: Option<Epoch>,
}

impl Default for Drawing {
    fn default() -> Self {
        Self {
            until: Instant::now() + DRAWING_LIMIT,
            step: Step::Start,
            first: None,
        }
    }
}

impl Drawing {
    /// Whether what the page has laid out can be hit.
    pub fn is_done(&mut self, servo: &Servo, page: WebViewId) -> bool {
        if Instant::now() > self.until {
            return true;
        }
        loop {
            match &self.step {
                Step::Start => {
                    let Some((sender, receiver)) = servo::generic_channel::channel() else {
                        return true;
                    };
                    let command = WebDriverScriptCommand::GetDrawing(sender);
                    let frame = BrowsingContextId::from(page);
                    servo.execute_webdriver_command(WebDriverCommandMsg::ScriptCommand(frame, command));
                    self.step = Step::Asked(receiver);
                    return false;
                }
                Step::Asked(receiver) => {
                    let Ok((is_settled, pipeline, epoch)) = receiver.try_recv() else {
                        return false;
                    };
                    // On a page that keeps moving, one that comes after this is enough.
                    self.step = if is_settled || epoch > *self.first.get_or_insert(epoch) {
                        Step::Known(pipeline, epoch)
                    } else {
                        Step::Start
                    };
                }
                Step::Known(pipeline, epoch) => {
                    let (sender, receiver) = crossbeam_channel::bounded(1);
                    let command = WebDriverCommandMsg::IsDrawn(page, *pipeline, *epoch, sender);
                    servo.execute_webdriver_command(command);
                    return receiver.try_recv() != Ok(false);
                }
            }
        }
    }
}

enum Step {
    Start,
    Asked(GenericReceiver<(bool, PipelineId, Epoch)>),
    Known(PipelineId, Epoch),
}

struct Tabs {
    routes: Arc<Routes>,
    /// The requests that wait for programs.
    paused: std::sync::mpsc::Receiver<Paused>,
    name: String,
    machine: Machine,
    scale: Cell<f32>,
    /// What programs want the size of the pages to be, in pixels of the page.
    size: Cell<Option<(f64, f64)>>,
    clipboard: Rc<Clipboard>,
    allows_files: bool,
    output: RefCell<Box<dyn Write>>,
    open: RefCell<Vec<Rc<Tab>>>,
    leaving: RefCell<Vec<Rc<Tab>>>,
    selected: Cell<Option<WebViewId>>,
    sessions: RefCell<HashMap<String, Session>>,
    /// Who waits until a page has handled an input.
    inputs: RefCell<HashMap<InputEventId, (WebViewId, Asker)>>,
    waiting: RefCell<VecDeque<Input>>,
    is_frame_ready: Cell<bool>,
    /// Nobody listens any more.
    is_broken: Cell<bool>,
    last_script: Cell<u64>,
    /// Where fingers touch the page.
    fingers: RefCell<Vec<Value>>,
    /// What cannot be done while the engine is in the middle of something.
    later: RefCell<Vec<Box<dyn FnOnce()>>>,
}

impl Shown for Tabs {
    const WHO: &str = "a program";

    fn page(&self) -> Option<WebView> {
        Some(self.find(self.selected.get()?)?.page.clone())
    }

    fn is_frame_ready(&self) -> &Cell<bool> {
        &self.is_frame_ready
    }

    fn scale(&self) -> f32 {
        self.scale.get()
    }

    fn set_scale(&self, scale: f32) {
        self.scale.set(scale);
        for tab in self.open.borrow().iter() {
            tab.page.set_hidpi_scale_factor(Scale::new(scale));
        }
    }
}

fn text<'a>(params: &'a Value, name: &str) -> Option<&'a str> {
    params.get(name).and_then(Value::as_str)
}

fn number(params: &Value, name: &str) -> f64 {
    params.get(name).and_then(Value::as_f64).filter(|number| number.is_finite()).unwrap_or_default()
}

fn is_set(params: &Value, name: &str) -> bool {
    params.get(name).and_then(Value::as_bool).unwrap_or_default()
}

fn missing(name: &str) -> Failure {
    Failure { code: -32602, message: format!("Invalid parameters: {name} is missing") }
}

fn not_yet(what: &str) -> Failure {
    Failure::new(format!("Sanderling cannot do this yet: {what}"))
}

fn nothing() -> Answer {
    Ok(json!({}))
}

impl Tabs {
    // Tabs

    fn find(&self, id: WebViewId) -> Option<Rc<Tab>> {
        self.open.borrow().iter().find(|tab| tab.page.id() == id).cloned()
    }

    fn find_target(&self, target: &str) -> Option<Rc<Tab>> {
        self.open.borrow().iter().find(|tab| tab.target == target).cloned()
    }

    fn add(
        self: &Rc<Self>,
        builder: impl FnOnce(Rc<dyn RenderingContext>) -> WebViewBuilder,
        opener: Option<String>,
    ) -> Rc<Tab> {
        // Of its own, as every tab starts its documents with other scripts.
        let content = Rc::new(UserContentManager::new(&self.machine.servo));
        let page = builder(self.machine.context.clone())
            .user_content_manager(content.clone())
            .hidpi_scale_factor(Scale::new(self.scale.get()))
            .delegate(Rc::new(Delegate(self.clone())))
            .clipboard_delegate(self.clipboard.clone())
            .build();
        let inspector = Rc::new(Inspector::named(content, self.name.clone()));
        inspector.network.set_waker(self.machine.front.waker().clone_box());
        let client = inspector.watch(&page);
        inspector.prepare(json!({ "scripts": [], "bindings": [] }));
        inspector.call(page.id(), "Network.enable", json!({}), |_| {});
        let frame = net::inspector::frame_of(page.id());
        let tab = Rc::new(Tab {
            target: inspector.network.name_of_frame(frame),
            page,
            hold: RefCell::new(opener.is_some().then(Hold::default)),
            opener,
            inspector,
            client,
            told: RefCell::default(),
            opened: RefCell::default(),
            scripts: RefCell::default(),
            captures: RefCell::default(),
            bindings: RefCell::default(),
            openings: RefCell::default(),
            dialog: RefCell::default(),
            history: RefCell::default(),
            intercepts_files: Cell::default(),
            requests: RefCell::default(),
            quiet_since: Cell::default(),
            has_crashed: Cell::default(),
        });
        self.open.borrow_mut().push(tab.clone());
        self.select(&tab);
        tab
    }

    fn select(&self, tab: &Rc<Tab>) {
        self.selected.set(Some(tab.page.id()));
        for other in self.open.borrow().iter().filter(|other| other.target != tab.target) {
            other.page.hide();
        }
        tab.page.show();
        tab.page.set_focused(true);
        self.is_frame_ready.set(true);
    }

    fn close(&self, id: WebViewId) {
        let closed: Vec<_> =
            self.open.borrow_mut().extract_if(.., |tab| tab.page.id() == id).collect();
        let Some(tab) = closed.first() else { return };
        let gone = || Err(Failure::new("Target closed"));
        self.leave_inputs(id);
        for opening in tab.openings.take() {
            self.answer(&opening.asker, gone());
        }
        for asker in tab.opened.take() {
            self.answer(&asker, gone());
        }
        tab.dialog.take();
        tab.inspector.tab_closed(id);
        self.sessions.borrow_mut().retain(|_, session| session.tab != id);
        self.machine.requests.page_closed(id);
        self.routes.close(id);
        self.event(None, "Target.targetDestroyed", json!({ "targetId": tab.target }));
        self.leaving.borrow_mut().extend(closed);
        if self.selected.get() == Some(id) {
            self.selected.set(None);
            let last = self.open.borrow().last().cloned();
            if let Some(tab) = last {
                self.select(&tab);
            }
        }
    }

    /// What the other process gets to know of a tab.
    fn describe(&self, tab: &Tab) -> Value {
        let url = tab.page.url().map_or_else(|| "about:blank".into(), |url| url.to_string());
        let mut info = json!({
            "targetId": tab.target,
            "type": "page",
            "title": tab.page.page_title().unwrap_or_default(),
            "url": url,
            "attached": true,
            "canAccessOpener": tab.opener.is_some(),
        });
        if let Some(opener) = &tab.opener {
            info["openerId"] = opener.as_str().into();
        }
        info
    }

    /// Tells of a tab once its first document is there, and later when something has changed.
    fn tell_of(&self, tab: &Tab) {
        let is_known = tab.told.borrow().is_some();
        if !is_known && tab.inspector.frame_tree(tab.page.id()).is_none() {
            return;
        }
        let info = self.describe(tab);
        if tab.told.borrow().as_ref() == Some(&info) {
            return;
        }
        tab.told.replace(Some(info.clone()));
        let method = if is_known { "Target.targetInfoChanged" } else { "Target.targetCreated" };
        self.event(None, method, json!({ "targetInfo": info }));
        for asker in tab.opened.take() {
            self.answer(&asker, Ok(json!({ "targetId": tab.target })));
        }
    }

    // Talking

    fn write(&self, line: &Line) {
        let Ok(mut line) = serde_json::to_vec(line) else { return };
        line.push(b'\n');
        let mut output = self.output.borrow_mut();
        if output.write_all(&line).and_then(|()| output.flush()).is_err() {
            self.is_broken.set(true);
        }
    }

    fn event(&self, session: Option<&str>, method: &str, params: Value) {
        self.write(&Line {
            id: None,
            session: session.map(str::to_owned),
            method: Some(method.into()),
            value: Some(params),
            error: None,
        });
    }

    fn answer(&self, asker: &Asker, answer: Answer) {
        // What has happened before the answer is told before it.
        self.pass_on();
        let (value, error) = match answer {
            Ok(value) => (Some(value), None),
            Err(failure) => (None, Some((failure.code, failure.message))),
        };
        self.write(&Line { id: Some(asker.id), session: None, method: None, value, error });
    }

    /// To all sessions of a tab that want it.
    fn emit(&self, tab: &Tab, method: &str, params: &Value) {
        let domain = method.split('.').next().unwrap_or_default();
        let wanting: Vec<_> = (self.sessions.borrow().iter())
            .filter(|(_, session)| session.tab == tab.page.id())
            .filter(|(_, session)| match domain {
                "Inspector" => true,
                _ if method == "Page.lifecycleEvent" => session.has_lifecycle,
                _ => session.domains.contains(domain),
            })
            .map(|(name, _)| name.clone())
            .collect();
        for session in wanting {
            self.event(Some(&session), method, params.clone());
        }
    }

    /// Lets a new window go where it wants to, if nobody has to be waited for any more.
    fn let_go(&self, tab: &Tab, change: impl FnOnce(&mut Hold)) {
        let mut hold = tab.hold.borrow_mut();
        let Some(held) = &mut *hold else { return };
        change(held);
        if !held.is_known || !held.sessions.is_empty() {
            return;
        }
        let requests = hold.take().map(|held| held.requests).unwrap_or_default();
        drop(hold);
        for request in requests {
            request.allow();
        }
    }

    fn pass_on(&self) {
        let open = self.open.borrow().clone();
        for tab in open {
            tab.inspector.hear_network();
            tab.inspector.hear_debugger();
            for event in tab.client.take_events() {
                self.follow(&tab, &event.method, &event.params);
                self.emit(&tab, &event.method, &event.params);
                self.tell_more(&tab, &event.method, &event.params);
            }
            self.tell_of(&tab);
        }
        for mut paused in self.paused.try_iter() {
            let Some(tab) = self.find(paused.tab) else { continue };
            let frame = match paused.page {
                Some(page) => tab.inspector.frame_of(page),
                None => Some(tab.target.clone()),
            };
            paused.params["frameId"] = json!(frame.unwrap_or_default());
            self.event(Some(&paused.session), paused.event, paused.params);
        }
    }

    /// What this process itself wants to know of what happens in a tab.
    fn follow(&self, tab: &Tab, method: &str, params: &Value) {
        match method {
            "Network.requestWillBeSent" => {
                let request = text(params, "requestId").unwrap_or_default();
                tab.requests.borrow_mut().insert(request.to_owned());
                tab.quiet_since.set(None);
                if params["type"] == "Document" {
                    for opening in tab.openings.borrow_mut().iter_mut() {
                        if text(params, "frameId") == Some(&opening.frame) {
                            opening.request = Some(request.to_owned());
                        }
                    }
                }
            }
            "Network.loadingFinished" | "Network.loadingFailed" => {
                let request = text(params, "requestId").unwrap_or_default();
                let mut requests = tab.requests.borrow_mut();
                requests.remove(request);
                if requests.is_empty() {
                    tab.quiet_since.set(Some(Instant::now()));
                }
            }
            "Page.lifecycleEvent" if params["name"] == "load" => {
                if tab.requests.borrow().is_empty() {
                    tab.quiet_since.set(Some(Instant::now()));
                }
            }
            "Page.frameNavigated" if params["frame"]["id"] == tab.target.as_str() => {
                // Those of the page before may never say that they end.
                let loader = params["frame"]["loaderId"].as_str().unwrap_or_default();
                tab.requests.borrow_mut().retain(|request| request == loader);
            }
            _ => {}
        }
    }

    /// What Chrome says besides, and the answers to those who wait for this.
    fn tell_more(&self, tab: &Tab, method: &str, params: &Value) {
        match method {
            "Page.frameNavigated" => {
                let frame = &params["frame"];
                let loader = frame["loaderId"].as_str().unwrap_or_default();
                // One without a request, such as `about:blank`, or an error page of the one before.
                let is_own = |opening: &Opening| match &opening.request {
                    Some(request) => request == loader,
                    None => loader.starts_with("document-"),
                };
                let is_meant = |opening: &mut Opening| {
                    frame["id"] == opening.frame.as_str() && is_own(opening)
                };
                let done: Vec<_> =
                    tab.openings.borrow_mut().extract_if(.., is_meant).collect();
                let answer = json!({ "frameId": frame["id"], "loaderId": frame["loaderId"] });
                for opening in done {
                    let failed = opening.failed.map(|(answer, _)| answer);
                    self.answer(&opening.asker, Ok(failed.unwrap_or_else(|| answer.clone())));
                }
            }
            "Network.loadingFailed" | "Network.responseReceived" => {
                let is_download = is_set(params, "isDownload");
                if method == "Network.responseReceived" && !is_download {
                    return;
                }
                let request = text(params, "requestId");
                let mut done = Vec::new();
                tab.openings.borrow_mut().retain_mut(|opening| {
                    if opening.request.as_deref() != request {
                        return true;
                    }
                    let mut answer = json!({ "frameId": opening.frame, "loaderId": request });
                    if is_download {
                        answer["isDownload"] = true.into();
                        answer["errorText"] = "net::ERR_ABORTED".into();
                    } else {
                        answer["errorText"] = params["errorText"].clone();
                        if !is_set(params, "canceled") {
                            opening.failed = Some((answer, Instant::now()));
                            return true;
                        }
                    }
                    done.push((opening.asker.clone(), answer));
                    false
                });
                for (asker, answer) in done {
                    self.answer(&asker, Ok(answer));
                }
            }
            "Page.lifecycleEvent" if params["frameId"] == tab.target.as_str() => {
                let time = json!({ "timestamp": params["timestamp"] });
                match params["name"].as_str() {
                    Some("DOMContentLoaded") => self.emit(tab, "Page.domContentEventFired", &time),
                    Some("load") => {
                        self.emit(tab, "Page.loadEventFired", &time);
                        let params = json!({ "frameId": tab.target });
                        self.emit(tab, "Page.frameStoppedLoading", &params);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    // Waiting

    /// How long nothing has to be done if nothing happens.
    fn pause(&self) -> Duration {
        if !self.waiting.borrow().is_empty() || !self.later.borrow().is_empty() {
            return SHORT;
        }
        let open = self.open.borrow();
        let quiet = open.iter().filter_map(|tab| tab.quiet_since.get());
        let failed = open.iter().filter_map(|tab| {
            tab.openings.borrow().iter().filter_map(|opening| Some(opening.failed.as_ref()?.1)).min()
        });
        let quiet = quiet.chain(failed).min();
        quiet.map_or(Duration::from_secs(1), |since| {
            (QUIET.saturating_sub(since.elapsed()) + SHORT).min(Duration::from_secs(1))
        })
    }

    fn go_on(&self) {
        for action in self.later.take() {
            action();
        }
        while self.send_next() {}
        let open = self.open.borrow().clone();
        for tab in open {
            let is_late = |opening: &mut Opening| {
                opening.failed.as_ref().is_some_and(|(_, since)| since.elapsed() > QUIET)
            };
            let late: Vec<_> = tab.openings.borrow_mut().extract_if(.., is_late).collect();
            for opening in late {
                if let Some((answer, _)) = opening.failed {
                    self.answer(&opening.asker, Ok(answer));
                }
            }
            if tab.quiet_since.get().is_none_or(|since| since.elapsed() < QUIET) {
                continue;
            }
            tab.quiet_since.set(None);
            // Only for the page as a whole, where programs wait for it.
            let stages = tab.inspector.stages(tab.page.id());
            let last = stages.iter().rfind(|stage| stage["frameId"] == tab.target.as_str());
            if let Some(last) = last.filter(|stage| stage["name"] == "load") {
                for name in ["networkAlmostIdle", "networkIdle"] {
                    let mut stage = last.clone();
                    stage["name"] = name.into();
                    self.emit(&tab, "Page.lifecycleEvent", &stage);
                }
            }
        }
    }

    /// Sends the first input that waits, if it can be sent.
    fn send_next(&self) -> bool {
        let Some(mut input) = self.waiting.borrow_mut().pop_front() else {
            return false;
        };
        let Some(tab) = self.find(input.tab) else {
            self.answer(&input.asker, Err(Failure::new("Target closed")));
            return true;
        };
        if let Some(drawing) = &mut input.drawing
            && tab.dialog.borrow().is_none()
            && !drawing.is_done(&self.machine.servo, tab.page.id())
        {
            self.waiting.borrow_mut().push_front(input);
            return false;
        }
        if self.selected.get() != Some(input.tab) {
            self.select(&tab);
        }
        self.machine.servo.set_held_modifiers(input.modifiers);
        let mut last = None;
        for event in input.events {
            last = Some(tab.page.notify_input_event(event));
        }
        match last {
            Some(id) => drop(self.inputs.borrow_mut().insert(id, (input.tab, input.asker))),
            None => self.answer(&input.asker, nothing()),
        }
        true
    }

    /// Lets go of those who wait for a page that does not go on.
    fn leave_inputs(&self, id: WebViewId) {
        let left: Vec<_> =
            self.inputs.borrow_mut().extract_if(|_, (tab, _)| *tab == id).collect();
        for (_, (_, asker)) in left {
            self.answer(&asker, nothing());
        }
    }

    // Answering

    fn take(self: &Rc<Self>, call: Call) {
        let Call { id, session, method, params } = call;
        let asker = Asker { id, session };
        let tab = match &asker.session {
            Some(name) => {
                let tab = self.sessions.borrow().get(name).map(|session| session.tab);
                let Some(tab) = tab.and_then(|tab| self.find(tab)) else {
                    let failure = Failure { code: -32001, message: "Session with given id not found.".into() };
                    return self.answer(&asker, Err(failure));
                };
                tab
            }
            None => return self.obey(asker, &method, params),
        };
        if let Some(answer) = self.act(&tab, &asker, &method, params) {
            self.answer(&asker, answer);
        }
    }

    /// What the other process wants.
    fn obey(self: &Rc<Self>, asker: Asker, method: &str, params: Value) {
        let target = || {
            let target = text(&params, "targetId").and_then(|target| self.find_target(target));
            target.ok_or_else(|| Failure::new("No target with given id found"))
        };
        let answer = match method {
            "Sanderling.open" => {
                let tab = self.add(
                    |context| WebViewBuilder::new(&self.machine.servo, context),
                    None,
                );
                if let (true, true) = (number(&params, "width") > 0., number(&params, "height") > 0.) {
                    self.resize(number(&params, "width"), number(&params, "height"));
                }
                if let Some(url) = text(&params, "url").filter(|url| !matches!(*url, "" | "about:blank"))
                    && let Err(failure) = self.load(&tab, url, None)
                {
                    self.close(tab.page.id());
                    return self.answer(&asker, Err(failure));
                }
                tab.opened.borrow_mut().push(asker);
                return self.tell_of(&tab);
            }
            "Sanderling.close" => target().map(|tab| {
                self.close(tab.page.id());
                json!({ "success": true })
            }),
            "Sanderling.activate" => target().map(|tab| {
                self.select(&tab);
                json!({})
            }),
            "Sanderling.attach" => target().map(|tab| {
                let session = Session {
                    tab: tab.page.id(),
                    domains: BTreeSet::new(),
                    has_lifecycle: false,
                };
                let name = text(&params, "sessionId").unwrap_or_default();
                self.sessions.borrow_mut().insert(name.to_owned(), session);
                if let (true, Some(hold)) = (is_set(&params, "waits"), &mut *tab.hold.borrow_mut()) {
                    hold.sessions.insert(name.to_owned());
                }
                json!({})
            }),
            "Sanderling.go" => target().map(|tab| {
                self.let_go(&tab, |hold| hold.is_known = true);
                json!({})
            }),
            "Sanderling.detach" => {
                let name = text(&params, "sessionId").unwrap_or_default();
                let left = self.sessions.borrow_mut().remove(name);
                if let Some(tab) = left.and_then(|session| self.find(session.tab)) {
                    self.let_go(&tab, |hold| drop(hold.sessions.remove(name)));
                    self.routes.leave(tab.page.id(), name);
                }
                nothing()
            }
            "Storage.getCookies" => inspect::cookies(method, params),
            "Storage.setCookies" => {
                let cookies = params["cookies"].as_array().cloned().unwrap_or_default();
                let mut results =
                    cookies.into_iter().map(|cookie| inspect::cookies("Network.setCookie", cookie));
                match results.find(|result| {
                    result.as_ref().is_ok_and(|answer| answer["success"] == false) || result.is_err()
                }) {
                    Some(Err(failure)) => Err(failure),
                    Some(Ok(_)) => Err(Failure::new("Invalid cookie fields")),
                    None => nothing(),
                }
            }
            "Storage.clearCookies" => {
                self.clear_cookies(asker);
                return;
            }
            _ => Err(Failure::unknown_method(method)),
        };
        self.answer(&asker, answer);
    }

    fn clear_cookies(self: &Rc<Self>, asker: Asker) {
        // The engine calls back on its own thread, so this one looks for the answer.
        let (tabs, manager) = (self.clone(), self.machine.servo.site_data_manager());
        manager.clear_cookies(Some(Box::new(move || tabs.answer(&asker, nothing()))));
    }

    /// Goes on with a call to the scripts in the page and answers with what comes back.
    fn ask(self: &Rc<Self>, tab: &Rc<Tab>, asker: &Asker, method: &str, params: Value) {
        self.ask_then(tab, asker, method, params, |_, _, _, value| Some(Ok(value)));
    }

    /// The same, with something to do with what comes back before it is an answer.
    fn ask_then(
        self: &Rc<Self>,
        tab: &Rc<Tab>,
        asker: &Asker,
        method: &str,
        params: Value,
        then: impl FnOnce(&Rc<Self>, &Rc<Tab>, &Asker, Value) -> Option<Answer> + 'static,
    ) {
        let (tabs, asker, id) = (self.clone(), asker.clone(), tab.page.id());
        tab.inspector.call(id, method, params, move |answer| {
            let answer = match (answer, tabs.find(id)) {
                (Ok(value), Some(tab)) => then(&tabs, &tab, &asker, value),
                (Ok(_), None) => Some(Err(Failure::new("Target closed"))),
                (Err(failure), _) => Some(Err(failure)),
            };
            if let Some(answer) = answer {
                tabs.answer(&asker, answer);
            }
        });
    }

    /// None if the answer comes later.
    fn act(
        self: &Rc<Self>,
        tab: &Rc<Tab>,
        asker: &Asker,
        method: &str,
        params: Value,
    ) -> Option<Answer> {
        let id = tab.page.id();
        if tab.has_crashed.get() && !method.starts_with("Page.navigate") && method != "Page.reload" {
            return Some(Err(Failure::new("Target crashed")));
        }
        let session = asker.session.as_deref().unwrap_or_default();
        if let Some(name) = method.strip_prefix("Fetch.") {
            return Some(self.routes.call(id, session, name, &params));
        }
        if let Some((domain, "enable")) = method.split_once('.') {
            let is_new = self.change_session(session, |it| it.domains.insert(domain.into()));
            if is_new && domain == "Runtime" {
                for context in tab.inspector.contexts(id) {
                    let params = json!({ "context": context });
                    self.event(Some(session), "Runtime.executionContextCreated", params);
                }
            }
            if matches!(domain, "DOM" | "CSS" | "Debugger" | "Performance") {
                self.ask(tab, asker, method, params);
                return None;
            }
            return Some(nothing());
        }
        if let Some((domain, "disable")) = method.split_once('.') {
            self.change_session(session, |it| it.domains.remove(domain));
            let is_wanted = (self.sessions.borrow().values())
                .any(|other| other.tab == id && other.domains.contains(domain));
            if !is_wanted && matches!(domain, "DOM" | "CSS" | "Debugger" | "Performance") {
                self.ask(tab, asker, method, params);
                return None;
            }
            return Some(nothing());
        }
        if let Some(name) = method.strip_prefix("Page.") {
            return self.act_on_page(tab, asker, name, params);
        }
        if let Some(name) = method.strip_prefix("Input.") {
            return self.act_with_input(tab, asker, name, &params);
        }
        if let Some(name) = method.strip_prefix("Emulation.") {
            return Some(self.emulate(tab, name, &params));
        }
        match method {
            "Runtime.runIfWaitingForDebugger" => {
                self.let_go(tab, |hold| drop(hold.sessions.remove(session)));
                return Some(nothing());
            }
            "Runtime.addBinding" => {
                let name = text(&params, "name").unwrap_or_default();
                let world = text(&params, "executionContextName");
                if params.get("executionContextId").is_none() {
                    let binding = json!({ "name": name, "world": world });
                    tab.bindings.borrow_mut().push(binding);
                    self.prepare(tab);
                    self.ask_all(tab, asker, method, params);
                    return None;
                }
            }
            "Runtime.removeBinding" => {
                tab.bindings.borrow_mut().retain(|binding| binding["name"] != params["name"]);
                self.prepare(tab);
                return Some(nothing());
            }
            "DOM.getContentQuads" | "DOM.getBoxModel" => {
                let frame = tab.inspector.frame_for(id, &params);
                self.ask_then(tab, asker, method, params, move |tabs, tab, asker, value| {
                    tabs.move_out(tab, asker, frame, value, (0., 0.));
                    None
                });
                return None;
            }
            "DOM.getFrameOwner" => {
                let frame = text(&params, "frameId").unwrap_or_default();
                let Some(parent) = tab.inspector.parent_of(id, frame) else {
                    return Some(Err(Failure::new("Frame with the given id was not found.")));
                };
                let params = json!({ "frameId": parent, "child": frame });
                self.ask(tab, asker, "DOM.getOwnerOf", params);
                return None;
            }
            "DOM.setFileInputFiles" => return self.set_files(tab, asker, params),
            "Network.setCacheDisabled" => {}
            "Network.setExtraHTTPHeaders" => {
                return Some(self.routes.set_headers(id, &params["headers"]));
            }
            "Network.setCookies" | "Storage.setCookies" => {
                self.obey(asker.clone(), "Storage.setCookies", params);
                return None;
            }
            "Network.clearBrowserCookies" | "Storage.clearCookies" => {
                self.clear_cookies(asker.clone());
                return None;
            }
            "Network.emulateNetworkConditions" | "Network.emulateNetworkConditionsByRule"
            | "Network.overrideNetworkState" => {
                let is_offline = is_set(&params, "offline")
                    || params["matchedNetworkConditions"][0]["offline"] == true;
                self.routes.set_offline(id, is_offline);
                return Some(nothing());
            }
            "Security.setIgnoreCertificateErrors" => {
                return Some(if is_set(&params, "ignore") {
                    Err(Failure::new(
                        "Start Sanderling with --ignore-certificate-errors to open such pages",
                    ))
                } else {
                    nothing()
                });
            }
            // What makes no difference here, or none that a program could rely on.
            "Log.clear" | "Runtime.discardConsoleEntries" | "Runtime.setAsyncCallStackDepth"
            | "HeapProfiler.collectGarbage" | "Network.setAttachDebugStack"
            | "Network.setBypassServiceWorker" | "Browser.setDockTile" => return Some(nothing()),
            _ => {}
        }
        let is_known = matches!(
            method.split('.').next(),
            Some("Accessibility" | "DOM" | "CSS" | "Runtime" | "Debugger" | "Network" | "Overlay" | "Performance" | "Storage")
        );
        if !is_known {
            return Some(Err(Failure::unknown_method(method)));
        }
        self.ask(tab, asker, method, params);
        None
    }

    fn change_session<T: Default>(&self, name: &str, change: impl FnOnce(&mut Session) -> T) -> T {
        self.sessions.borrow_mut().get_mut(name).map(change).unwrap_or_default()
    }

    /// Asks all frames, and answers when all have.
    fn ask_all(self: &Rc<Self>, tab: &Rc<Tab>, asker: &Asker, method: &str, params: Value) {
        let frames = tab.inspector.frames(tab.page.id());
        let left = Rc::new(Cell::new(frames.len()));
        if frames.is_empty() {
            return self.answer(asker, nothing());
        }
        for (frame, _) in frames {
            let mut params = params.clone();
            params["frameId"] = json!(frame);
            let (tabs, asker, left) = (self.clone(), asker.clone(), left.clone());
            // A frame that has gone meanwhile does not matter.
            tab.inspector.call(tab.page.id(), method, params, move |_| {
                left.set(left.get() - 1);
                if left.get() == 0 {
                    tabs.answer(&asker, nothing());
                }
            });
        }
    }

    /// Hands new documents what they should start with.
    fn prepare(&self, tab: &Tab) {
        let scripts: Vec<_> = (tab.scripts.borrow().iter())
            .map(|script| json!({ "world": script.world, "source": script.source }))
            .collect();
        let bindings = tab.bindings.borrow().clone();
        tab.inspector.prepare(json!({ "scripts": scripts, "bindings": bindings }));
    }

    /// Turns places in a frame into places in the page.
    fn move_out(
        self: &Rc<Self>,
        tab: &Rc<Tab>,
        asker: &Asker,
        frame: Option<String>,
        mut value: Value,
        (x, y): (f64, f64),
    ) {
        let parent = frame.as_deref().and_then(|frame| tab.inspector.parent_of(tab.page.id(), frame));
        let (Some(parent), Some(frame)) = (parent, frame) else {
            let shift = |quad: &mut Value| {
                for (index, place) in quad.as_array_mut().into_iter().flatten().enumerate() {
                    let by = if index % 2 == 0 { x } else { y };
                    *place = (place.as_f64().unwrap_or_default() + by).into();
                }
            };
            for quad in value.get_mut("quads").and_then(Value::as_array_mut).into_iter().flatten() {
                shift(quad);
            }
            if let Some(model) = value.get_mut("model") {
                for name in ["content", "padding", "border", "margin"] {
                    shift(&mut model[name]);
                }
            }
            return self.answer(asker, Ok(value));
        };
        let params = json!({ "frameId": parent, "child": frame });
        self.ask_then(tab, asker, "DOM.getPlaceOf", params, move |tabs, tab, asker, place| {
            let place = (x + number(&place, "x"), y + number(&place, "y"));
            tabs.move_out(tab, asker, Some(parent), value, place);
            None
        });
    }

    // Page.*

    fn act_on_page(
        self: &Rc<Self>,
        tab: &Rc<Tab>,
        asker: &Asker,
        name: &str,
        params: Value,
    ) -> Option<Answer> {
        let id = tab.page.id();
        Some(match name {
            "getFrameTree" | "getResourceTree" => match tab.inspector.frame_tree(id) {
                Some(mut tree) => {
                    if name == "getResourceTree" {
                        tree["resources"] = json!([]);
                    }
                    Ok(json!({ "frameTree": tree }))
                }
                None => Err(Failure::new("The page is gone")),
            },
            "setLifecycleEventsEnabled" => {
                let session = asker.session.as_deref().unwrap_or_default();
                let is_on = is_set(&params, "enabled");
                let was_on = self.change_session(session, |it| std::mem::replace(&mut it.has_lifecycle, is_on));
                if is_on && !was_on {
                    for stage in tab.inspector.stages(id) {
                        self.event(Some(session), "Page.lifecycleEvent", stage);
                    }
                }
                nothing()
            }
            "createIsolatedWorld" => {
                self.ask(tab, asker, "Page.createIsolatedWorld", params);
                return None;
            }
            "addScriptToEvaluateOnNewDocument" => {
                let script = Script {
                    id: (self.last_script.get() + 1).to_string(),
                    world: text(&params, "worldName").filter(|name| !name.is_empty()).map(str::to_owned),
                    source: text(&params, "source").unwrap_or_default().to_owned(),
                };
                self.last_script.set(self.last_script.get() + 1);
                let answer = json!({ "identifier": script.id });
                let now = is_set(&params, "runImmediately")
                    .then(|| json!({ "worldName": script.world, "source": script.source }));
                tab.scripts.borrow_mut().push(script);
                self.prepare(tab);
                if let Some(script) = now {
                    for (frame, _) in tab.inspector.frames(id) {
                        let mut script = script.clone();
                        script["frameId"] = json!(frame);
                        tab.inspector.call(id, "Page.runScript", script, |_| {});
                    }
                }
                Ok(answer)
            }
            "removeScriptToEvaluateOnNewDocument" => {
                let script = text(&params, "identifier").unwrap_or_default();
                tab.scripts.borrow_mut().retain(|other| other.id != script);
                self.prepare(tab);
                nothing()
            }
            "navigate" => {
                let url = match text(&params, "url") {
                    Some(url) => url,
                    None => return Some(Err(missing("url"))),
                };
                let frame = text(&params, "frameId").unwrap_or(&tab.target).to_owned();
                return self.navigate(tab, asker, url, frame);
            }
            "reload" => {
                tab.has_crashed.set(false);
                tab.page.reload();
                nothing()
            }
            "stopLoading" => {
                tab.page.stop_loading();
                nothing()
            }
            "getNavigationHistory" => {
                let (urls, current) = &*tab.history.borrow();
                let entries: Vec<_> = (urls.iter().enumerate())
                    .map(|(index, url)| {
                        json!({
                            "id": index, "url": url.as_str(), "userTypedURL": url.as_str(),
                            "title": "", "transitionType": "typed",
                        })
                    })
                    .collect();
                Ok(json!({ "currentIndex": current, "entries": entries }))
            }
            "navigateToHistoryEntry" => {
                let (count, current) = {
                    let (urls, current) = &*tab.history.borrow();
                    (urls.len(), *current)
                };
                let Some(entry) = params["entryId"].as_u64().map(|id| id as usize).filter(|id| *id < count)
                else {
                    return Some(Err(Failure::new("No entry with passed id")));
                };
                if entry < current {
                    tab.page.go_back(current - entry);
                } else if entry > current {
                    tab.page.go_forward(entry - current);
                }
                nothing()
            }
            "close" => {
                self.answer(asker, nothing());
                self.close(id);
                return None;
            }
            "bringToFront" => {
                self.select(tab);
                nothing()
            }
            "handleJavaScriptDialog" => {
                let Some(mut dialog) = tab.dialog.take() else {
                    return Some(Err(Failure::new("No dialog is showing")));
                };
                let accept = is_set(&params, "accept");
                let given = text(&params, "promptText").unwrap_or_default();
                if let (true, SimpleDialog::Prompt(prompt)) = (accept, &mut dialog)
                    && params.get("promptText").is_some()
                {
                    prompt.set_current_value(given);
                }
                if accept {
                    dialog.confirm();
                } else {
                    dialog.dismiss();
                }
                let closed = json!({ "frameId": tab.target, "result": accept, "userInput": given });
                self.emit(tab, "Page.javascriptDialogClosed", &closed);
                nothing()
            }
            "setInterceptFileChooserDialog" => {
                tab.intercepts_files.set(is_set(&params, "enabled"));
                nothing()
            }
            "captureScreenshot" => {
                self.capture(tab, asker, params);
                return None;
            }
            "getLayoutMetrics" | "setDocumentContent" => {
                self.ask(tab, asker, &format!("Page.{name}"), params);
                return None;
            }
            "setBypassCSP" if is_set(&params, "enabled") => {
                Err(not_yet("switching off the security policy of pages"))
            }
            "printToPDF" => Err(not_yet("printing to PDF")),
            "startScreencast" => Err(not_yet("filming a page")),
            "setBypassCSP" | "setFontFamilies" | "setFontSizes" | "stopScreencast"
            | "setAdBlockingEnabled" | "setWebLifecycleState" | "setDownloadBehavior" => nothing(),
            _ => Err(Failure::unknown_method(&format!("Page.{name}"))),
        })
    }

    fn navigate(
        self: &Rc<Self>,
        tab: &Rc<Tab>,
        asker: &Asker,
        url: &str,
        frame: String,
    ) -> Option<Answer> {
        let parsed = match Url::parse(url) {
            Ok(url) => url,
            Err(_) => return Some(Err(Failure::new("Cannot navigate to invalid URL"))),
        };
        let without_fragment = |url: &Url| {
            let mut url = url.clone();
            url.set_fragment(None);
            url
        };
        let is_top = frame == tab.target;
        let frames = tab.inspector.frames(tab.page.id());
        let there = frames.iter().find(|(name, _)| name.as_deref() == Some(&frame));
        let there = there.and_then(|(_, url)| Url::parse(url).ok());
        let stays = parsed.fragment().is_some()
            && there.is_some_and(|there| without_fragment(&there) == without_fragment(&parsed));
        if stays || !is_top {
            if self.machine.requests.is_forbidden(&parsed) || parsed.scheme() == "javascript" {
                return Some(Err(Failure::new("Cannot navigate to this URL")));
            }
            self.machine.requests.choose(&parsed);
            let params = json!({ "frameId": frame, "url": url });
            if stays {
                self.ask_then(tab, asker, "Page.goTo", params, move |_, _, _, _| {
                    Some(Ok(json!({ "frameId": frame })))
                });
            } else {
                let opening = Opening { asker: asker.clone(), frame, request: None, failed: None };
                tab.openings.borrow_mut().push(opening);
                tab.inspector.call(tab.page.id(), "Page.goTo", params, |_| {});
            }
            return None;
        }
        // One that is still waiting has lost.
        for before in tab.openings.take() {
            let answer = json!({ "frameId": before.frame, "loaderId": before.request, "errorText": "net::ERR_ABORTED" });
            self.answer(&before.asker, Ok(answer));
        }
        if let Err(failure) = self.load(tab, url, Some(asker)) {
            let answer = json!({ "frameId": frame, "loaderId": "", "errorText": failure.message });
            return Some(Ok(answer));
        }
        None
    }

    fn load(&self, tab: &Tab, url: &str, asker: Option<&Asker>) -> Result<(), Failure> {
        let url = Url::parse(url).map_err(|_| Failure::new("Cannot navigate to invalid URL"))?;
        if self.machine.requests.is_forbidden(&url) || url.scheme() == "javascript" {
            return Err(Failure::new("net::ERR_BLOCKED_BY_CLIENT"));
        }
        self.machine.requests.choose(&url);
        tab.has_crashed.set(false);
        if let Some(asker) = asker {
            let opening = Opening { asker: asker.clone(), frame: tab.target.clone(), request: None, failed: None };
            tab.openings.borrow_mut().push(opening);
        }
        self.emit(tab, "Page.frameStartedLoading", &json!({ "frameId": tab.target }));
        tab.page.load_request(UrlRequest::new(url));
        Ok(())
    }

    // Pictures

    fn capture(self: &Rc<Self>, tab: &Rc<Tab>, asker: &Asker, params: Value) {
        if self.selected.get() != Some(tab.page.id()) {
            self.select(tab);
        }
        self.ask_then(tab, asker, "Page.getLayoutMetrics", json!({}), move |tabs, tab, asker, metrics| {
            let view = &metrics["cssVisualViewport"];
            let (left, top) = (number(view, "pageX"), number(view, "pageY"));
            let (width, height) = (number(view, "clientWidth"), number(view, "clientHeight"));
            let clip = params.get("clip").filter(|clip| clip.is_object()).map(|clip| {
                (number(clip, "x"), number(clip, "y"), number(clip, "width"), number(clip, "height"))
            });
            let whole = is_set(&params, "captureBeyondViewport");
            let content = &metrics["cssContentSize"];
            let clip = clip.or_else(|| {
                whole.then(|| (0., 0., number(content, "width"), number(content, "height")))
            });
            let Some((x, y, wide, high)) = clip else {
                tabs.shoot(tab, asker, None, params, None);
                return None;
            };
            if wide <= 0. || high <= 0. {
                return Some(Err(Failure::new("Unable to capture screenshot")));
            }
            let is_in_view = x >= left && y >= top && x + wide <= left + width + 1. && y + high <= top + height + 1.;
            if is_in_view || !whole {
                tabs.shoot(tab, asker, Some((x - left, y - top, wide, high)), params, None);
                return None;
            }
            // The page is as large as what is wanted for a moment.
            let most = LARGEST_PICTURE / f64::from(tabs.scale.get());
            let larger = ((x + wide).max(width).min(most), (y + high).max(height).min(most));
            tabs.resize_to(larger);
            let place = json!({ "x": 0, "y": 0 });
            tabs.ask_then(tab, asker, "Page.scrollTo", place, move |tabs, tab, asker, _| {
                let before = Some((width, height, left, top));
                tabs.shoot(tab, asker, Some((x, y, wide, high)), params, before);
                None
            });
            None
        });
    }

    /// Draws a part of what can be seen. `before` is the size and the place to go back to.
    fn shoot(
        self: &Rc<Self>,
        tab: &Rc<Tab>,
        asker: &Asker,
        clip: Option<(f64, f64, f64, f64)>,
        params: Value,
        before: Option<(f64, f64, f64, f64)>,
    ) {
        let rect = clip.map(|(x, y, width, height)| {
            let origin = Point2D::<f32, servo::CSSPixel>::new(x as f32, y as f32);
            let size = Size2D::<f32, servo::CSSPixel>::new(width as f32, height as f32);
            Rect::new(origin, size).to_box2d().into()
        });
        let (tabs, asker, id) = (self.clone(), asker.clone(), tab.page.id());
        self.is_frame_ready.set(true);
        tab.page.take_screenshot(rect, move |result| {
            let answer = match result {
                Ok(picture) => encode(picture, &params),
                Err(error) => Err(Failure::new(format!("Unable to capture screenshot: {error:?}"))),
            };
            let Some((width, height, left, top)) = before else {
                return tabs.answer(&asker, answer);
            };
            let after = tabs.clone();
            tabs.later.borrow_mut().push(Box::new(move || {
                after.resize_to((width, height));
                let Some(tab) = after.find(id) else { return after.answer(&asker, answer) };
                let place = json!({ "x": left, "y": top });
                tab.inspector.call(id, "Page.scrollTo", place, move |_| after.answer(&asker, answer));
            }));
        });
    }

    fn resize(&self, width: f64, height: f64) {
        self.size.set(Some((width, height)));
        self.resize_to((width, height));
    }

    fn resize_to(&self, (width, height): (f64, f64)) {
        let scale = f64::from(self.scale.get());
        let length = |length: f64| (length * scale).round().clamp(1., LARGEST_PICTURE) as u32;
        match &self.machine.front {
            Front::Window(window) => {
                let _ = window.window.request_inner_size(LogicalSize::new(width, height));
            }
            Front::Hidden(_) => {
                for tab in self.open.borrow().iter() {
                    tab.page.resize(PhysicalSize::new(length(width), length(height)));
                }
                self.is_frame_ready.set(true);
            }
        }
    }

    // Input.*

    fn act_with_input(
        self: &Rc<Self>,
        tab: &Rc<Tab>,
        asker: &Asker,
        name: &str,
        params: &Value,
    ) -> Option<Answer> {
        let given = match GivenInput::new(name, params, &self.fingers) {
            Ok(Some(given)) => given,
            Ok(None) => return Some(nothing()),
            Err(failure) => return Some(Err(failure)),
        };
        self.waiting.borrow_mut().push_back(Input {
            asker: asker.clone(),
            tab: tab.page.id(),
            events: given.events,
            modifiers: given.modifiers,
            drawing: given.drawing,
        });
        None
    }

    // The rest

    fn emulate(&self, tab: &Tab, name: &str, params: &Value) -> Answer {
        match name {
            "setDeviceMetricsOverride" => {
                let (width, height) = (number(params, "width"), number(params, "height"));
                let scale = number(params, "deviceScaleFactor") as f32;
                if is_set(params, "mobile") {
                    return Err(not_yet("the layout of phones"));
                }
                if scale > 0. && scale != self.scale.get() {
                    self.set_scale(scale.clamp(0.25, 8.));
                }
                if width > 0. && height > 0. {
                    self.resize(width, height);
                }
                nothing()
            }
            "setEmulatedMedia" => {
                let features = params["features"].as_array().cloned().unwrap_or_default();
                for feature in features {
                    let value = text(&feature, "value").unwrap_or_default();
                    match (text(&feature, "name").unwrap_or_default(), value) {
                        ("prefers-color-scheme", "dark") => tab.page.notify_theme_change(Theme::Dark),
                        ("prefers-color-scheme", _) => tab.page.notify_theme_change(Theme::Light),
                        (_, "" | "no-preference" | "none") => {}
                        (name, _) => return Err(not_yet(name)),
                    }
                }
                match text(params, "media").unwrap_or_default() {
                    "" | "screen" => nothing(),
                    _ => Err(not_yet("the look of printed pages")),
                }
            }
            "setGeolocationOverride" if params.get("latitude").is_some() => {
                Err(not_yet("another place on earth"))
            }
            "setUserAgentOverride" if text(params, "userAgent").is_some_and(|agent| !agent.is_empty()) => {
                Err(not_yet("another user agent"))
            }
            "setUserAgentOverride" if text(params, "acceptLanguage").is_some() => {
                Err(not_yet("another language"))
            }
            "setLocaleOverride" if params.get("locale").is_some() => Err(not_yet("another language")),
            "setTimezoneOverride" if text(params, "timezoneId").is_some_and(|zone| !zone.is_empty()) => {
                Err(not_yet("another time zone"))
            }
            "setScriptExecutionDisabled" if is_set(params, "value") => {
                Err(not_yet("pages without scripts"))
            }
            "setTouchEmulationEnabled" if is_set(params, "enabled") => {
                Err(not_yet("pages that believe there is a touchscreen"))
            }
            // The page in front always has the focus.
            "setFocusEmulationEnabled" | "clearDeviceMetricsOverride" | "setGeolocationOverride"
            | "clearGeolocationOverride" | "setUserAgentOverride" | "setLocaleOverride"
            | "setTimezoneOverride" | "setScriptExecutionDisabled" | "setTouchEmulationEnabled"
            | "setEmitTouchEventsForMouse" | "setDefaultBackgroundColorOverride"
            | "setScrollbarsHidden" => nothing(),
            _ => Err(Failure::unknown_method(&format!("Emulation.{name}"))),
        }
    }

    fn set_files(
        self: &Rc<Self>,
        tab: &Rc<Tab>,
        asker: &Asker,
        mut params: Value,
    ) -> Option<Answer> {
        if !self.allows_files {
            let message = "Start Sanderling with --allow-files to choose files for pages";
            return Some(Err(Failure::new(message)));
        }
        let mut files = Vec::new();
        for path in params["files"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let path = PathBuf::from(path);
            let read = || -> std::io::Result<Value> {
                let known = std::fs::metadata(&path)?;
                if !known.is_file() || known.len() > LARGEST_FILE {
                    return Err(std::io::Error::other("it is no file, or too large"));
                }
                let modified = (known.modified().ok())
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
                Ok(json!({
                    "name": path.file_name().unwrap_or_default().to_string_lossy(),
                    "type": mime_guess::from_path(&path).first_raw().unwrap_or_default(),
                    "modified": modified.map_or(0, |time| time.as_millis() as u64),
                    "data": BASE64_STANDARD.encode(std::fs::read(&path)?),
                }))
            };
            match read() {
                Ok(file) => files.push(file),
                Err(error) => return Some(Err(Failure::new(format!("File cannot be read: {error}")))),
            }
        }
        params["files"] = files.into();
        self.ask(tab, asker, "DOM.setFiles", params);
        None
    }
}

/// What a method of `Input` stands for.
pub(crate) struct GivenInput {
    pub events: Vec<InputEvent>,
    pub modifiers: Modifiers,
    /// None if it does not matter where things are.
    pub drawing: Option<Drawing>,
}

impl GivenInput {
    /// None if there is nothing to do. `fingers` is where they touch the page.
    pub fn new(
        name: &str,
        params: &Value,
        fingers: &RefCell<Vec<Value>>,
    ) -> Result<Option<Self>, Failure> {
        let kind = text(params, "type").unwrap_or_default();
        let bits = params["modifiers"].as_u64().unwrap_or_default();
        let mut modifiers = Modifiers::empty();
        for (bit, modifier) in [
            (1, Modifiers::ALT),
            (2, Modifiers::CONTROL),
            (4, Modifiers::META),
            (8, Modifiers::SHIFT),
        ] {
            modifiers.set(modifier, bits & bit != 0);
        }
        let point = |params: &Value| {
            Point2D::<f32, servo::CSSPixel>::new(number(params, "x") as f32, number(params, "y") as f32)
        };
        let mut needs_place = true;
        let events = match name {
            "dispatchMouseEvent" => {
                let button = match text(params, "button").unwrap_or_default() {
                    "middle" => MouseButton::Auxiliary,
                    "right" => MouseButton::Secondary,
                    "back" => MouseButton::Back,
                    "forward" => MouseButton::Forward,
                    _ => MouseButton::Primary,
                };
                let point = servo::WebViewPoint::Page(point(params));
                let press = |action| InputEvent::MouseButton(MouseButtonEvent::new(action, button, point));
                match kind {
                    "mouseMoved" => vec![InputEvent::MouseMove(MouseMoveEvent::new(point))],
                    "mousePressed" => vec![press(MouseButtonAction::Down)],
                    "mouseReleased" => {
                        needs_place = false;
                        vec![press(MouseButtonAction::Up)]
                    }
                    "mouseWheel" => {
                        let delta = WheelDelta {
                            x: -number(params, "deltaX"),
                            y: -number(params, "deltaY"),
                            z: 0.,
                            mode: WheelMode::DeltaPixel,
                        };
                        vec![InputEvent::Wheel(WheelEvent::new(delta, point, modifiers))]
                    }
                    _ => return Err(Failure::new("Unexpected event type")),
                }
            }
            "dispatchTouchEvent" => {
                let mut points: Vec<_> = params["touchPoints"].as_array().cloned().unwrap_or_default();
                let kind = match kind {
                    "touchStart" => TouchEventType::Down,
                    "touchMove" => TouchEventType::Move,
                    "touchEnd" => TouchEventType::Up,
                    "touchCancel" => TouchEventType::Cancel,
                    _ => return Err(Failure::new("Unexpected event type")),
                };
                // An end does not say where. It is where the finger was.
                if points.is_empty() {
                    points = fingers.take();
                } else {
                    fingers.replace(points.clone());
                }
                let touch = |(index, place): (usize, &Value)| {
                    let id = place["id"].as_f64().map_or(index as i32, |id| id as i32);
                    let point = servo::WebViewPoint::Page(point(place));
                    InputEvent::Touch(TouchEvent::new(kind, TouchId(id), point, TouchPointerType::Touch))
                };
                points.iter().enumerate().map(touch).collect()
            }
            "dispatchKeyEvent" => {
                needs_place = false;
                key_event(kind, params, modifiers)?
            }
            "insertText" => {
                needs_place = false;
                let given = text(params, "text").unwrap_or_default().to_owned();
                vec![InputEvent::Ime(ImeEvent::Commit(given))]
            }
            "setIgnoreInputEvents" | "setInterceptDrags" => {
                let is_on = is_set(params, "ignore") || is_set(params, "enabled");
                return if is_on { Err(not_yet("taking over drags")) } else { Ok(None) };
            }
            _ => return Err(Failure::unknown_method(&format!("Input.{name}"))),
        };
        let drawing = needs_place.then(Drawing::default);
        Ok(Some(Self { events, modifiers, drawing }))
    }
}

pub(crate) fn encode(picture: image::RgbaImage, params: &Value) -> Answer {
    let mut bytes = Cursor::new(Vec::new());
    let quality = params["quality"].as_u64().unwrap_or(80).clamp(1, 100) as u8;
    let result = match text(params, "format") {
        Some("jpeg") => {
            let picture = image::DynamicImage::ImageRgba8(picture).into_rgb8();
            let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality);
            picture.write_with_encoder(encoder)
        }
        Some("webp") => return Err(not_yet("pictures as WebP")),
        _ => {
            use image::codecs::png::{CompressionType, FilterType, PngEncoder};
            let encoder = PngEncoder::new_with_quality(&mut bytes, CompressionType::Fast, FilterType::Sub);
            picture.write_with_encoder(encoder)
        }
    };
    match result {
        Ok(()) => Ok(json!({ "data": BASE64_STANDARD.encode(bytes.into_inner()) })),
        Err(error) => Err(Failure::new(format!("Unable to capture screenshot: {error}"))),
    }
}

fn key_event(kind: &str, params: &Value, modifiers: Modifiers) -> Result<Vec<InputEvent>, Failure> {
    let state = match kind {
        "keyDown" | "rawKeyDown" => KeyState::Down,
        "keyUp" => KeyState::Up,
        // The letter for a `rawKeyDown` that came before.
        "char" => {
            let given = text(params, "text").unwrap_or_default();
            if given.is_empty() || given == "\r" {
                return Ok(Vec::new());
            }
            return Ok(vec![InputEvent::Ime(ImeEvent::Commit(given.to_owned()))]);
        }
        _ => return Err(Failure::new("Unexpected event type")),
    };
    let name = text(params, "key").unwrap_or_default();
    let given = text(params, "text").unwrap_or_default();
    // Some programs only say which text comes of it.
    let name = match (name, given) {
        ("", "\r") => "Enter",
        ("", given) => given,
        (name, _) => name,
    };
    let key: Key = name.parse().unwrap_or(Key::Named(servo::NamedKey::Unidentified));
    let code: Code = text(params, "code").and_then(|code| code.parse().ok()).unwrap_or(Code::Unidentified);
    let location = match params["location"].as_u64() {
        Some(1) => Location::Left,
        Some(2) => Location::Right,
        Some(3) => Location::Numpad,
        _ if is_set(params, "isKeypad") => Location::Numpad,
        _ => Location::Standard,
    };
    let repeats = is_set(params, "autoRepeat");
    Ok(vec![InputEvent::Keyboard(KeyboardEvent::new_without_event(
        state, key, code, location, modifiers, repeats, false,
    ))])
}

/// Keeps the pages from holding on to themselves through the engine.
struct Delegate(Rc<Tabs>);

impl WebViewDelegate for Delegate {
    fn screen_geometry(&self, _: WebView) -> Option<ScreenGeometry> {
        let size = self.0.machine.context.size();
        let size = DeviceIntSize::new(size.width as i32, size.height as i32);
        let length = |length: i32| (length as f32 * self.0.scale.get()).round() as i32;
        let screen = DeviceIntSize::new(
            length(HIDDEN_SCREEN.0).max(size.width),
            length(HIDDEN_SCREEN.1).max(size.height),
        );
        Some(ScreenGeometry {
            size: screen,
            available_size: screen,
            window_rect: DeviceIntRect::from_origin_and_size(DeviceIntPoint::new(0, 0), size),
        })
    }

    fn notify_new_frame_ready(&self, page: WebView) {
        if self.0.selected.get() == Some(page.id()) {
            self.0.is_frame_ready.set(true);
        }
    }

    fn notify_url_changed(&self, page: WebView, _: Url) {
        // A page can change its own address. Its script knows whether it is that.
        if let Some(tab) = self.0.find(page.id())
            && tab.told.borrow().is_some()
        {
            tab.inspector.call(page.id(), "Page.checkAddress", json!({}), |_| {});
        }
    }

    fn notify_history_changed(&self, page: WebView, urls: Vec<Url>, current: usize) {
        if let Some(tab) = self.0.find(page.id()) {
            tab.history.replace((urls, current));
        }
    }

    fn notify_closed(&self, page: WebView) {
        capture::forget_watchers(page.id());
        self.0.close(page.id());
    }

    /// There is nobody to ask. Tests have cameras that are made up.
    fn request_capture(&self, page: WebView, request: CaptureRequest) {
        if !capture::answers_itself() {
            return;
        }
        if let Some(tab) = self.0.find(page.id()) {
            if matches!(request.wish, CaptureWish::Devices { .. }) {
                // Until the tab closes, which is enough for tests.
                self.0.machine.servo.set_capturing(page.id(), &request.origin, true);
            }
            capture::answer_alone(&mut tab.captures.borrow_mut(), page.url().as_ref(), request);
        }
    }

    fn request_capture_devices(&self, webview: WebView, request: CaptureDevicesRequest) {
        if capture::answers_itself() {
            capture::list_devices(webview.id(), request, |_| true);
        }
    }

    fn watch_capture_devices(&self, page: WebView, on_change: GenericCallback<()>) {
        if capture::answers_itself() && self.0.find(page.id()).is_some() {
            capture::watch(page.id(), on_change);
        }
    }

    fn capture_permission(&self, _: WebView, origin: ImmutableOrigin, _: CaptureKind) -> Option<bool> {
        Some(capture::answers_itself() && origin.is_potentially_trustworthy())
    }

    fn notify_crashed(&self, page: WebView, reason: String, _: Option<String>) {
        eprintln!("sanderling: a page has crashed: {reason}");
        if let Some(tab) = self.0.find(page.id()) {
            tab.has_crashed.set(true);
            self.0.pass_on();
            self.0.emit(&tab, "Inspector.targetCrashed", &json!({}));
            self.0.leave_inputs(page.id());
            for opening in tab.openings.take() {
                self.0.answer(&opening.asker, Err(Failure::new("Page crashed")));
            }
        }
    }

    fn notify_input_event_handled(&self, _: WebView, id: InputEventId, _: InputEventResult) {
        let waiting = self.0.inputs.borrow_mut().remove(&id);
        if let Some((_, asker)) = waiting {
            self.0.answer(&asker, nothing());
        }
    }

    fn request_navigation(&self, page: WebView, request: NavigationRequest) {
        if self.0.machine.requests.is_forbidden(&request.url) {
            return request.deny();
        }
        let tab = self.0.find(page.id());
        match tab.as_ref().map(|tab| tab.hold.borrow_mut()).as_deref_mut() {
            Some(Some(hold)) => hold.requests.push(request),
            _ => request.allow(),
        }
    }

    fn request_create_new(&self, parent: WebView, request: CreateNewWebViewRequest) {
        if self.0.open.borrow().len() >= MOST_TABS {
            return;
        }
        let opener = self.0.find(parent.id()).map(|tab| tab.target.clone());
        self.0.add(|context| request.builder(context), opener);
    }

    fn show_embedder_control(&self, page: WebView, control: EmbedderControl) {
        let Some(tab) = self.0.find(page.id()) else { return };
        match control {
            EmbedderControl::SimpleDialog(dialog) => {
                // Without somebody who could answer it, the page would stand still for ever.
                let is_seen = (self.0.sessions.borrow().values())
                    .any(|session| session.tab == page.id() && session.domains.contains("Page"));
                if !is_seen {
                    return dialog.dismiss();
                }
                let params = dialog_event(&page, &dialog, &tab.target);
                tab.dialog.replace(Some(dialog));
                self.0.pass_on();
                self.0.emit(&tab, "Page.javascriptDialogOpening", &params);
                // The click that led to it does not end before it is answered.
                self.0.leave_inputs(page.id());
            }
            EmbedderControl::FilePicker(picker) => {
                picker.dismiss();
                if !tab.intercepts_files.get() {
                    return;
                }
                for (frame, _) in tab.inspector.frames(page.id()) {
                    let (tabs, id) = (self.0.clone(), page.id());
                    let params = json!({ "frameId": frame });
                    tab.inspector.call(id, "DOM.takeClickedFileField", params, move |answer| {
                        if let (Ok(field), Some(tab)) = (answer, tabs.find(id))
                            && field.get("backendNodeId").is_some_and(|node| !node.is_null())
                        {
                            let many = is_set(&field, "isMultiple");
                            let mode = if many { "selectMultiple" } else { "selectSingle" };
                            let params = json!({
                                "frameId": frame, "mode": mode, "backendNodeId": field["backendNodeId"],
                            });
                            tabs.pass_on();
                            tabs.emit(&tab, "Page.fileChooserOpened", &params);
                        }
                    });
                }
            }
            _ => {}
        }
    }

    fn handle_world_message(&self, page: WebView, message: WorldMessage, request: StringRequest) {
        match self.0.find(page.id()).filter(|_| message.world == inspect::WORLD) {
            Some(tab) => {
                // The request that a document came with is known before the document.
                tab.inspector.hear_network();
                tab.inspector.handle(&page, message, request);
            }
            None => request.failure("nobody listens".into()),
        }
    }

    fn handle_world_document_closed(&self, page: WebView, document: WorldDocumentId) {
        if let Some(tab) = self.0.find(page.id()) {
            tab.inspector.document_closed(document);
        }
    }

    fn show_console_message(&self, page: WebView, level: ConsoleLogLevel, message: String) {
        let Some(tab) = self.0.find(page.id()) else { return };
        let context = tab.inspector.main_context(page.id()).unwrap_or_default();
        self.0.pass_on();
        let (method, params) = console_event(level, &message, context);
        self.0.emit(&tab, method, &params);
    }
}

/// The parameters of `Page.javascriptDialogOpening`.
pub(crate) fn dialog_event(page: &WebView, dialog: &SimpleDialog, frame: &str) -> Value {
    let (kind, default) = match dialog {
        SimpleDialog::Alert(_) => ("alert", ""),
        SimpleDialog::Confirm(_) => ("confirm", ""),
        SimpleDialog::Prompt(prompt) => ("prompt", prompt.current_value()),
    };
    json!({
        "url": page.url().map(|url| url.to_string()).unwrap_or_default(),
        "frameId": frame,
        "message": dialog.message(),
        "type": kind,
        "hasBrowserHandler": false,
        "defaultPrompt": default,
    })
}

/// What `Runtime` says of a line on the console.
pub(crate) fn console_event(
    level: ConsoleLogLevel,
    message: &str,
    context: u64,
) -> (&'static str, Value) {
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0., |time| time.as_secs_f64() * 1000.);
    if let (ConsoleLogLevel::Error, Some(error)) = (level, thrown(message, context)) {
        let params = json!({ "timestamp": time, "exceptionDetails": error });
        return ("Runtime.exceptionThrown", params);
    }
    let kind = match level {
        ConsoleLogLevel::Log => "log",
        ConsoleLogLevel::Debug => "debug",
        ConsoleLogLevel::Info => "info",
        ConsoleLogLevel::Warn => "warning",
        ConsoleLogLevel::Error => "error",
        ConsoleLogLevel::Trace => "trace",
        ConsoleLogLevel::Dir => "dir",
        ConsoleLogLevel::Table => "table",
    };
    // The engine has made one text of it all.
    let params = json!({
        "type": kind,
        "args": [{ "type": "string", "value": message }],
        "executionContextId": context,
        "timestamp": time,
    });
    ("Runtime.consoleAPICalled", params)
}

/// The engine says of an error that nobody has caught: "Error at ADDRESS:LINE:COLUMN MESSAGE".
fn thrown(text: &str, context: u64) -> Option<Value> {
    let rest = text.strip_prefix("Error at ")?;
    // The address has no spaces, and the numbers are at its end.
    let (place, message) = rest.split_once(' ')?;
    let (place, column) = place.rsplit_once(':')?;
    let (url, line) = place.rsplit_once(':')?;
    let (line, column): (u32, u32) = (line.parse().ok()?, column.parse().ok()?);
    let message = message.strip_prefix("uncaught exception: ").unwrap_or(message);
    let class = message.split_once(": ").map(|(class, _)| class).filter(|class| class.ends_with("Error"));
    let described = match (class, message.is_empty()) {
        (Some(_), _) => message.to_owned(),
        (None, true) => "Error".to_owned(),
        (None, false) => format!("Error: {message}"),
    };
    Some(json!({
        "exceptionId": 1,
        "text": "Uncaught",
        "url": url,
        "lineNumber": line.saturating_sub(1),
        "columnNumber": column.saturating_sub(1),
        "executionContextId": context,
        "exception": {
            "type": "object",
            "subtype": "error",
            "className": class.unwrap_or("Error"),
            "description": format!("{described}\n    at {url}:{line}:{column}"),
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_say_where_they_are_from() {
        let error = thrown("Error at http://a.test:80/x.js:3:7 TypeError: no: way", 5).unwrap();
        assert_eq!(error["url"], "http://a.test:80/x.js");
        assert_eq!((&error["lineNumber"], &error["columnNumber"]), (&json!(2), &json!(6)));
        assert_eq!(error["exception"]["className"], "TypeError");
        assert!(thrown("Error at home", 5).is_none());
        assert!(thrown("something else", 5).is_none());
    }

    #[test]
    fn keys_are_understood() {
        let is_down = |params: Value| match key_event("keyDown", &params, Modifiers::empty()) {
            Ok(events) => match events.first() {
                Some(InputEvent::Keyboard(event)) => event.event.key.to_string(),
                _ => String::new(),
            },
            Err(_) => String::new(),
        };
        assert_eq!(is_down(json!({ "key": "a", "code": "KeyA", "text": "a" })), "a");
        assert_eq!(is_down(json!({ "key": "Enter" })), "Enter");
        assert_eq!(is_down(json!({ "text": "\r" })), "Enter");
        assert!(key_event("press", &json!({}), Modifiers::empty()).is_err());
    }
}
