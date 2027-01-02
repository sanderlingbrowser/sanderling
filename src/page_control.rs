//! What extensions control pages with, see `chrome.debugger` in `extensions/debugger.rs`: Chrome's
//! DevTools protocol for the tabs of the person's own windows. Most of it is answered by the same
//! parts as for programs that drive a browser of their own (`driver`, `inspect`).
//!
//! Here the person is at the same browser. So an extension gets at the page alone, and not at files,
//! the cookies of other sites, the network as a whole, or the frames of other extensions.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use euclid::{Point2D, Rect, Size2D};
use image::imageops::{self, FilterType};
use net::inspector::frame_of;
use sanderling::extensions::{Allows, ControlAnswer, ControlEvent, PageControl};
use serde_json::{Value, json};
use servo::{
    EventLoopWaker, InputEvent, InputEventId, Modifiers, MouseButtonAction, Servo, WebView,
    WebViewId,
};
use url::Url;

use crate::browser::Windows;
use crate::driver::{GivenInput, encode};
use crate::inspect::{Answer, Client, Event, Failure};
use crate::tabs::Tabs;

/// How long to wait before looking again for what nobody says when it comes.
const SHORT: Duration = Duration::from_millis(2);
/// How often a page that is not complete is asked for its picture again.
const PICTURE_PAUSE: Duration = Duration::from_millis(300);
/// How long an answer to an input waits for the page to handle it. A dialog keeps it from that.
const INPUT_LIMIT: Duration = Duration::from_secs(5);

/// How many requests of a page are remembered.
const MOST_REQUESTS: usize = 20_000;

/// What answers a method, if the page itself does.
type Done = Box<dyn FnOnce(Answer)>;

struct Session {
    page: WebView,
    tabs: Rc<Tabs>,
    allows: Allows,
    client: Client,
    /// The parts of the protocol whose events it wants.
    domains: RefCell<BTreeSet<String>>,
    /// The requests that it may know of.
    requests: RefCell<HashSet<String>>,
    has_lifecycle: Cell<bool>,
    fingers: RefCell<Vec<Value>>,
    /// Whether it has heard of the dialog that the page shows.
    knows_dialog: Cell<bool>,
    /// The pictures that it waits for, and when to remind the page of them.
    pictures: Cell<usize>,
    remind_at: Cell<Instant>,
    is_over: Cell<bool>,
}

/// Input that waits until what the page has changed is drawn.
struct Waiting {
    session: u64,
    given: GivenInput,
    done: Done,
}

pub struct Control {
    servo: Servo,
    windows: Rc<Windows>,
    waker: Box<dyn EventLoopWaker>,
    last: Cell<u64>,
    sessions: RefCell<HashMap<u64, Rc<Session>>>,
    waiting: RefCell<Vec<Waiting>>,
    /// The inputs that pages have not handled yet.
    inputs: RefCell<HashMap<InputEventId, (u64, Instant, Done)>>,
}

fn nothing() -> Answer {
    Ok(json!({}))
}

fn not_here(method: &str) -> Failure {
    Failure::new(format!("Sanderling does not let extensions use {method}"))
}

/// Takes the cookies out of the headers in an event: also those of other sites are in them, and
/// those that no script may see.
fn hide_cookies(event: &mut Value) {
    let Some(event) = event.as_object_mut() else {
        return;
    };
    for (name, value) in event {
        match (name.as_str(), value) {
            ("headers", Value::Object(headers)) => headers.retain(|name, _| {
                let hidden = ["cookie", "set-cookie", "set-cookie2", "proxy-authorization"];
                !hidden.iter().any(|it| name.eq_ignore_ascii_case(it))
            }),
            ("request" | "response" | "redirectResponse", part) => hide_cookies(part),
            _ => {}
        }
    }
}

fn number(params: &Value, name: &str) -> f64 {
    params[name]
        .as_f64()
        .filter(|number| number.is_finite())
        .unwrap_or_default()
}

impl Session {
    fn id(&self) -> WebViewId {
        self.page.id()
    }

    fn is_allowed(&self, address: &str) -> bool {
        // Frames without an address of their own are empty.
        address.is_empty() || Url::parse(address).is_ok_and(|url| (self.allows)(&url))
    }

    fn is_page_allowed(&self) -> bool {
        self.page.url().is_none_or(|url| (self.allows)(&url))
    }

    /// Whether what a call or an event names belongs to somebody else. What is not known does too,
    /// as it can have been in a frame that is gone.
    fn is_foreign(&self, params: &Value) -> bool {
        let inspector = &self.tabs.inspector;
        let is_foreign = |addresses: Vec<String>| addresses.iter().any(|it| !self.is_allowed(it));
        // The names of frames. One that is only just opening has no document yet, but an address.
        let named = [
            &params["frameId"],
            &params["parentFrameId"],
            &params["frame"]["id"],
            &params["frame"]["parentId"],
            &params["context"]["auxData"]["frameId"],
        ];
        let mut named = named.into_iter().filter_map(Value::as_str);
        if named.any(|frame| {
            inspector
                .addresses_around(self.id(), frame)
                .is_some_and(is_foreign)
        }) {
            return true;
        }
        if (params["frame"]["url"].as_str()).is_some_and(|address| !self.is_allowed(address)) {
            return true;
        }
        // Any of these decides which document is asked, also beside the name of another frame.
        let about = [
            "nodeId",
            "backendNodeId",
            "objectId",
            "contextId",
            "executionContextId",
        ];
        if about.iter().any(|name| {
            let id = &params[*name];
            let addresses = || inspector.addresses_for(self.id(), &json!({ *name: id }));
            !id.is_null() && addresses().is_none_or(is_foreign)
        }) {
            return true;
        }
        // Events name the node around others like this.
        let around = [&params["parentId"], &params["parentNodeId"]];
        around.into_iter().filter(|id| id.is_number()).any(|id| {
            let addresses = inspector.addresses_for(self.id(), &json!({ "nodeId": id }));
            addresses.is_none_or(is_foreign)
        })
    }

    /// Chrome lets an extension do nothing with a page while it has such a frame.
    fn has_foreign_frame(&self) -> bool {
        let frames = self.tabs.inspector.frames(self.id());
        frames.iter().any(|(_, address)| !self.is_allowed(address))
    }

    /// Whether an event of the network is the extension's to hear. Only the first one of a request
    /// says whose it is.
    fn may_hear(&self, method: &str, params: &Value) -> bool {
        let id = params["requestId"].as_str().unwrap_or_default();
        let mut requests = self.requests.borrow_mut();
        if !matches!(
            method,
            "Network.requestWillBeSent" | "Network.webSocketCreated"
        ) {
            return requests.contains(id);
        }
        let is_allowed = |address: &Value| address.as_str().is_some_and(|it| self.is_allowed(it));
        let url = match method {
            "Network.webSocketCreated" => None,
            _ => Some(&params["request"]["url"]),
        };
        let is_ours = params["frameId"].is_string()
            && is_allowed(&params["documentURL"])
            && url.is_none_or(is_allowed)
            && !self.is_foreign(params);
        if requests.len() >= MOST_REQUESTS {
            requests.clear();
        }
        match is_ours {
            true => requests.insert(id.to_owned()),
            false => requests.remove(id),
        };
        is_ours
    }

    fn is_wanted(&self, method: &str) -> bool {
        match method {
            "Page.lifecycleEvent" => self.has_lifecycle.get(),
            _ => {
                let domain = method.split('.').next().unwrap_or_default();
                self.domains.borrow().contains(domain)
            }
        }
    }

    /// What the page has said, and what Chrome says besides.
    fn take_events(&self) -> Vec<(String, Value)> {
        let own = frame_of(self.id());
        let mut told = Vec::new();
        for Event {
            method, mut params, ..
        } in self.client.take_events()
        {
            let may_hear = match method.split('.').next() {
                // See `call`.
                Some("Debugger") => false,
                Some("Network") => self.may_hear(&method, &params),
                // It says only that something is gone.
                _ if method == "Runtime.executionContextDestroyed" => true,
                _ => !self.is_foreign(&params),
            };
            if !may_hear {
                continue;
            }
            hide_cookies(&mut params);
            if matches!(
                method.as_str(),
                "Runtime.consoleAPICalled" | "Runtime.exceptionThrown"
            ) && self.has_foreign_frame()
            {
                // It is not known which frame has said it.
                continue;
            }
            let is_own = params["frameId"] == own.as_str();
            let more = match (method.as_str(), params["name"].as_str()) {
                ("Page.lifecycleEvent", Some("DOMContentLoaded")) if is_own => {
                    vec![(
                        "Page.domContentEventFired",
                        json!({ "timestamp": params["timestamp"] }),
                    )]
                }
                ("Page.lifecycleEvent", Some("load")) if is_own => vec![
                    (
                        "Page.loadEventFired",
                        json!({ "timestamp": params["timestamp"] }),
                    ),
                    ("Page.frameStoppedLoading", json!({ "frameId": own })),
                ],
                _ => Vec::new(),
            };
            told.push((method, params));
            told.extend(
                more.into_iter()
                    .map(|(method, params)| (method.to_owned(), params)),
            );
        }
        let dialog = self.tabs.dialogs.borrow().get(&self.id()).cloned();
        if dialog.is_some() != self.knows_dialog.replace(dialog.is_some()) {
            told.push(match dialog {
                Some(dialog) => ("Page.javascriptDialogOpening".into(), dialog),
                None => {
                    let accepted = self.tabs.accepted_dialogs.borrow_mut().remove(&self.id());
                    let params = json!({ "frameId": own, "result": accepted.is_some(), "userInput": accepted.unwrap_or_default() });
                    ("Page.javascriptDialogClosed".into(), params)
                }
            });
        }
        told.retain(|(method, _)| self.is_wanted(method));
        told
    }

    /// Shows the page. Otherwise nothing of it is drawn, and nothing of it can be hit.
    fn bring_to_front(&self) {
        if let Some(index) = self.tabs.index(self.id())
            && index != self.tabs.active_index()
        {
            self.tabs.activate(index);
        }
    }

    fn is_in_front(&self) -> bool {
        self.tabs.page().is_some_and(|page| page.id() == self.id())
    }
}

impl Control {
    pub fn new(servo: Servo, windows: Rc<Windows>, waker: Box<dyn EventLoopWaker>) -> Self {
        Self {
            servo,
            windows,
            waker,
            last: Cell::default(),
            sessions: RefCell::default(),
            waiting: RefCell::default(),
            inputs: RefCell::default(),
        }
    }

    fn act(&self, id: u64, session: &Rc<Session>, method: &str, mut params: Value, done: Done) {
        let (domain, name) = method.split_once('.').unwrap_or((method, ""));
        let inspector = &session.tabs.inspector;
        let page = session.id();
        let ask = |params, done: Done| inspector.call(page, method, params, done);
        match (domain, name) {
            (
                "Page" | "Runtime" | "DOM" | "CSS" | "Network" | "Performance" | "Log"
                | "Accessibility" | "Inspector",
                "enable",
            ) => {
                let is_new = session.domains.borrow_mut().insert(domain.to_owned());
                if is_new && domain == "Runtime" {
                    for context in inspector.contexts(page) {
                        inspector.emit_to(
                            &session.client,
                            "Runtime.executionContextCreated",
                            json!({ "context": context }),
                        );
                    }
                }
                match domain {
                    "DOM" | "CSS" | "Network" | "Performance" => ask(params, done),
                    _ => done(nothing()),
                }
            }
            (_, "disable") => {
                let was_on = session.domains.borrow_mut().remove(domain);
                match domain {
                    "DOM" | "CSS" | "Network" | "Performance" if was_on => ask(params, done),
                    _ => done(nothing()),
                }
            }
            ("Input", _) => {
                let given = match GivenInput::new(name, &params, &session.fingers) {
                    Ok(Some(given)) => given,
                    Ok(None) => return done(nothing()),
                    Err(failure) => return done(Err(failure)),
                };
                session.bring_to_front();
                self.waiting.borrow_mut().push(Waiting {
                    session: id,
                    given,
                    done,
                });
            }
            (
                "Emulation",
                "setFocusEmulationEnabled"
                | "clearDeviceMetricsOverride"
                | "setTouchEmulationEnabled"
                | "setEmitTouchEventsForMouse",
            ) => done(nothing()),
            ("Page", _) => self.act_on_page(session, name, params, done),
            ("Log", "clear")
            | (
                "Runtime",
                "discardConsoleEntries" | "runIfWaitingForDebugger" | "setAsyncCallStackDepth",
            )
            | ("Network", "setBypassServiceWorker") => done(nothing()),
            ("Network", "getCookies") => {
                // Of this page, and of no other address, such as those of its frames.
                let url = session
                    .page
                    .url()
                    .filter(|url| matches!(url.scheme(), "http" | "https"));
                let url = url.map(String::from);
                ask(json!({ "urls": Vec::from_iter(url) }), done)
            }
            ("Network", "getResponseBody" | "getRequestPostData")
                if !(params["requestId"].as_str())
                    .is_some_and(|id| session.requests.borrow().contains(id)) =>
            {
                done(Err(Failure::new("No resource with given identifier found")))
            }
            ("Network", "getResponseBody" | "getRequestPostData" | "setCacheDisabled") => {
                ask(params, done)
            }
            // They name files of the person's.
            ("DOM", "setFileInputFiles" | "setFiles" | "takeClickedFileField") => {
                done(Err(not_here(method)))
            }
            ("DOM", "getNodeForLocation") => {
                let frame = params["frameId"]
                    .as_str()
                    .map_or_else(|| frame_of(page), str::to_owned);
                ask(
                    params,
                    Box::new(move |answer| {
                        done(answer.map(|mut answer| {
                            answer["frameId"] = json!(frame);
                            answer
                        }));
                    }),
                );
            }
            ("DOM" | "CSS" | "Accessibility" | "Performance", _) => ask(params, done),
            ("Runtime", "addBinding" | "removeBinding" | "prepare") => done(Err(not_here(method))),
            ("Runtime", _) => ask(params, done),
            _ => done(Err(Failure::unknown_method(method))),
        }
    }

    fn act_on_page(&self, session: &Rc<Session>, name: &str, params: Value, done: Done) {
        let inspector = &session.tabs.inspector;
        let page = session.id();
        let own = frame_of(page);
        let answer = match name {
            "getFrameTree" | "getResourceTree" => match inspector.frame_tree(page) {
                Some(mut tree) => {
                    if name == "getResourceTree" {
                        tree["resources"] = json!([]);
                    }
                    Ok(json!({ "frameTree": tree }))
                }
                None => {
                    // The script that answers such things is only on its way into the page.
                    let (session, done) = (session.clone(), RefCell::new(Some(done)));
                    return inspector.call(page, "Page.getLayoutMetrics", json!({}), move |_| {
                        let tree = session.tabs.inspector.frame_tree(page);
                        let tree = tree.ok_or_else(|| Failure::new("The page is gone"));
                        if let Some(done) = done.take() {
                            done(tree.map(|tree| json!({ "frameTree": tree })));
                        }
                    });
                }
            },
            "setLifecycleEventsEnabled" => {
                let is_on = params["enabled"] == true;
                if is_on && !session.has_lifecycle.replace(is_on) {
                    for stage in inspector.stages(page) {
                        inspector.emit_to(&session.client, "Page.lifecycleEvent", stage);
                    }
                }
                session.has_lifecycle.set(is_on);
                nothing()
            }
            "navigate" => {
                let url = params["url"].as_str().and_then(|url| Url::parse(url).ok());
                let is_own = params["frameId"].as_str().is_none_or(|frame| frame == own);
                match url {
                    None => Err(Failure::new("Cannot navigate to invalid URL")),
                    Some(_) if !is_own => Err(not_here("Page.navigate for frames")),
                    Some(url) if !(session.allows)(&url) => {
                        Err(Failure::new("Cannot navigate to this URL"))
                    }
                    Some(url) => {
                        session.page.load(url);
                        Ok(json!({ "frameId": own }))
                    }
                }
            }
            "reload" => {
                session.page.reload();
                nothing()
            }
            "stopLoading" => {
                session.page.stop_loading();
                nothing()
            }
            "getNavigationHistory" => {
                let (urls, current) = session.tabs.history_of(page);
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
                let (urls, current) = session.tabs.history_of(page);
                match params["entryId"]
                    .as_u64()
                    .map(|id| id as usize)
                    .filter(|id| *id < urls.len())
                {
                    None => Err(Failure::new("No entry with passed id")),
                    Some(entry) => {
                        if entry < current {
                            session.page.go_back(current - entry);
                        } else if entry > current {
                            session.page.go_forward(entry - current);
                        }
                        nothing()
                    }
                }
            }
            "bringToFront" => {
                session.bring_to_front();
                nothing()
            }
            "handleJavaScriptDialog" => {
                if !session.tabs.dialogs.borrow().contains_key(&page) {
                    return done(Err(Failure::new("No dialog is showing")));
                }
                let text = params["promptText"].as_str().map(str::to_owned);
                session
                    .tabs
                    .answer_dialog(page, params["accept"] == true, text);
                nothing()
            }
            "captureScreenshot" => return self.capture(session, params, done),
            "getLayoutMetrics" | "createIsolatedWorld" => {
                return inspector.call(page, &format!("Page.{name}"), params, done);
            }
            "startScreencast" => Err(not_here("Page.startScreencast")),
            "stopScreencast" | "setInterceptFileChooserDialog" if params["enabled"] != true => {
                nothing()
            }
            _ => Err(Failure::unknown_method(&format!("Page.{name}"))),
        };
        done(answer);
    }

    /// A picture of what can be seen of the page, or of a part of that.
    fn capture(&self, session: &Rc<Session>, params: Value, done: Done) {
        session.bring_to_front();
        session.pictures.set(session.pictures.get() + 1);
        session.remind_at.set(Instant::now() + PICTURE_PAUSE);
        let taker = session.clone();
        let done: Done = Box::new(move |answer| {
            taker.pictures.set(taker.pictures.get() - 1);
            done(answer);
        });
        let taker = session.clone();
        let then = move |metrics: Answer| {
            let metrics = match metrics {
                Ok(metrics) => metrics,
                Err(failure) => return done(Err(failure)),
            };
            let view = &metrics["cssVisualViewport"];
            let size = (number(view, "clientWidth"), number(view, "clientHeight"));
            let clip = &params["clip"];
            let rect = clip.is_object().then(|| {
                let (left, top) = (
                    number(clip, "x") - number(view, "pageX"),
                    number(clip, "y") - number(view, "pageY"),
                );
                let (right, bottom) = (left + number(clip, "width"), top + number(clip, "height"));
                let (left, top) = (left.max(0.), top.max(0.));
                (
                    left,
                    top,
                    right.min(size.0) - left,
                    bottom.min(size.1) - top,
                )
            });
            if rect.is_some_and(|(_, _, width, height)| width < 1. || height < 1.) {
                return done(Err(Failure::new("Unable to capture screenshot")));
            }
            let scale = clip["scale"]
                .as_f64()
                .filter(|scale| *scale > 0.)
                .unwrap_or(1.)
                .clamp(0.05, 4.);
            let rect = rect.map(|(x, y, width, height)| {
                let origin = Point2D::<f32, servo::CSSPixel>::new(x as f32, y as f32);
                let size = Size2D::<f32, servo::CSSPixel>::new(width as f32, height as f32);
                Rect::new(origin, size).to_box2d().into()
            });
            let page = taker.page.clone();
            page.take_screenshot(rect, move |picture| {
                // Something else can show by now.
                if taker.is_over.get() || !taker.is_in_front() || !taker.is_page_allowed() {
                    return done(Err(Failure::new("The page is not in front any more")));
                }
                let answer = match picture {
                    Ok(mut picture) => {
                        if (scale - 1.).abs() > 0.001 {
                            let length =
                                |length: u32| (f64::from(length) * scale).round().max(1.) as u32;
                            let (width, height) =
                                (length(picture.width()), length(picture.height()));
                            picture =
                                imageops::resize(&picture, width, height, FilterType::Triangle);
                        }
                        encode(picture, &params)
                    }
                    Err(error) => Err(Failure::new(format!(
                        "Unable to capture screenshot: {error:?}"
                    ))),
                };
                done(answer);
            });
        };
        session
            .tabs
            .inspector
            .call(session.id(), "Page.getLayoutMetrics", json!({}), then);
    }

    /// Sends what waits and can be hit now.
    fn send_inputs(&self) {
        while let Some(mut next) = {
            let mut waiting = self.waiting.borrow_mut();
            (!waiting.is_empty()).then(|| waiting.remove(0))
        } {
            let session = self.sessions.borrow().get(&next.session).cloned();
            let Some(session) = session else {
                (next.done)(Err(Failure::new("Target closed")));
                continue;
            };
            let has_dialog = session.tabs.dialogs.borrow().contains_key(&session.id());
            if let Some(drawing) = &mut next.given.drawing
                && !has_dialog
                && !drawing.is_done(&self.servo, session.id())
            {
                self.waiting.borrow_mut().insert(0, next);
                return;
            }
            self.servo.set_held_modifiers(next.given.modifiers);
            let mut last = None;
            for event in next.given.events {
                let is_down = match &event {
                    InputEvent::MouseButton(button) => {
                        Some(button.action == MouseButtonAction::Down)
                    }
                    InputEvent::Keyboard(key) => Some(key.event.state == servo::KeyState::Down),
                    _ => None,
                };
                let id = session.page.notify_input_event(event);
                if let Some(is_down) = is_down.filter(|_| session.is_in_front()) {
                    // As in Chrome, this counts as the person's own click.
                    session.tabs.note_page_input(id, is_down, None);
                }
                last = Some(id);
            }
            self.servo.set_held_modifiers(Modifiers::empty());
            match last {
                Some(id) => {
                    let until = Instant::now() + INPUT_LIMIT;
                    self.inputs
                        .borrow_mut()
                        .insert(id, (next.session, until, next.done));
                }
                None => (next.done)(nothing()),
            }
        }
    }

    /// Lets go of those who wait for a page that will not answer.
    fn leave_inputs(&self) -> Option<Instant> {
        let now = Instant::now();
        let is_left = |_: &InputEventId, (session, until, _): &mut (u64, Instant, Done)| {
            let sessions = self.sessions.borrow();
            let has_dialog = sessions
                .get(session)
                .is_none_or(|session| session.tabs.dialogs.borrow().contains_key(&session.id()));
            *until <= now || has_dialog
        };
        let left: Vec<_> = self.inputs.borrow_mut().extract_if(is_left).collect();
        for (_, (_, _, done)) in left {
            done(nothing());
        }
        self.inputs
            .borrow()
            .values()
            .map(|(_, until, _)| *until)
            .min()
    }
}

impl PageControl for Control {
    fn start(&self, tab: WebViewId, allows: Allows) -> Result<u64, String> {
        let tabs = self.windows.list().into_iter().map(|(_, tabs)| tabs);
        let tabs = tabs
            .into_iter()
            .find(|tabs| tabs.has(tab))
            .ok_or("There is no such tab.")?;
        let page = tabs.webview(tab).ok_or("There is no such tab.")?;
        tabs.stay_awake(tab);
        tabs.inspector.network.set_waker(self.waker.clone_box());
        let client = tabs.inspector.watch(&page);
        // So that it says where the page goes.
        tabs.inspector
            .prepare(json!({ "scripts": [], "bindings": [] }));
        let id = self.last.get() + 1;
        self.last.set(id);
        let session = Session {
            page,
            tabs,
            allows,
            client,
            domains: RefCell::default(),
            requests: RefCell::default(),
            has_lifecycle: Cell::default(),
            fingers: RefCell::default(),
            knows_dialog: Cell::default(),
            pictures: Cell::default(),
            remind_at: Cell::new(Instant::now()),
            is_over: Cell::default(),
        };
        self.sessions.borrow_mut().insert(id, Rc::new(session));
        Ok(id)
    }

    fn end(&self, session: u64) {
        let Some(session) = self.sessions.borrow_mut().remove(&session) else {
            return;
        };
        session.is_over.set(true);
        let inspector = &session.tabs.inspector;
        for domain in session.domains.take() {
            if matches!(domain.as_str(), "DOM" | "CSS" | "Network" | "Performance") {
                inspector.call(
                    session.id(),
                    &format!("{domain}.disable"),
                    json!({}),
                    |_| {},
                );
            }
        }
        let tabs = session.tabs.clone();
        drop(session);
        tabs.inspector.hear_debugger();
        tabs.inspector.tidy_up();
    }

    fn call(
        &self,
        session: u64,
        method: &str,
        params: Value,
        done: Box<dyn FnOnce(ControlAnswer)>,
    ) {
        let done: Done = Box::new(move |answer| {
            done(
                answer
                    .map_err(|failure| json!({ "code": failure.code, "message": failure.message })),
            );
        });
        let id = session;
        let Some(session) = self.sessions.borrow().get(&id).cloned() else {
            return done(Err(Failure::new("Target closed")));
        };
        if method.ends_with(".disable") {
            return self.act(id, &session, method, json!({}), done);
        }
        if session.has_foreign_frame() {
            // In Chrome's words, which extensions look for.
            let text = "Cannot access a chrome-extension:// URL of different extension";
            return done(Err(Failure::new(text)));
        }
        // Frames can also be named by where they are from, and scripts that stand still by numbers
        // that say nothing of their frame. Extensions need neither.
        let is_by_origin = ["storageId", "storageKey", "securityOrigin"]
            .iter()
            .any(|name| !params[*name].is_null());
        let object = params["objectId"].as_str().unwrap_or_default();
        if method.starts_with("Debugger.") || object.starts_with("debugger:") || is_by_origin {
            return done(Err(not_here(method)));
        }
        if !session.is_page_allowed() || session.is_foreign(&params) {
            return done(Err(Failure::new("Cannot access contents of the page")));
        }
        // What comes back can be from a page that the extension may not see.
        let asker = session.clone();
        let done: Done = Box::new(move |answer| {
            let is_fine = !asker.is_over.get() && asker.is_page_allowed();
            done(if is_fine {
                answer
            } else {
                Err(Failure::new("Target closed"))
            });
        });
        self.act(id, &session, method, params, done);
    }

    fn target(&self, tab: WebViewId) -> String {
        frame_of(tab)
    }

    fn input_handled(&self, id: InputEventId) {
        let handled = self.inputs.borrow_mut().remove(&id);
        if let Some((_, _, done)) = handled {
            done(nothing());
        }
    }

    fn turn(&self) -> (Vec<ControlEvent>, Vec<u64>, Option<Instant>) {
        let now = Instant::now();
        let mut next = None;
        let mut soon = |at: Instant| next = Some(next.map_or(at, |next: Instant| next.min(at)));
        let mut sessions: Vec<_> = self
            .sessions
            .borrow()
            .iter()
            .map(|(id, it)| (*id, it.clone()))
            .collect();
        sessions.sort_by_key(|(id, _)| *id);
        let (mut events, mut lost) = (Vec::new(), Vec::new());
        for (id, session) in sessions {
            if !session.tabs.has(session.id()) || !session.is_page_allowed() {
                lost.push(id);
                continue;
            }
            session.tabs.inspector.hear_network();
            session.tabs.inspector.hear_debugger();
            let its = session.take_events().into_iter();
            events.extend(its.map(|(method, params)| ControlEvent {
                session: id,
                method,
                params,
            }));
            if session.pictures.get() > 0 {
                if session.remind_at.get() <= now {
                    // A page that nothing happens on does not look whether it has waited enough.
                    let params = json!({ "expression": "0" });
                    session
                        .tabs
                        .inspector
                        .call(session.id(), "Runtime.evaluate", params, |_| {});
                    session.remind_at.set(now + PICTURE_PAUSE);
                }
                soon(session.remind_at.get());
            }
        }
        self.send_inputs();
        if !self.waiting.borrow().is_empty() {
            soon(now + SHORT);
        }
        if let Some(at) = self.leave_inputs() {
            soon(at);
        }
        (events, lost, next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_have_no_cookies() {
        let mut event = json!({
            "requestId": "1",
            "headers": { "Cookie": "a=1", "accept": "*/*" },
            "request": { "url": "https://example.com/", "headers": { "cookie": "b=2" } },
            "response": { "headers": { "Set-Cookie": "c=3", "etag": "x" } },
            "redirectResponse": { "headers": { "set-cookie": "d=4" } },
        });
        hide_cookies(&mut event);
        let rest = json!({
            "requestId": "1",
            "headers": { "accept": "*/*" },
            "request": { "url": "https://example.com/", "headers": {} },
            "response": { "headers": { "etag": "x" } },
            "redirectResponse": { "headers": {} },
        });
        assert_eq!(event, rest);
    }
}
