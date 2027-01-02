use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use j8bytecode::{CatchPrediction, Unit as Module};
use j8compiler::{Compile, DebugInfo};
use j8framework::{CallSite, Closure, ContextKind, ContextName, ContextShape, Env, Error, ErrorKind, FuncId, ObjectKind, Scope, ScriptText, ShapeId, Value, ValueKind};

use crate::{Executor, Found, Frame, Loaded, State};

pub trait Debugger {
    fn paused(&self, p: &mut Paused<'_, '_, '_, '_>) -> Action;

    /// JavaScript is about to run, and nothing is paused: the time to set breakpoints that somebody asked for on another thread.
    fn entering(&self, _: &Executor<'_>) {}

    /// Scripts have come, by the numbers of their first functions. No breakpoint has been looked for in them yet.
    fn loaded(&self, _: &Executor<'_>, _scripts: &[u32]) {}

    /// A breakpoint has found a place in a script, one for each script with its name.
    fn placed(&self, _: BreakpointId, _script: u32, _line: u32, _column: u32) {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// As if there had been nothing to pause for: steps that are being made go on.
    Ignore,
    Continue,
    StepInto,
    StepOver,
    StepOut,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PauseOnExceptions {
    #[default]
    None,
    Uncaught,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BreakpointId(pub u32);

/// A place in a script, which is named by the number of its first function. Lines and columns count from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Location {
    pub script: u32,
    pub line: u32,
    pub column: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Breakpoint {
    pub id: BreakpointId,
    /// Where it is in the scripts that have come so far.
    pub locations: Vec<Location>,
}

#[derive(Clone, Debug)]
pub enum Reason<'scope> {
    Breakpoint(Vec<BreakpointId>),
    Step,
    Pause,
    Statement,
    Exception { value: Value<'scope>, uncaught: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeKind {
    Local,
    Closure,
    Block,
    Catch,
    With,
    Script,
    Eval,
    Module,
    Global,
}

#[derive(Clone, Debug)]
pub struct ScopeView<'scope> {
    pub kind: ScopeKind,
    pub variables: Vec<(Box<str>, Value<'scope>)>,
    pub object: Option<Value<'scope>>,
}

type Site = (FuncId, usize);

struct Request {
    id: BreakpointId,
    script: Box<str>,
    line: u32,
    column: u32,
    sites: Vec<Site>,
}

#[derive(Clone, Copy)]
struct Stepping {
    action: Action,
    level: usize,
}

pub(crate) struct Debug<'p> {
    hook: &'p (dyn Debugger + Sync),
    requests: RefCell<Vec<Request>>,
    armed: RefCell<Vec<Site>>,
    seen: Cell<u32>,
    stepping: Cell<Option<Stepping>>,
    exceptions: Cell<PauseOnExceptions>,
    next: Cell<u32>,
    paused: Cell<bool>,
    requested: Cell<bool>,
    with_this: Cell<Option<ShapeId>>,
}

impl From<ContextKind> for ScopeKind {
    fn from(kind: ContextKind) -> Self {
        match kind {
            ContextKind::Function => Self::Closure,
            ContextKind::Block => Self::Block,
            ContextKind::Catch => Self::Catch,
            ContextKind::With => Self::With,
            ContextKind::Script => Self::Script,
            ContextKind::Eval => Self::Eval,
            ContextKind::Module => Self::Module,
        }
    }
}

impl<'p> Debug<'p> {
    fn new(hook: &'p (dyn Debugger + Sync)) -> Self {
        Self {
            hook,
            requests: RefCell::new(Vec::new()),
            armed: RefCell::new(Vec::new()),
            seen: Cell::new(0),
            stepping: Cell::new(None),
            exceptions: Cell::new(PauseOnExceptions::None),
            next: Cell::new(0),
            paused: Cell::new(false),
            requested: Cell::new(false),
            with_this: Cell::new(None),
        }
    }

    fn has_breakpoint(&self, site: Site) -> bool {
        self.requests.borrow().iter().any(|r| r.sites.contains(&site))
    }
}

pub struct Paused<'r, 'scope, 'x, 'p> {
    exe: &'r Executor<'p>,
    pub scope: &'r mut Scope<'scope, 'x>,
    reason: Reason<'scope>,
}

impl<'scope, 'p> Paused<'_, 'scope, '_, 'p> {
    pub fn reason(&self) -> &Reason<'scope> {
        &self.reason
    }

    pub fn executor(&self) -> &Executor<'p> {
        self.exe
    }

    pub fn frames(&self) -> Vec<CallSite> {
        self.scope.stack_trace(usize::MAX)
    }

    /// The number of the script that a frame's function is from.
    pub fn script(&self, frame: usize) -> Option<u32> {
        let (_, f) = self.frame(frame)?;
        Some(unsafe { f.loaded.get() }.base)
    }

    fn frame(&self, index: usize) -> Option<(&State<'scope>, &Frame)> {
        self.exe.frames().nth(index)
    }

    /// The realm of a frame's function is not always the one that runs: a caller may be of another window.
    fn at_home_of<R>(&mut self, frame: usize, run: impl FnOnce(&mut Scope<'scope, '_>) -> Result<R, Error>) -> Result<R, Error> {
        match self.frame(frame).and_then(|(st, f)| f.closure(&st.regs).as_object()) {
            Some(function) => self.scope.at_home_of(function, run),
            None => run(self.scope),
        }
    }

    /// `Uninit` in a constructor whose parent has not made the object yet, and `Undefined` in an arrow function that does not use it.
    pub fn this(&mut self, frame: usize) -> Option<Value<'scope>> {
        let (st, f) = self.frame(frame)?;
        let loaded = unsafe { f.loaded.get() };
        if loaded.arrow {
            return Some(match self.exe.lexical_slot(Executor::frame_env(st, f), "this") {
                Found::Slot(env, i, _) => env.load(i),
                _ => Value::Undefined,
            });
        }
        if f.construct && f.is_derived() && f.insn == 0 {
            return Some(Value::Uninit);
        }
        let this = st.regs[f.base + 1];
        // Functions that are not strict put the global object there only once they need it.
        if matches!(this.kind(), ValueKind::Undefined | ValueKind::Null) && !loaded.strict {
            return self.at_home_of(frame, |a| Ok(Value::Object(a.context.global_this()))).ok();
        }
        Some(this)
    }

    pub fn scopes(&mut self, frame: usize) -> Vec<ScopeView<'scope>> {
        let global = self.at_home_of(frame, |a| Ok(a.context.global)).ok();
        let Some((st, f)) = self.frame(frame) else { return Vec::new() };
        let loaded = unsafe { f.loaded.get() };
        let mut views = alloc::vec![ScopeView { kind: ScopeKind::Local, variables: Executor::locals(st, f, loaded), object: None }];
        let mut env = Executor::frame_env(st, f);
        while let Some(e) = env {
            let shape = e.shape.map(|s| self.exe.context_shape(s));
            let variables: Vec<(Box<str>, Value<'scope>)> = shape.map_or_default(|s| s.names.iter().enumerate().map(|(i, n)| (Box::from(&*n.name), e.load(i))).collect());
            if e.shape.is_some() && e.shape == loaded.body().scope && shape.is_some_and(|s| s.kind == ContextKind::Function) {
                views[0].variables.extend(variables);
            } else if !variables.is_empty() || e.extension.is_some() {
                views.push(ScopeView { kind: shape.map_or(ScopeKind::Block, |s| s.kind.into()), variables, object: e.extension.map(Value::Object) });
            }
            env = e.parent;
        }
        views.push(ScopeView { kind: ScopeKind::Global, variables: Vec::new(), object: global.map(Value::Object) });
        views
    }

    pub fn evaluate(&mut self, frame: usize, source: &str) -> Result<Value<'scope>, Error> {
        let this = self.this(frame).unwrap_or(Value::Undefined);
        let Some((locals, parent, strict)) = self.frame(frame).map(|(st, f)| {
            let loaded = unsafe { f.loaded.get() };
            (Executor::locals(st, f, loaded), Executor::frame_env(st, f), loaded.strict)
        }) else {
            return Err(self.scope.throw(ErrorKind::Range, "no such frame"));
        };
        let exe = self.exe;
        self.at_home_of(frame, |a| {
            // Without a prototype: what the page has put there would count for the variables otherwise.
            let holder = a.object();
            holder.set_proto(a.mc, None);
            for (name, v) in &locals {
                a.create_data_property(holder, (&**name).into(), *v)?;
            }
            // Code like this looks for `this` by its name, and would take the global object if there were none.
            let env = Env::context(a.mc, 1, this, parent, Some(exe.shape_with_this()), Some(holder)).alloc(a.mc);
            let module = Module::compile_direct(&j8framework::Source { text: source, file: crate::module::EVAL_FILE }, strict, false, DebugInfo::Record).map_err(|e| a.raise(e))?;
            // Nobody wants to see this one among the scripts, nor to stop in it.
            exe.debug_new_code();
            let main = exe.load(a.mc, module, crate::module::EVAL_FILE, source.into());
            if let Some(d) = &exe.debug {
                d.seen.set(exe.next_function());
            }
            let callee = Value::Object(exe.function_object(a, Closure::new(main, Some(env))));
            a.call(callee, Value::Undefined, &[])
        })
    }
}

impl<'p> Executor<'p> {
    #[must_use]
    pub fn with_debugger(mut self, hook: &'p (dyn Debugger + Sync)) -> Self {
        self.debug = Some(Box::new(Debug::new(hook)));
        self
    }
}

impl Executor<'_> {
    fn shape_with_this(&self) -> ShapeId {
        let make = || {
            let name = ContextName { name: "this".into(), constant: true, lexical: true, parameter: None, function_name: false };
            let shape = ContextShape { kind: ContextKind::Block, names: Box::new([name]) };
            ShapeId(u32::try_from(self.context_shapes.push(shape)).expect("fewer than 2^32 context shapes"))
        };
        self.debug.as_ref().map_or_else(make, |d| d.with_this.get().unwrap_or_else(|| {
            let id = make();
            d.with_this.set(Some(id));
            id
        }))
    }

    pub(crate) fn debug_info(&self) -> DebugInfo {
        if self.debug.is_some() { DebugInfo::Record } else { DebugInfo::Omit }
    }

    pub fn pause(&self) {
        let Some(d) = &self.debug else { return };
        if d.paused.get() || d.requested.replace(true) {
            return;
        }
        self.start_stepping(d, Stepping { action: Action::StepInto, level: 0 });
    }

    pub fn pause_on_exceptions(&self, mode: PauseOnExceptions) {
        if let Some(d) = &self.debug {
            d.exceptions.set(mode);
        }
    }

    /// Sets a breakpoint in all scripts of this name, also those that are still to come. In each it is at the first statement from there on.
    pub fn set_breakpoint(&self, script: &str, line: u32, column: u32) -> Option<Breakpoint> {
        let d = self.debug.as_ref()?;
        let id = BreakpointId(d.next.get());
        d.next.set(id.0 + 1);
        let mut r = Request { id, script: script.into(), line, column, sites: Vec::new() };
        // The others are looked through as they are seen.
        let locations = self.place(&mut r, 0..d.seen.get());
        d.requests.borrow_mut().push(r);
        Some(Breakpoint { id, locations })
    }

    pub fn clear_breakpoint(&self, id: BreakpointId) {
        let Some(d) = &self.debug else { return };
        let removed = {
            let mut requests = d.requests.borrow_mut();
            let at = requests.iter().position(|r| r.id == id);
            at.map(|i| requests.remove(i))
        };
        for site in removed.map_or_default(|r| r.sites) {
            self.disarm(d, site);
        }
    }

    /// The text of the script whose first function is `base`, as long as that is there. A script inside a page has as many empty lines before it as the page has.
    pub fn script_text(&self, base: u32) -> Option<ScriptText> {
        Some(self.live_function(FuncId(base))?.script()?.text.clone())
    }

    /// Finds the places of `r` in the scripts whose functions have these numbers.
    fn place(&self, r: &mut Request, functions: core::ops::Range<u32>) -> Vec<Location> {
        // For each script where the breakpoint would be in its text, and the best place found so far.
        let mut scripts: Vec<(u32, Option<u32>, Option<(u32, Site)>)> = Vec::new();
        for f in functions.map(FuncId) {
            let Some(loaded) = self.live_function(f) else { continue };
            if scripts.last().is_none_or(|s| s.0 != loaded.base) {
                let at = (*self.referrer(loaded.base) == *r.script).then(|| self.offset_in(loaded, r.line, r.column)).flatten();
                scripts.push((loaded.base, at, None));
            }
            let Some((_, Some(at), best)) = scripts.last_mut() else { continue };
            for p in loaded.bytecode().statements().iter().filter(|p| p.source >= *at) {
                let found = (p.source, (f, p.offset as usize));
                // A function inside comes later, but its first statement may be the nearest one.
                if best.is_none_or(|b| (found.0, found.1.0.0, found.1.1) < (b.0, b.1.0.0, b.1.1)) {
                    *best = Some(found);
                }
            }
        }
        let mut locations = Vec::new();
        for (base, _, best) in scripts {
            let Some((source, site)) = best else { continue };
            let Some((line, column)) = self.live_function(site.0).and_then(|l| Some(l.script()?.locate(source))) else { continue };
            r.sites.push(site);
            self.arm(site);
            locations.push(Location { script: base, line, column });
        }
        locations
    }

    /// Where a line and a column are in the text of a function's script, unless they are before it: a page can have many scripts, which all have its name.
    fn offset_in(&self, loaded: &Loaded, line: u32, column: u32) -> Option<u32> {
        let script = loaded.script()?;
        let at = script.offset(line, column);
        let before = script.text.read().bytes().take_while(|&b| b == b'\n').count();
        (at as usize >= before).then_some(at)
    }

    pub(crate) fn debug_new_code(&self) {
        let Some(d) = &self.debug else { return };
        if !d.paused.get() {
            d.hook.entering(self);
        }
        let (from, to) = (d.seen.get(), self.next_function());
        if from == to {
            return;
        }
        d.seen.set(to);
        let mut scripts: Vec<u32> = (from..to).filter_map(|f| Some(self.live_function(FuncId(f))?.base)).collect();
        scripts.dedup();
        d.hook.loaded(self, &scripts);
        let mut placed = Vec::new();
        for r in d.requests.borrow_mut().iter_mut() {
            placed.extend(self.place(r, from..to).into_iter().map(|l| (r.id, l)));
        }
        for (id, l) in placed {
            d.hook.placed(id, l.script, l.line, l.column);
        }
        if d.stepping.get().is_some_and(|s| s.action == Action::StepInto) {
            self.arm_entries(d, from..to);
        }
    }

    fn arm(&self, (f, i): Site) {
        if let Some(armed) = self.live_function(f).and_then(|l| l.prepared().armed().get(i)) {
            armed.set(true);
        }
    }

    fn disarm(&self, d: &Debug<'_>, site: Site) {
        if d.has_breakpoint(site) {
            return;
        }
        if let Some(armed) = self.live_function(site.0).and_then(|l| l.prepared().armed().get(site.1)) {
            armed.set(false);
        }
    }

    fn arm_for_step(&self, d: &Debug<'_>, site: Site) {
        self.arm(site);
        d.armed.borrow_mut().push(site);
    }

    fn arm_entries(&self, d: &Debug<'_>, functions: core::ops::Range<u32>) {
        for f in functions.map(FuncId) {
            let Some(l) = self.live_function(f) else { continue };
            if let Some(p) = l.bytecode().statements().first() {
                self.arm_for_step(d, (f, p.offset as usize));
            }
        }
    }

    fn start_stepping(&self, d: &Debug<'_>, stepping: Stepping) {
        d.stepping.set(Some(stepping));
        let mut on_stack = BTreeSet::new();
        for (index, (_, frame)) in self.frames().enumerate() {
            if stepping.action == Action::StepOut && index > 0 {
                // Right after the call. There may be no other statement.
                self.arm_for_step(d, (frame.func, frame.insn + 1));
            }
            if !on_stack.insert(frame.func.0) {
                continue;
            }
            let loaded = unsafe { frame.loaded.get() };
            for p in loaded.bytecode().statements() {
                self.arm_for_step(d, (frame.func, p.offset as usize));
            }
        }
        if stepping.action == Action::StepInto {
            self.arm_entries(d, 0..u32::try_from(self.code.len()).unwrap_or(u32::MAX));
        }
    }

    fn stop_stepping(&self, d: &Debug<'_>) {
        if d.stepping.take().is_none() {
            return;
        }
        for site in d.armed.take() {
            self.disarm(d, site);
        }
    }

    fn locals<'scope>(st: &State<'scope>, f: &Frame, loaded: &Loaded) -> Vec<(Box<str>, Value<'scope>)> {
        let at = u32::try_from(f.insn).unwrap_or(u32::MAX);
        loaded
            .bytecode()
            .locals_at(at)
            .filter_map(|l| {
                let v = *st.regs.get(f.base + usize::try_from(l.register).ok()?)?;
                Some((l.name.clone(), if matches!(v.kind(), ValueKind::Uninit) { Value::Undefined } else { v }))
            })
            .collect()
    }

    /// The scope chain a debugger shows for a frame: the one its function was created in.
    fn frame_env<'scope>(st: &State<'scope>, f: &Frame) -> Option<j8framework::JsEnv<'scope>> {
        f.closure(&st.regs).as_object().and_then(|o| o.closure()).and_then(|c| c.env)
    }

    pub(crate) fn debug_break<'scope>(&self, a: &mut Scope<'scope, '_>, st: &State<'scope>, level: usize, statement: bool) {
        let Some(d) = &self.debug else { return };
        if d.paused.get() {
            return;
        }
        let f = *st.f();
        let site = (f.func, f.insn);
        let ids: Vec<BreakpointId> = d.requests.borrow().iter().filter(|r| r.sites.contains(&site)).map(|r| r.id).collect();
        let reason = if statement {
            Reason::Statement
        } else if !ids.is_empty() {
            Reason::Breakpoint(ids)
        } else if d.requested.get() {
            Reason::Pause
        } else {
            match d.stepping.get() {
                Some(Stepping { action: Action::StepInto, .. }) => Reason::Step,
                Some(Stepping { action: Action::StepOver, level: at }) if level <= at => Reason::Step,
                Some(Stepping { action: Action::StepOut, level: at }) if level < at => Reason::Step,
                _ => return,
            }
        };
        self.enter_pause(a, reason, level);
    }

    pub(crate) fn debug_throw<'scope>(&self, a: &mut Scope<'scope, '_>, v: Value<'scope>, level: usize) {
        let Some(d) = &self.debug else { return };
        let mode = d.exceptions.get();
        if d.paused.get() || mode == PauseOnExceptions::None {
            return;
        }
        let uncaught = !self.caught();
        if mode == PauseOnExceptions::Uncaught && !uncaught {
            return;
        }
        self.enter_pause(a, Reason::Exception { value: v, uncaught }, level);
    }

    fn caught(&self) -> bool {
        for (st, f) in self.frames() {
            let loaded = unsafe { f.loaded.get() };
            let at = u32::try_from(f.insn).unwrap_or(u32::MAX);
            let mut handlers: Vec<_> = loaded.bytecode().handlers.iter().filter(|h| h.start <= at && at < h.end).collect();
            handlers.sort_by_key(|h| h.end - h.start);
            for h in handlers {
                match h.prediction {
                    CatchPrediction::Caught | CatchPrediction::Promise => return true,
                    CatchPrediction::Uncaught => {}
                    CatchPrediction::AsyncAwait | CatchPrediction::UncaughtAsyncAwait => {
                        if Self::awaited(st, f, loaded) {
                            return true;
                        }
                        break;
                    }
                }
            }
        }
        false
    }

    fn awaited(st: &State<'_>, f: &Frame, loaded: &Loaded) -> bool {
        let Some(r) = loaded.prepared().generator else { return false };
        let Some(co) = st.regs.get(f.base + usize::from(r)).and_then(|v| v.as_object()) else { return false };
        matches!(co.borrow().kind, ObjectKind::Promise { handled: true, .. })
    }

    fn enter_pause<'scope>(&self, a: &mut Scope<'scope, '_>, reason: Reason<'scope>, level: usize) {
        let Some(d) = &self.debug else { return };
        d.paused.set(true);
        // The hook holds values that the collector does not see, and they must not move.
        let held_words = self.held_words.take();
        let raw = self.raw_frame(a.stop);
        let action = d.hook.paused(&mut Paused { exe: self, scope: a, reason });
        drop(raw);
        self.held_words.set(held_words);
        d.paused.set(false);
        if action == Action::Ignore {
            return;
        }
        d.requested.set(false);
        self.stop_stepping(d);
        if action != Action::Continue {
            self.start_stepping(d, Stepping { action, level });
        }
    }
}
