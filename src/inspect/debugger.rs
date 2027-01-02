//! The debugger for the scripts of a tab, with the methods and events of Chrome's protocol.
//!
//! `Debugger.enable` only counts for pages that load afterwards, as they need a process whose
//! engine can stop scripts: reload the page after it. See `servo::debugging`. Of a frame from
//! another site and the page around it, both can stand still at once. Clients hear of one at a time.
//!
//! What the process of a page says is not to be trusted. It can only be wrong about itself.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::mpsc::Receiver;

use serde_json::{Value, json};
use servo::WebViewId;
use servo::debugging::{
    self, Action, Answer as PageAnswer, Heard, Location, Message, News, Order, Pause,
    PauseOnExceptions, Primitive, Property, Question, Reason, Remote, ScopeKind, Script,
    ScriptKind,
};

use super::{Answer, Failure};

type Done = Box<dyn FnOnce(Answer)>;

const MOST_SCRIPTS: usize = 50_000;
const MOST_BREAKPOINTS: usize = 1000;
const MOST_FRAMES: usize = 200;
/// Of one object. The engine gives fewer.
const MOST_PROPERTIES: usize = 10_000;
const LONGEST_SOURCE: usize = 64 * 1024 * 1024;
const LONGEST_NAME: usize = 8 * 1024;
const LONGEST_VALUE: usize = 2 * 1024 * 1024;
/// How many messages are read at once. The rest wakes the event loop again.
const MOST_MESSAGES: usize = 5000;
/// What the ids of objects begin with that belong to a pause.
const OBJECT: &str = "debugger:";

#[derive(Default)]
pub struct Debugger {
    tabs: RefCell<HashMap<WebViewId, Tab>>,
    last_number: Cell<u32>,
}

struct Tab {
    heard: Receiver<Heard>,
    /// How many clients have enabled it.
    users: usize,
    breakpoints: Vec<Breakpoint>,
    /// By their numbers. There can be one that is still loading, and some that were left.
    pages: BTreeMap<u64, Page>,
    /// The one that clients hear of.
    current: u64,
    shown: Option<u64>,
    calls: HashMap<u64, Call>,
    last_call: u64,
}

struct Breakpoint {
    number: u32,
    id: String,
}

#[derive(Default)]
struct Page {
    processes: HashSet<u64>,
    /// The event of each, in the order in which they came.
    scripts: Vec<Value>,
    /// The first one is what clients hear of.
    pauses: VecDeque<Paused>,
}

struct Paused {
    process: u64,
    number: u32,
    event: Value,
}

struct Call {
    process: u64,
    /// Whether it is about a pause, and ends with it.
    is_for_pause: bool,
    done: Done,
}

/// What is to be done once nothing is borrowed any more.
enum Outcome {
    Event(&'static str, Value),
    Answer(Done, Answer),
}

impl Debugger {
    pub fn answers(method: &str, params: &Value) -> bool {
        method.starts_with("Debugger.")
            || matches!(method, "Runtime.getProperties" | "Runtime.releaseObject")
                && (params["objectId"].as_str()).is_some_and(|id| id.starts_with(OBJECT))
    }

    /// `done` is always called, mostly later.
    pub fn call(
        &self,
        tab: WebViewId,
        method: &str,
        params: &Value,
        done: impl FnOnce(Answer) + 'static,
    ) {
        let done: Done = Box::new(done);
        let answer = match method {
            "Debugger.enable" => {
                self.enable(tab);
                Ok(json!({ "debuggerId": "1" }))
            }
            "Debugger.disable" => {
                self.disable(tab);
                Ok(json!({}))
            }
            // Nothing is known of these, and nobody is worse off without.
            "Debugger.setAsyncCallStackDepth"
            | "Debugger.setBlackboxPatterns"
            | "Runtime.releaseObject" => Ok(json!({})),
            _ => match self.ask(tab, method, params) {
                Ok(Reply::Now(value)) => Ok(value),
                Ok(Reply::Later { process, is_for_pause, order }) => {
                    let mut tabs = self.tabs.borrow_mut();
                    let there = tabs.get_mut(&tab).expect("it was there just now");
                    there.last_call += 1;
                    let call = there.last_call;
                    there.calls.insert(call, Call { process, is_for_pause, done });
                    return debugging::tell(tab, Some(process), order(call));
                }
                Err(failure) => Err(failure),
            },
        };
        done(answer);
    }

    fn enable(&self, tab: WebViewId) {
        let mut tabs = self.tabs.borrow_mut();
        let there = tabs.entry(tab).or_insert_with(|| Tab {
            heard: debugging::start(tab),
            users: 0,
            breakpoints: Vec::new(),
            pages: BTreeMap::new(),
            current: 0,
            shown: None,
            calls: HashMap::new(),
            last_call: 0,
        });
        there.users += 1;
    }

    fn disable(&self, tab: WebViewId) {
        let mut tabs = self.tabs.borrow_mut();
        let Some(there) = tabs.get_mut(&tab) else { return };
        there.users = there.users.saturating_sub(1);
        if there.users == 0 {
            drop(tabs);
            self.stop(tab);
        }
    }

    /// Lets all scripts of the tab go on.
    pub fn stop(&self, tab: WebViewId) {
        let Some(gone) = self.tabs.borrow_mut().remove(&tab) else { return };
        debugging::stop(tab);
        for (_, call) in gone.calls {
            (call.done)(Err(Failure::new("The debugger was disabled")));
        }
    }

    /// Stops it in the other tabs.
    pub fn keep(&self, is_kept: impl Fn(WebViewId) -> bool) {
        if self.tabs.borrow().is_empty() {
            return;
        }
        let tabs: Vec<_> = self.tabs.borrow().keys().copied().collect();
        for tab in tabs.into_iter().filter(|tab| !is_kept(*tab)) {
            self.stop(tab);
        }
    }

    fn ask(&self, tab: WebViewId, method: &str, params: &Value) -> Result<Reply, Failure> {
        let mut tabs = self.tabs.borrow_mut();
        let there = tabs.get_mut(&tab).ok_or_else(|| Failure::new("Debugger agent is not enabled"))?;
        let now = |value| Ok(Reply::Now(value));
        let go = |there: &Tab, action| {
            let (process, pause) = there.pause()?;
            debugging::tell(tab, Some(process), Order::Go { pause, action });
            Ok(Reply::Now(json!({})))
        };
        match method {
            "Debugger.setBreakpointByUrl" => {
                let wanted = Wanted::from(params)?;
                let id = wanted.id();
                if there.breakpoints.iter().any(|it| it.id == id) {
                    return Err(Failure::new("Breakpoint at specified location already exists."));
                }
                if there.breakpoints.len() >= MOST_BREAKPOINTS {
                    return Err(Failure::new("There are too many breakpoints"));
                }
                let number = self.last_number.get().wrapping_add(1);
                self.last_number.set(number);
                there.breakpoints.push(Breakpoint { number, id: id.clone() });
                debugging::tell(tab, None, wanted.order(number));
                // `Debugger.breakpointResolved` tells of them.
                now(json!({ "breakpointId": id, "locations": [] }))
            }
            "Debugger.removeBreakpoint" => {
                let id = text(params, "breakpointId")?;
                if let Some(at) = there.breakpoints.iter().position(|it| it.id == id) {
                    let gone = there.breakpoints.remove(at);
                    debugging::tell(tab, None, Order::Clear(gone.number));
                }
                now(json!({}))
            }
            "Debugger.setPauseOnExceptions" => {
                let mode = match text(params, "state")? {
                    "none" => PauseOnExceptions::None,
                    "uncaught" => PauseOnExceptions::Uncaught,
                    "all" => PauseOnExceptions::All,
                    other => {
                        let message = format!("Unknown pause on exceptions mode: {other}");
                        return Err(Failure::new(message));
                    }
                };
                debugging::tell(tab, None, Order::Exceptions(mode));
                now(json!({}))
            }
            "Debugger.pause" => {
                let page = there.pages.get(&there.current);
                for process in page.into_iter().flat_map(|page| &page.processes) {
                    debugging::tell(tab, Some(*process), Order::Pause);
                }
                now(json!({}))
            }
            "Debugger.resume" => go(there, Action::Continue),
            "Debugger.stepInto" => go(there, Action::StepInto),
            "Debugger.stepOver" => go(there, Action::StepOver),
            "Debugger.stepOut" => go(there, Action::StepOut),
            "Debugger.getScriptSource" => {
                let [process, script] = numbers(text(params, "scriptId")?)
                    .ok_or_else(|| Failure::new("Invalid script id"))?;
                let is_there = there.pages.values().any(|page| page.processes.contains(&process));
                let script = u32::try_from(script).ok().filter(|_| is_there);
                let script = script.ok_or_else(|| Failure::new("No script for id"))?;
                Ok(Reply::later(process, false, move |call| Order::Source { call, script }))
            }
            "Debugger.evaluateOnCallFrame" => {
                let id = numbers(text(params, "callFrameId")?);
                let [process, pause, frame] = id.ok_or_else(|| Failure::new("Invalid call frame id"))?;
                let text = text(params, "expression")?.to_owned();
                let question = Question::Evaluate { frame: frame as u32, text };
                there.question(process, pause, question)
            }
            "Runtime.getProperties" => {
                let id = text(params, "objectId")?.strip_prefix(OBJECT).and_then(numbers);
                let [process, pause, object] =
                    id.ok_or_else(|| Failure::new("Invalid remote object id"))?;
                there.question(process, pause, Question::Properties(object as u32))
            }
            _ => Err(Failure::unknown_method(method)),
        }
    }

    /// Passes on what the pages have said. Call this after the engine has woken the event loop. It
    /// costs next to nothing while nothing is debugged.
    pub fn drain(&self, emit: impl Fn(WebViewId, &str, Value)) {
        if self.tabs.borrow().is_empty() {
            return;
        }
        let tabs: Vec<_> = self.tabs.borrow().keys().copied().collect();
        for tab in tabs {
            let mut outcomes = Vec::new();
            if let Some(there) = self.tabs.borrow_mut().get_mut(&tab) {
                let shown = debugging::shown(tab);
                if shown != there.shown {
                    there.shown = shown;
                    // Back to a page that was left, or to the one before after a failure.
                    if let Some(page) = shown.filter(|page| there.pages.contains_key(page)) {
                        there.change_page(page, &mut outcomes);
                    }
                }
                for _ in 0..MOST_MESSAGES {
                    let Ok(heard) = there.heard.try_recv() else { break };
                    if let Some(order) = there.hear(heard, &mut outcomes) {
                        debugging::tell(tab, Some(order.0), order.1);
                    }
                }
            }
            for outcome in outcomes {
                match outcome {
                    Outcome::Event(method, params) => emit(tab, method, params),
                    Outcome::Answer(done, answer) => done(answer),
                }
            }
        }
    }
}

enum Reply {
    Now(Value),
    Later { process: u64, is_for_pause: bool, order: Box<dyn FnOnce(u64) -> Order> },
}

impl Reply {
    fn later(process: u64, is_for_pause: bool, order: impl FnOnce(u64) -> Order + 'static) -> Self {
        Self::Later { process, is_for_pause, order: Box::new(order) }
    }
}

fn not_paused() -> Failure {
    Failure::new("Can only perform operation while paused.")
}

impl Tab {
    /// What clients know to stand still.
    fn pause(&self) -> Result<(u64, u32), Failure> {
        let pause = self.pages.get(&self.current).and_then(|page| page.pauses.front());
        pause.map(|pause| (pause.process, pause.number)).ok_or_else(not_paused)
    }

    fn question(&self, process: u64, pause: u64, question: Question) -> Result<Reply, Failure> {
        let (standing, number) = self.pause()?;
        if (process, pause) != (standing, u64::from(number)) {
            return Err(not_paused());
        }
        let order = move |call| Order::Ask { call, pause: number, question };
        Ok(Reply::later(process, true, order))
    }

    /// Has clients hear of another page from now on.
    fn change_page(&mut self, number: u64, outcomes: &mut Vec<Outcome>) {
        if number == self.current {
            return;
        }
        let before = self.pages.get(&self.current);
        if before.is_some_and(|page| !page.pauses.is_empty()) {
            outcomes.push(Outcome::Event("Debugger.resumed", json!({})));
        }
        outcomes.push(Outcome::Event("Runtime.executionContextsCleared", json!({})));
        self.current = number;
        let page = self.pages.entry(number).or_default();
        for script in &page.scripts {
            outcomes.push(Outcome::Event("Debugger.scriptParsed", script.clone()));
        }
        if let Some(pause) = page.pauses.front() {
            outcomes.push(Outcome::Event("Debugger.paused", pause.event.clone()));
        }
        self.forget_old_pages();
    }

    fn forget_old_pages(&mut self) {
        let current = self.current;
        self.pages.retain(|number, page| *number == current || !page.processes.is_empty());
    }

    /// May return an order for a process.
    fn hear(&mut self, heard: Heard, outcomes: &mut Vec<Outcome>) -> Option<(u64, Order)> {
        let Heard { session, process, news } = heard;
        let message = match news {
            News::Message(message) => message,
            News::Gone => {
                if let Some(page) = self.pages.get_mut(&session) {
                    page.processes.remove(&process);
                }
                self.end_pause(session, process, outcomes);
                self.end_calls(process, false, "The page is gone", outcomes);
                self.forget_old_pages();
                return None;
            }
        };
        self.pages.entry(session).or_default().processes.insert(process);
        // The first word of a page that is loading, or a script that stands still in the one that
        // the user sees, while another one is still on its way.
        let is_seen = matches!(message, Message::Paused(_)) && self.shown == Some(session);
        if session > self.current || is_seen {
            self.change_page(session, outcomes);
        }
        let is_current = session == self.current;
        let page = self.pages.entry(session).or_default();
        match message {
            Message::Added(script) => {
                if page.scripts.len() < MOST_SCRIPTS {
                    let event = script_event(process, script);
                    page.scripts.push(event.clone());
                    if is_current {
                        outcomes.push(Outcome::Event("Debugger.scriptParsed", event));
                    }
                }
            }
            Message::Placed { breakpoint, location } => {
                let known = self.breakpoints.iter().find(|it| it.number == breakpoint);
                if let Some(known) = known.filter(|_| is_current) {
                    let location = location_value(process, location);
                    let params = json!({ "breakpointId": known.id, "location": location });
                    outcomes.push(Outcome::Event("Debugger.breakpointResolved", params));
                }
            }
            Message::Paused(pause) => {
                let number = pause.number;
                if !is_current {
                    // Nobody would see it.
                    let action = Action::Continue;
                    return Some((process, Order::Go { pause: number, action }));
                }
                // A script cannot stand still twice.
                self.end_pause(session, process, outcomes);
                let event = self.pause_event(process, pause);
                let page = self.pages.entry(session).or_default();
                page.pauses.push_back(Paused { process, number, event });
                if let [only] = page.pauses.make_contiguous() {
                    outcomes.push(Outcome::Event("Debugger.paused", only.event.clone()));
                }
            }
            Message::Resumed => {
                self.end_pause(session, process, outcomes);
                self.end_calls(process, true, "Can only perform operation while paused.", outcomes);
            }
            Message::Answer { call, result } => {
                // One process cannot answer for another.
                if self.calls.get(&call).is_some_and(|it| it.process == process)
                    && let Some(call) = self.calls.remove(&call)
                {
                    let answer = match result {
                        Ok(answer) => answer_value(process, self.pause().ok(), answer),
                        Err(message) => Err(Failure::new(cut(message, LONGEST_NAME))),
                    };
                    outcomes.push(Outcome::Answer(call.done, answer));
                }
            }
        }
        None
    }

    fn end_pause(&mut self, session: u64, process: u64, outcomes: &mut Vec<Outcome>) {
        let Some(page) = self.pages.get_mut(&session) else { return };
        let was_first = page.pauses.front().is_some_and(|pause| pause.process == process);
        page.pauses.retain(|pause| pause.process != process);
        if was_first && session == self.current {
            outcomes.push(Outcome::Event("Debugger.resumed", json!({})));
            if let Some(next) = page.pauses.front() {
                outcomes.push(Outcome::Event("Debugger.paused", next.event.clone()));
            }
        }
    }

    fn end_calls(&mut self, process: u64, only_for_pause: bool, why: &str, outcomes: &mut Vec<Outcome>) {
        let gone = self.calls.extract_if(|_, call| {
            call.process == process && (call.is_for_pause || !only_for_pause)
        });
        outcomes.extend(gone.map(|(_, call)| Outcome::Answer(call.done, Err(Failure::new(why)))));
    }

    fn pause_event(&self, process: u64, pause: Pause) -> Value {
        let number = pause.number;
        let id_of = |hit: &u32| {
            let known = self.breakpoints.iter().find(|it| it.number == *hit);
            known.map(|it| it.id.clone())
        };
        let reason = match pause.reason {
            Reason::Exception { .. } => "exception",
            Reason::Step => "step",
            Reason::Breakpoint | Reason::Pause | Reason::Statement => "other",
        };
        let frames = pause.frames.into_iter().take(MOST_FRAMES).enumerate().map(|(frame, it)| {
            let scopes = it.scopes.into_iter().take(1000).map(|(kind, object)| {
                json!({ "type": scope_name(kind), "object": remote_value(process, number, object) })
            });
            json!({
                "callFrameId": format!("{process}.{number}.{frame}"),
                "functionName": cut(it.function, LONGEST_NAME),
                "location": location_value(process, it.location),
                "url": cut(it.url, LONGEST_NAME),
                "scopeChain": scopes.collect::<Vec<_>>(),
                "this": remote_value(process, number, it.this),
            })
        });
        let mut event = json!({
            "callFrames": frames.collect::<Vec<_>>(),
            "reason": reason,
            "hitBreakpoints": pause.hits.iter().take(100).filter_map(id_of).collect::<Vec<_>>(),
        });
        if let Some(thrown) = pause.exception {
            let mut data = remote_value(process, number, thrown);
            data["uncaught"] = json!(matches!(pause.reason, Reason::Exception { uncaught: true }));
            event["data"] = data;
        }
        event
    }
}

/// Where a breakpoint is to be. Lines and columns count from 0 here.
#[derive(Debug, PartialEq)]
struct Wanted {
    url: String,
    line: u32,
    column: u32,
    condition: String,
}

impl Wanted {
    fn from(params: &Value) -> Result<Self, Failure> {
        let number = |name: &str| match &params[name] {
            Value::Null => Ok(None),
            value => (value.as_u64().and_then(|it| u32::try_from(it).ok()))
                .filter(|it| *it < u32::MAX)
                .map(Some)
                .ok_or_else(|| Failure::new(format!("Invalid parameters: {name}"))),
        };
        let line = number("lineNumber")?;
        Ok(Self {
            url: match params["url"].as_str() {
                Some(url) => url.to_owned(),
                None => return Err(Failure::new("Only breakpoints with a url are supported")),
            },
            line: line.ok_or_else(|| Failure::new("Invalid parameters: lineNumber"))?,
            column: number("columnNumber")?.unwrap_or(0),
            condition: params["condition"].as_str().unwrap_or_default().to_owned(),
        })
    }

    /// As in Chrome.
    fn id(&self) -> String {
        format!("1:{}:{}:{}", self.line, self.column, self.url)
    }

    fn order(self, id: u32) -> Order {
        Order::Break {
            id,
            url: self.url,
            line: self.line + 1,
            column: self.column + 1,
            condition: self.condition,
        }
    }
}

fn text<'a>(params: &'a Value, name: &str) -> Result<&'a str, Failure> {
    let found = params[name].as_str();
    found.ok_or_else(|| Failure::new(format!("Invalid parameters: {name}")))
}

/// Reads an id with so many numbers between dots.
fn numbers<const N: usize>(id: &str) -> Option<[u64; N]> {
    let mut found = [0; N];
    let mut parts = id.split('.');
    for number in &mut found {
        *number = parts.next()?.parse().ok()?;
    }
    parts.next().is_none().then_some(found)
}

fn cut(mut text: String, most: usize) -> String {
    if text.len() > most {
        text.truncate(text.floor_char_boundary(most));
        text.push('…');
    }
    text
}

fn script_event(process: u64, script: Script) -> Value {
    let kind = match script.kind {
        ScriptKind::Script => "script",
        ScriptKind::Module => "module",
        ScriptKind::Handler => "handler",
        ScriptKind::Eval => "eval",
    };
    json!({
        "scriptId": format!("{process}.{}", script.id),
        "url": cut(script.url, LONGEST_NAME),
        "startLine": script.start_line,
        "startColumn": 0,
        "endLine": script.end_line,
        "endColumn": 0,
        "executionContextId": process,
        "hash": "",
        "isModule": script.kind == ScriptKind::Module,
        "length": script.length,
        "scriptLanguage": "JavaScript",
        // Not in Chrome.
        "kind": kind,
    })
}

fn location_value(process: u64, location: Location) -> Value {
    json!({
        "scriptId": format!("{process}.{}", location.script),
        "lineNumber": location.line.saturating_sub(1),
        "columnNumber": location.column.saturating_sub(1),
    })
}

fn scope_name(kind: ScopeKind) -> &'static str {
    match kind {
        ScopeKind::Local => "local",
        ScopeKind::Closure => "closure",
        ScopeKind::Block => "block",
        ScopeKind::Catch => "catch",
        ScopeKind::With => "with",
        ScopeKind::Script => "script",
        ScopeKind::Eval => "eval",
        ScopeKind::Module => "module",
        ScopeKind::Global => "global",
    }
}

fn remote_value(process: u64, pause: u32, value: Remote) -> Value {
    const KINDS: [&str; 8] =
        ["undefined", "boolean", "number", "string", "symbol", "bigint", "function", "object"];
    let kind = KINDS.iter().find(|kind| **kind == value.kind).unwrap_or(&"object");
    let description = cut(value.description, LONGEST_VALUE);
    let mut result = json!({ "type": kind });
    if !value.subtype.is_empty() {
        result["subtype"] = cut(value.subtype, 100).into();
    }
    if !value.class.is_empty() {
        result["className"] = cut(value.class, LONGEST_NAME).into();
    }
    match value.value {
        Some(Primitive::Null) => result["value"] = Value::Null,
        Some(Primitive::Bool(it)) => result["value"] = it.into(),
        // These are not in JSON.
        Some(Primitive::Number(it)) if !it.is_finite() || it == 0. && it.is_sign_negative() => {
            let text = if it == 0. { "-0" } else { &description };
            result["unserializableValue"] = text.into();
        }
        Some(Primitive::Number(it)) if it.fract() == 0. && it.abs() < 9e15 => {
            result["value"] = (it as i64).into();
        }
        Some(Primitive::Number(it)) => result["value"] = it.into(),
        Some(Primitive::Text(it)) => result["value"] = cut(it, LONGEST_VALUE).into(),
        None if *kind == "bigint" => result["unserializableValue"] = description.clone().into(),
        None => {}
    }
    if !matches!(*kind, "undefined" | "string") {
        result["description"] = description.into();
    }
    if let Some(object) = value.object {
        result["objectId"] = format!("{OBJECT}{process}.{pause}.{object}").into();
    }
    result
}

fn answer_value(process: u64, pause: Option<(u64, u32)>, answer: PageAnswer) -> Answer {
    // Objects can only be asked about during the pause that they are from.
    let number = pause.filter(|(it, _)| *it == process).map_or(0, |(_, number)| number);
    let remote = |value| remote_value(process, number, value);
    Ok(match answer {
        PageAnswer::Source(source) if source.len() > LONGEST_SOURCE => {
            return Err(Failure::new("The script is too long"));
        }
        PageAnswer::Source(source) => json!({ "scriptSource": source }),
        PageAnswer::Value(value) => json!({ "result": remote(value) }),
        PageAnswer::Thrown(value) => {
            let thrown = remote(value);
            json!({
                "result": thrown,
                "exceptionDetails": {
                    "exceptionId": 1,
                    "text": "Uncaught",
                    "lineNumber": 0,
                    "columnNumber": 0,
                    "exception": thrown,
                },
            })
        }
        PageAnswer::Properties(found) => {
            let (inside, own): (Vec<_>, Vec<_>) =
                found.into_iter().take(MOST_PROPERTIES).partition(|it| it.is_internal);
            let property = |it: Property| {
                let mut result = json!({
                    "name": cut(it.name, LONGEST_NAME),
                    "enumerable": it.enumerable,
                    "configurable": it.configurable,
                    "isOwn": true,
                });
                if let Some(value) = it.value {
                    result["value"] = remote(value);
                    result["writable"] = it.writable.into();
                }
                if let Some(get) = it.get {
                    result["get"] = remote(get);
                }
                if let Some(set) = it.set {
                    result["set"] = remote(set);
                }
                result
            };
            let internal = |it: Property| {
                let value = it.value.map(remote);
                json!({ "name": cut(it.name, LONGEST_NAME), "value": value })
            };
            json!({
                "result": own.into_iter().map(property).collect::<Vec<_>>(),
                "internalProperties": inside.into_iter().map(internal).collect::<Vec<_>>(),
            })
        }
    })
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::sync::mpsc::sync_channel;

    use super::*;

    fn tab() -> Tab {
        Tab {
            heard: sync_channel(1).1,
            users: 1,
            breakpoints: vec![Breakpoint { number: 4, id: "1:2:0:a.js".into() }],
            pages: BTreeMap::new(),
            current: 0,
            shown: None,
            calls: HashMap::new(),
            last_call: 0,
        }
    }

    fn remote(kind: &str, value: Option<Primitive>, description: &str) -> Remote {
        Remote {
            kind: kind.into(),
            subtype: String::new(),
            class: String::new(),
            value,
            description: description.into(),
            object: None,
        }
    }

    fn added(id: u32) -> Message {
        let kind = ScriptKind::Script;
        Message::Added(Script { id, url: "a.js".into(), kind, start_line: 3, end_line: 9, length: 50 })
    }

    fn paused(number: u32) -> Message {
        let object = Remote { object: Some(6), ..remote("object", None, "Object") };
        let frame = debugging::Frame {
            function: "f".into(),
            location: Location { script: 5, line: 3, column: 1 },
            url: "a.js".into(),
            scopes: vec![(ScopeKind::Local, object)],
            this: remote("undefined", None, "undefined"),
        };
        Message::Paused(Pause {
            number,
            reason: Reason::Breakpoint,
            hits: vec![4, 99],
            exception: None,
            frames: vec![frame],
        })
    }

    /// The names of the events that follow, and the orders.
    fn hear(tab: &mut Tab, session: u64, process: u64, message: Message) -> (Vec<&'static str>, bool) {
        let mut outcomes = Vec::new();
        let heard = Heard { session, process, news: News::Message(message) };
        let order = tab.hear(heard, &mut outcomes);
        (names(outcomes), order.is_some())
    }

    fn names(outcomes: Vec<Outcome>) -> Vec<&'static str> {
        let name = |outcome| match outcome {
            Outcome::Event(name, _) => name,
            Outcome::Answer(done, answer) => {
                done(answer);
                "answer"
            }
        };
        outcomes.into_iter().map(name).collect()
    }

    #[test]
    fn one_pause_is_told_at_a_time() {
        const PAUSED: &str = "Debugger.paused";
        const RESUMED: &str = "Debugger.resumed";
        const CLEARED: &str = "Runtime.executionContextsCleared";
        let mut tab = tab();
        assert_eq!(hear(&mut tab, 1, 10, added(5)).0, [CLEARED, "Debugger.scriptParsed"]);
        assert_eq!(hear(&mut tab, 1, 10, paused(1)).0, [PAUSED]);
        assert!(hear(&mut tab, 1, 11, paused(1)).0.is_empty());
        assert_eq!(tab.pause().unwrap(), (10, 1));
        assert!(tab.question(11, 1, Question::Properties(0)).is_err());
        assert!(tab.question(10, 2, Question::Properties(0)).is_err());
        assert!(tab.question(10, 1, Question::Properties(0)).is_ok());

        // An answer from another process does not count, and the end of the pause ends the call.
        let answers = Rc::new(RefCell::new(Vec::new()));
        let known = answers.clone();
        let done: Done = Box::new(move |answer| known.borrow_mut().push(answer));
        tab.calls.insert(1, Call { process: 10, is_for_pause: true, done });
        let forged = Message::Answer { call: 1, result: Ok(PageAnswer::Source("x".into())) };
        assert!(hear(&mut tab, 1, 11, forged).0.is_empty());
        assert_eq!(hear(&mut tab, 1, 10, Message::Resumed).0, [RESUMED, PAUSED, "answer"]);
        assert!(answers.borrow()[0].is_err());
        assert_eq!(tab.pause().unwrap(), (11, 1));

        // Another page takes over, and pauses of the one before pass.
        assert_eq!(hear(&mut tab, 2, 12, added(5)).0, [RESUMED, CLEARED, "Debugger.scriptParsed"]);
        assert_eq!(hear(&mut tab, 1, 10, paused(2)), (vec![], true));
        // But not if that is what the user sees.
        tab.shown = Some(1);
        let (events, is_released) = hear(&mut tab, 1, 10, paused(3));
        assert!(!is_released && events.starts_with(&[CLEARED, "Debugger.scriptParsed"]), "{events:?}");
        assert!(events.ends_with(&[PAUSED]));

        let mut outcomes = Vec::new();
        for process in [10, 11, 12] {
            let session = if process == 12 { 2 } else { 1 };
            tab.hear(Heard { session, process, news: News::Gone }, &mut outcomes);
        }
        assert!(tab.pause().is_err());
        assert_eq!(tab.pages.keys().collect::<Vec<_>>(), [&1]);
    }

    #[test]
    fn pauses_look_as_in_chrome() {
        let Message::Paused(pause) = paused(3) else { unreachable!() };
        let event = tab().pause_event(7, pause);
        assert_eq!(event["hitBreakpoints"], json!(["1:2:0:a.js"]));
        let frame = &event["callFrames"][0];
        assert_eq!(frame["callFrameId"], "7.3.0");
        let location = json!({ "scriptId": "7.5", "lineNumber": 2, "columnNumber": 0 });
        assert_eq!(frame["location"], location);
        assert_eq!(frame["scopeChain"][0]["type"], "local");
        assert_eq!(frame["scopeChain"][0]["object"]["objectId"], "debugger:7.3.6");
        assert_eq!(numbers("7.3.6"), Some([7, 3, 6]));
        assert_eq!(numbers::<2>("7.3.6"), None);
        assert_eq!(numbers::<2>("7.x"), None);
    }

    #[test]
    fn values_look_as_in_chrome() {
        let value = |value| remote_value(1, 1, value);
        let number = |it: f64| value(remote("number", Some(Primitive::Number(it)), &it.to_string()));
        assert_eq!(number(3.)["value"].to_string(), "3");
        assert_eq!(number(0.5)["value"], 0.5);
        assert_eq!(number(f64::NAN)["unserializableValue"], "NaN");
        assert_eq!(number(-0.)["unserializableValue"], "-0");
        let text = value(remote("string", Some(Primitive::Text("a".into())), "a"));
        assert_eq!(text, json!({ "type": "string", "value": "a" }));
        // What a page's process makes up is not passed on.
        assert_eq!(value(remote("<b>", None, ""))["type"], "object");
        let long = value(remote("string", Some(Primitive::Text("é".repeat(LONGEST_VALUE))), ""));
        assert!(long["value"].as_str().unwrap().len() < LONGEST_VALUE + 10);
    }

    #[test]
    fn breakpoints_need_an_address_and_a_line() {
        let wanted = Wanted::from(&json!({ "url": "a.js", "lineNumber": 4 })).unwrap();
        assert_eq!(wanted.id(), "1:4:0:a.js");
        assert!(matches!(wanted.order(1), Order::Break { line: 5, column: 1, .. }));
        for wrong in [
            json!({ "url": "a.js" }),
            json!({ "urlRegex": "a", "lineNumber": 4 }),
            json!({ "url": "a.js", "lineNumber": -1 }),
            json!({ "url": "a.js", "lineNumber": u32::MAX }),
        ] {
            assert!(Wanted::from(&wrong).is_err(), "{wrong}");
        }
        assert!(Debugger::answers("Debugger.pause", &json!({})));
        assert!(Debugger::answers("Runtime.getProperties", &json!({ "objectId": "debugger:1.1.1" })));
        assert!(!Debugger::answers("Runtime.getProperties", &json!({ "objectId": "5" })));
    }
}
