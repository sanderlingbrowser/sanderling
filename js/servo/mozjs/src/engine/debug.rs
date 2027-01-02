/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! A runtime with a debugger. Whoever makes the runtime says before what is to hear of scripts and pauses ([`use_for_next_runtime`]). All others have
//! nothing of this.
//!
//! What looks at values here runs none of the page's code: getters are shown, not called, and proxies not asked.

use std::collections::HashMap;

use j8::executor as x;
use j8::compiler::DebugInfo;

use super::*;

pub use x::{Action, PauseOnExceptions, ScopeKind};

/// How much of one object is shown.
const MOST_PROPERTIES: usize = 2000;
/// How many objects can be asked for in one pause.
const MOST_OBJECTS: u32 = 200_000;
/// How many callers are told of. A page can have thousands.
const MOST_FRAMES: usize = 200;
const LONGEST_TEXT: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptKind {
    Script,
    Module,
    /// An event handler from an attribute. The text has more around it than the page says.
    Handler,
    Eval,
}

/// The text of a script. It can be read on any thread.
#[derive(Clone)]
pub struct ScriptText(f::ScriptText);

impl ScriptText {
    /// Without the empty lines before it (see [`Script::start_line`]).
    pub fn get(&self) -> String {
        let text = self.0.read();
        text[lines_before(&text)..].to_owned()
    }
}

fn lines_before(text: &str) -> usize {
    text.bytes().take_while(|&b| b == b'\n').count()
}

pub struct Script {
    pub id: u32,
    /// The address, which many scripts of a page share. Empty for some.
    pub file: String,
    pub kind: ScriptKind,
    /// Counts from 0.
    pub start_line: u32,
    pub end_line: u32,
    /// Of the text, in bytes.
    pub length: usize,
    pub text: ScriptText,
}

/// A place in a script. Lines and columns count from 1.
pub type Location = x::Location;

/// What the debugger wants, which is done before the next script runs.
#[derive(Clone, Debug)]
pub enum Order {
    /// The number is the caller's.
    Break { id: u32, file: String, line: u32, column: u32, condition: String },
    Clear(u32),
    ClearAll,
    Exceptions(PauseOnExceptions),
    /// At the next statement that runs.
    Pause,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reason {
    Breakpoint,
    Step,
    Pause,
    /// The statement `debugger`.
    Statement,
    Exception { uncaught: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Primitive {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
}

/// A value, as in Chrome's protocol.
#[derive(Clone, Debug, PartialEq)]
pub struct Remote {
    /// What `typeof` says.
    pub kind: &'static str,
    pub subtype: &'static str,
    pub class: String,
    pub value: Option<Primitive>,
    pub description: String,
    /// For [`Pause::properties`].
    pub object: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct Property {
    pub name: String,
    /// None for one with a getter or a setter.
    pub value: Option<Remote>,
    pub get: Option<Remote>,
    pub set: Option<Remote>,
    pub enumerable: bool,
    pub writable: bool,
    pub configurable: bool,
    /// Not one that scripts know, such as `[[Prototype]]`.
    pub is_internal: bool,
}

#[derive(Clone, Debug)]
pub struct CallFrame {
    pub function: String,
    pub location: Location,
    pub file: String,
    /// Innermost first, with an object that has the variables.
    pub scopes: Vec<(ScopeKind, Remote)>,
    pub this: Remote,
}

/// A script that stands still. What is asked for with it holds until it goes on.
pub trait Pause {
    fn reason(&self) -> Reason;
    /// The numbers of the breakpoints that were hit.
    fn hits(&self) -> &[u32];
    /// What was thrown.
    fn exception(&mut self) -> Option<Remote>;
    /// Innermost first.
    fn frames(&mut self) -> Vec<CallFrame>;
    /// Runs a script as if it were written in that frame. An error is what it throws.
    fn evaluate(&mut self, frame: usize, text: &str) -> Result<Remote, Remote>;
    fn properties(&mut self, object: u32) -> Result<Vec<Property>, String>;
    /// Does what [`Host::orders`] has.
    fn serve(&mut self);
}

/// Who debugs a runtime. Everything is called on its thread.
pub trait Host {
    /// Whether what runs in the current realm is the page's, and the page is to be debugged.
    fn is_wanted(&self) -> bool;
    /// What is to be done now. This is asked often.
    fn orders(&self) -> Vec<Order>;
    fn added(&self, script: Script);
    /// A breakpoint is in a script now.
    fn placed(&self, breakpoint: u32, location: Location);
    /// Returns once the script can go on.
    fn paused(&self, pause: &mut dyn Pause) -> Action;
    /// Whether a script that runs for [`Pause::evaluate`] is to be stopped. Asked after [`Nudge::nudge`].
    fn stops_evaluation(&self) -> bool;
    /// The runtime is there.
    fn started(&self, nudge: Nudge);
}

/// Has a busy runtime ask for its orders soon, from any thread.
#[derive(Clone)]
pub struct Nudge(f::IsolateHandle);

impl Nudge {
    pub fn nudge(&self) {
        self.0.interrupt();
    }
}

thread_local!(static NEXT: Cell<Option<Box<dyn Host>>> = const { Cell::new(None) });

/// The next runtime made on this thread that has no parent gets a debugger.
pub fn use_for_next_runtime(host: Box<dyn Host>) {
    NEXT.set(Some(host));
}

pub(crate) fn take_host() -> Option<Box<dyn Host>> {
    NEXT.take()
}

/// Has the runtime of this thread do its orders, while no script runs.
pub fn serve() {
    let Some(cx) = try_current() else { return };
    if let Some(hook) = cx.hook() {
        hook.serve(unsafe { &*cx.executor });
    }
}

struct Breakpoint {
    own: x::BreakpointId,
    id: u32,
    condition: String,
}

/// What the executor calls.
pub(crate) struct Hook {
    host: Box<dyn Host>,
    /// The scripts that were loaded, but have not run yet, and whether anybody may see them.
    notes: RefCell<HashMap<u32, (ScriptKind, bool)>>,
    breakpoints: RefCell<Vec<Breakpoint>>,
    is_evaluating: Cell<bool>,
    was_stopped: Cell<bool>,
    /// The page's own script has to end too.
    was_ended: Cell<bool>,
}

// SAFETY: the executor asks for this, but stays on the thread of its runtime, and so does this.
unsafe impl Sync for Hook {}

impl Cx {
    pub fn hook(&self) -> Option<&Hook> {
        unsafe { self.hook.as_ref() }
    }

    /// Says what a new script is before it runs.
    pub fn note_script(&self, main: f::FuncId, kind: ScriptKind) {
        if let Some(hook) = self.hook() {
            let is_wanted = hook.host.is_wanted();
            hook.notes.borrow_mut().insert(main.0 - j8::bytecode::Unit::MAIN, (kind, is_wanted));
        }
    }
}

impl Hook {
    pub fn new(host: Box<dyn Host>) -> Self {
        Self {
            host,
            notes: RefCell::default(),
            breakpoints: RefCell::default(),
            is_evaluating: Cell::new(false),
            was_stopped: Cell::new(false),
            was_ended: Cell::new(false),
        }
    }

    pub fn started(&self, handle: f::IsolateHandle) {
        self.host.started(Nudge(handle));
    }

    fn serve(&self, exe: &Executor<'_>) {
        for order in self.host.orders() {
            match order {
                Order::Break { id, file, line, column, condition } => {
                    let Some(made) = exe.set_breakpoint(&file, line, column) else { continue };
                    self.breakpoints.borrow_mut().push(Breakpoint { own: made.id, id, condition });
                    for location in made.locations {
                        self.host.placed(id, location);
                    }
                }
                Order::Clear(id) => self.clear(exe, |b| b.id == id),
                Order::ClearAll => self.clear(exe, |_| true),
                Order::Exceptions(mode) => exe.pause_on_exceptions(mode),
                Order::Pause => exe.pause(),
            }
        }
    }

    fn clear(&self, exe: &Executor<'_>, is_meant: impl Fn(&Breakpoint) -> bool) {
        for gone in self.breakpoints.borrow_mut().extract_if(.., |b| is_meant(b)) {
            exe.clear_breakpoint(gone.own);
        }
    }
}

/// In place of [`interrupted`](super::misc::interrupted) in a runtime with a debugger.
pub(crate) fn interrupted_with_debugger(a: &mut f::Scope<'_, '_>) {
    let cx = current();
    if let Some(hook) = cx.hook() {
        if !hook.is_evaluating.get() {
            hook.serve(unsafe { &*cx.executor });
        } else if hook.host.stops_evaluation() {
            hook.was_stopped.set(true);
            a.stop.request();
        }
        if asked_to_end(a) {
            hook.was_ended.set(true);
        }
    }
}

impl x::Debugger for Hook {
    fn entering(&self, exe: &Executor<'_>) {
        self.serve(exe);
    }

    fn loaded(&self, exe: &Executor<'_>, scripts: &[u32]) {
        for &id in scripts {
            let (kind, is_wanted) = match self.notes.borrow_mut().remove(&id) {
                Some(note) => note,
                None => (ScriptKind::Eval, self.host.is_wanted()),
            };
            let Some(text) = exe.script_text(id).filter(|_| is_wanted) else { continue };
            let start_line = lines_before(&text.read());
            let lines = text.read().bytes().filter(|&b| b == b'\n').count();
            self.host.added(Script {
                id,
                file: match kind {
                    ScriptKind::Eval => String::new(),
                    _ => exe.referrer(id),
                },
                kind,
                start_line: start_line as u32,
                end_line: lines as u32,
                length: text.len() - start_line,
                text: ScriptText(text),
            });
        }
    }

    fn placed(&self, id: x::BreakpointId, script: u32, line: u32, column: u32) {
        let id = self.breakpoints.borrow().iter().find(|b| b.own == id).map(|b| b.id);
        if let Some(id) = id {
            self.host.placed(id, Location { script, line, column });
        }
    }

    fn paused(&self, p: &mut x::Paused<'_, '_, '_, '_>) -> Action {
        if !self.host.is_wanted() {
            return Action::Ignore;
        }
        let mut hits = Vec::new();
        if let x::Reason::Breakpoint(ids) = p.reason() {
            let known = self.breakpoints.borrow();
            let found: Vec<_> = known.iter().filter(|b| ids.contains(&b.own)).map(|b| (b.id, b.condition.clone())).collect();
            drop(known);
            for (id, condition) in found {
                let is_met = condition.is_empty() || match self.evaluate(p, 0, &condition) {
                    Ok(v) => p.scope.to_boolean(v),
                    Err(_) => false,
                };
                if is_met {
                    hits.push(id);
                }
            }
            if hits.is_empty() {
                return Action::Ignore;
            }
        }
        self.host.paused(&mut Standing { hook: self, p, hits, objects: Vec::new() })
    }
}

impl Hook {
    /// An error is what was thrown, or None if the script was stopped.
    fn evaluate<'scope>(&self, p: &mut x::Paused<'_, 'scope, '_, '_>, frame: usize, text: &str) -> Result<f::Value<'scope>, Option<f::Value<'scope>>> {
        self.is_evaluating.set(true);
        self.was_stopped.set(false);
        self.was_ended.set(false);
        let result = p.evaluate(frame, text);
        self.is_evaluating.set(false);
        // Only what was asked about ends, not the page's own script. It may have been done already.
        let is_stopped = self.was_stopped.get() && !self.was_ended.get();
        let result = result.map_err(|e| p.scope.raise(e));
        if is_stopped {
            p.scope.stop.cancel();
        }
        result.map_err(|e| match e {
            f::Error::Exception => Some(p.scope.take_exception()),
            _ => None,
        })
    }
}

#[derive(Clone, Copy)]
enum Held<'scope> {
    Object(f::JsObject<'scope>),
    Scope { frame: usize, index: usize },
}

struct Standing<'s, 'r, 'scope, 'x, 'p> {
    hook: &'s Hook,
    p: &'s mut x::Paused<'r, 'scope, 'x, 'p>,
    hits: Vec<u32>,
    /// By their numbers. Nothing is collected until the script goes on.
    objects: Vec<Held<'scope>>,
}

fn cut(text: String) -> String {
    match text.len() > LONGEST_TEXT {
        true => format!("{}…", &text[..text.floor_char_boundary(LONGEST_TEXT)]),
        false => text,
    }
}

/// The time as `Date.prototype.toISOString` writes it.
fn date_text(time: f64) -> String {
    if !time.is_finite() || time.abs() > 8.64e15 {
        return "Invalid Date".into();
    }
    let time = time as i64;
    let (days, rest) = (time.div_euclid(86_400_000), time.rem_euclid(86_400_000));
    // Counts in years that begin in March, so that a leap day is the last one.
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day = days.rem_euclid(146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let date = day - (153 * month + 2) / 5 + 1;
    let (year, month) = (year + era * 400 + i64::from(month >= 10), if month < 10 { month + 3 } else { month - 9 });
    let (hour, minute, second) = (rest / 3_600_000, rest / 60_000 % 60, rest / 1000 % 60);
    format!("{year:04}-{month:02}-{date:02}T{hour:02}:{minute:02}:{second:02}.{:03}Z", rest % 1000)
}

impl<'scope> Standing<'_, '_, 'scope, '_, '_> {
    fn hold(&mut self, what: Held<'scope>) -> Option<u32> {
        let number = u32::try_from(self.objects.len()).ok().filter(|n| *n < MOST_OBJECTS)?;
        self.objects.push(what);
        Some(number)
    }

    /// The text of a property that is there as a plain value, also further up.
    fn text_of(&self, object: f::JsObject<'scope>, name: &str) -> Option<String> {
        let mut at = Some(object);
        for _ in 0..1000 {
            let o = at?;
            if let Some(found) = o.get_own(self.p.scope.mc, name) {
                return found.value()?.as_string().map(|s| s.to_string());
            }
            at = o.get().proto();
        }
        None
    }

    fn class_of(&self, object: f::JsObject<'scope>) -> String {
        // What scripts have of a window has no prototype of its own to look at.
        let context = self.p.scope.context;
        let is_window = f::ScopeLocal::ptr_eq(object, context.global_this());
        let mut at = if is_window { context.global } else { object }.get().proto();
        for _ in 0..1000 {
            let Some(o) = at else { break };
            let made_by = o.get_own(self.p.scope.mc, "constructor").and_then(|c| c.value()?.as_object());
            if let Some(name) = made_by.and_then(|c| c.get_own(self.p.scope.mc, "name")?.value()?.as_string()) {
                return name.to_string();
            }
            at = o.get().proto();
        }
        "Object".into()
    }

    fn remote(&mut self, v: f::Value<'scope>) -> Remote {
        let plain = |kind, value, description: String| Remote { kind, subtype: "", class: String::new(), value, description, object: None };
        match v.kind() {
            f::ValueKind::Undefined | f::ValueKind::Uninit => plain("undefined", None, "undefined".into()),
            f::ValueKind::Null => Remote { subtype: "null", ..plain("object", Some(Primitive::Null), "null".into()) },
            f::ValueKind::Bool(b) => plain("boolean", Some(Primitive::Bool(b)), b.to_string()),
            f::ValueKind::Number(n) => plain("number", Some(Primitive::Number(n)), self.p.scope.describe(v)),
            f::ValueKind::String(s) => {
                let text = cut(s.to_string());
                plain("string", Some(Primitive::Text(text.clone())), text)
            }
            f::ValueKind::Symbol(_) => plain("symbol", None, self.p.scope.describe(v)),
            f::ValueKind::BigInt(_) => plain("bigint", None, cut(self.p.scope.describe(v))),
            f::ValueKind::Object(o) => self.remote_object(o),
        }
    }

    fn remote_object(&mut self, o: f::JsObject<'scope>) -> Remote {
        use f::ObjectKind as K;
        let object = self.hold(Held::Object(o));
        let is_callable = o.get().is_callable();
        let class = if is_callable { "Function".into() } else { self.class_of(o) };
        let (mut subtype, mut description, mut frames) = ("", class.clone(), None);
        match &o.borrow().kind {
            K::Proxy(_) => (subtype, description) = ("proxy", "Proxy".into()),
            _ if is_callable => {
                let name = o.get_own(self.p.scope.mc, "name").and_then(|p| p.value()?.as_string());
                description = format!("function {}()", name.map(|n| n.to_string()).unwrap_or_default());
            }
            K::Array => (subtype, description) = ("array", format!("{class}({})", o.get().array_length().unwrap_or(0))),
            K::RegExp(r) => (subtype, description) = ("regexp", format!("/{}/{}", &**r.source, &**r.flags)),
            K::Date(time) => (subtype, description) = ("date", date_text(*time)),
            K::Error(at) => {
                subtype = "error";
                frames = Some(at.clone());
            }
            K::Promise { .. } => subtype = "promise",
            K::Map(c) => (subtype, description) = ("map", format!("{class}({})", c.entries().iter().flatten().count())),
            K::Set(c) => (subtype, description) = ("set", format!("{class}({})", c.entries().iter().flatten().count())),
            K::ArrayBuffer(_) => subtype = "arraybuffer",
            _ => {}
        }
        if let Some(frames) = frames {
            let name = self.text_of(o, "name").unwrap_or_else(|| class.clone());
            description = match self.text_of(o, "message").filter(|m| !m.is_empty()) {
                Some(message) => format!("{name}: {message}"),
                None => name,
            };
            description.push_str(&self.p.scope.stack_frames(&frames));
        } else if let Some((kind, _)) = f::Scope::typed_array(o) {
            (subtype, description) = ("typedarray", kind.name().into());
        }
        let kind = if is_callable { "function" } else { "object" };
        Remote { kind, subtype, class, value: None, description: cut(description), object }
    }

    fn internal(&mut self, name: impl Into<String>, value: f::Value<'scope>) -> Property {
        let value = Some(self.remote(value));
        Property { name: name.into(), value, get: None, set: None, enumerable: false, writable: false, configurable: false, is_internal: true }
    }

    fn variables(&mut self, frame: usize, index: usize) -> Vec<Property> {
        let Some(scope) = self.p.scopes(frame).into_iter().nth(index) else { return Vec::new() };
        let mut found: Vec<Property> = Vec::new();
        for (name, value) in scope.variables.into_iter().take(MOST_PROPERTIES) {
            let value = Some(self.remote(value));
            found.push(Property { name: name.into(), value, get: None, set: None, enumerable: true, writable: true, configurable: true, is_internal: false });
        }
        if let Some(object) = scope.object.and_then(|o| o.as_object()) {
            found.extend(self.properties_of(object).unwrap_or_default());
        }
        found
    }

    fn properties_of(&mut self, o: f::JsObject<'scope>) -> Result<Vec<Property>, String> {
        use f::ObjectKind as K;
        let mut inside: Vec<(String, f::Value<'scope>)> = Vec::new();
        let mut is_proxy = false;
        let name_of = |v: f::Value<'scope>| cut(self.p.scope.describe(v));
        let object = |o: Option<f::JsObject<'scope>>| o.map_or(f::Value::Null, Into::into);
        match &o.borrow().kind {
            K::Proxy(p) => {
                is_proxy = true;
                inside.push(("[[Target]]".into(), object(p.target)));
                inside.push(("[[Handler]]".into(), object(p.handler)));
            }
            K::Primitive(v) => inside.push(("[[PrimitiveValue]]".into(), *v)),
            K::Promise { state: f::Settled::Fulfilled(v) | f::Settled::Rejected(v), .. } => inside.push(("[[PromiseResult]]".into(), *v)),
            K::Map(c) => {
                let entries = c.entries().iter().flatten().take(MOST_PROPERTIES);
                inside.extend(entries.map(|(key, value)| (format!("[{}]", name_of(*key)), *value)));
            }
            K::Set(c) => {
                let entries = c.entries().iter().flatten().take(MOST_PROPERTIES).enumerate();
                inside.extend(entries.map(|(i, (key, _))| (format!("[{i}]"), *key)));
            }
            _ => {}
        }
        let mut found = Vec::new();
        if !is_proxy {
            let keys = self.checked(|a| a.first_property_keys(o, MOST_PROPERTIES))?;
            for key in keys {
                let Ok(Some(p)) = self.checked(|a| a.get_own_property(o, key.key())) else { continue };
                let name = match key {
                    f::PropertyKey::String(s) => cut(s.to_string()),
                    f::PropertyKey::Symbol(s) => self.p.scope.describe(s.into()),
                };
                let (mut value, mut get, mut set) = (None, None, None);
                match p.slot {
                    f::Slot::Data(v) => value = Some(self.remote(v)),
                    f::Slot::Accessor { get: g, set: s } => {
                        get = g.map(|g| self.remote(g.into()));
                        set = s.map(|s| self.remote(s.into()));
                    }
                }
                found.push(Property { name, value, get, set, enumerable: p.enumerable, writable: p.writable, configurable: p.configurable, is_internal: false });
            }
            if let Some(proto) = o.get().proto() {
                inside.push(("[[Prototype]]".into(), proto.into()));
            }
        }
        for (name, value) in inside {
            let property = self.internal(name, value);
            found.push(property);
        }
        Ok(found)
    }

    /// The error's text if there is one, and then none is left pending.
    fn checked<T>(&mut self, ask: impl FnOnce(&mut f::Scope<'scope, '_>) -> Result<T, f::Error>) -> Result<T, String> {
        ask(self.p.scope).map_err(|e| match self.p.scope.raise(e) {
            f::Error::Exception => {
                let thrown = self.p.scope.take_exception();
                self.p.scope.describe(thrown)
            }
            e => e.to_string(),
        })
    }
}

impl Pause for Standing<'_, '_, '_, '_, '_> {
    fn reason(&self) -> Reason {
        match self.p.reason() {
            x::Reason::Breakpoint(_) => Reason::Breakpoint,
            x::Reason::Step => Reason::Step,
            x::Reason::Pause => Reason::Pause,
            x::Reason::Statement => Reason::Statement,
            x::Reason::Exception { uncaught, .. } => Reason::Exception { uncaught: *uncaught },
        }
    }

    fn hits(&self) -> &[u32] {
        &self.hits
    }

    fn exception(&mut self) -> Option<Remote> {
        let x::Reason::Exception { value, .. } = *self.p.reason() else { return None };
        Some(self.remote(value))
    }

    fn frames(&mut self) -> Vec<CallFrame> {
        let sites = self.p.frames();
        let mut frames = Vec::new();
        for (frame, site) in sites.into_iter().enumerate().take(MOST_FRAMES) {
            let kinds: Vec<_> = self.p.scopes(frame).into_iter().map(|s| s.kind).collect();
            let mut scopes = Vec::new();
            for (index, kind) in kinds.into_iter().enumerate() {
                let object = self.hold(Held::Scope { frame, index });
                let description = "Object".to_owned();
                scopes.push((kind, Remote { kind: "object", subtype: "", class: "Object".into(), value: None, description, object }));
            }
            let this = self.p.this(frame).unwrap_or(f::Value::Undefined);
            let script = self.p.script(frame).unwrap_or(0);
            frames.push(CallFrame {
                function: site.function.into(),
                location: Location { script, line: site.line, column: site.column },
                file: site.script.into(),
                scopes,
                this: self.remote(this),
            });
        }
        frames
    }

    fn evaluate(&mut self, frame: usize, text: &str) -> Result<Remote, Remote> {
        match self.hook.evaluate(self.p, frame, text) {
            Ok(v) => Ok(self.remote(v)),
            Err(Some(thrown)) => Err(self.remote(thrown)),
            Err(None) => {
                let description = "Execution was terminated".to_owned();
                Err(Remote { kind: "undefined", subtype: "", class: String::new(), value: None, description, object: None })
            }
        }
    }

    fn properties(&mut self, object: u32) -> Result<Vec<Property>, String> {
        match self.objects.get(object as usize).copied() {
            Some(Held::Object(o)) => self.properties_of(o),
            Some(Held::Scope { frame, index }) => Ok(self.variables(frame, index)),
            None => Err("Could not find object with given id".into()),
        }
    }

    fn serve(&mut self) {
        self.hook.serve(self.p.executor());
    }
}

/// How scripts are compiled in a runtime.
pub(crate) fn info(has_debugger: bool) -> DebugInfo {
    if has_debugger { DebugInfo::Record } else { DebugInfo::Omit }
}

#[cfg(test)]
mod tests {
    #[test]
    fn dates_are_written_as_scripts_do() {
        assert_eq!(super::date_text(0.), "1970-01-01T00:00:00.000Z");
        assert_eq!(super::date_text(951_782_400_000.), "2000-02-29T00:00:00.000Z");
        assert_eq!(super::date_text(1_735_689_599_999.), "2024-12-31T23:59:59.999Z");
        assert_eq!(super::date_text(-1.), "1969-12-31T23:59:59.999Z");
        assert_eq!(super::date_text(f64::NAN), "Invalid Date");
    }
}
