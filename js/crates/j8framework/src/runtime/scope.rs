use crate::ScopeLocal;
use crate::ValueKind;
use alloc::vec::Vec;

use crate::{Collect, Mutation};

use crate::{Context, Error, JsObject, Platform, Profiler, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CodeKind {
    Eval,
    StrictEval,
    Script,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Collect)]
#[collect(require_static)]
pub enum Resume {
    Next,
    Throw,
    Return,
}

impl Resume {
    pub const ALL: [Resume; 3] = [Resume::Next, Resume::Throw, Resume::Return];
}

impl From<Resume> for f64 {
    fn from(m: Resume) -> f64 {
        match m {
            Resume::Next => 0.0,
            Resume::Return => 1.0,
            Resume::Throw => 2.0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Step<'scope> {
    Yield(Value<'scope>),
    Await(Value<'scope>),
    Done(Value<'scope>),
}

pub trait Invoke<'scope> {
    fn call(&self, agent: &mut Scope<'scope, '_>, callee: Value<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error>;

    fn construct(&self, agent: &mut Scope<'scope, '_>, callee: Value<'scope>, args: &[Value<'scope>], new_target: Value<'scope>) -> Result<Value<'scope>, Error>;

    fn eval_code(&self, agent: &mut Scope<'scope, '_>, src: &str, kind: CodeKind, hidden: bool) -> Result<Value<'scope>, Error>;

    /// Load and evaluate an ES module synchronously, returning its namespace object (`require(esm)`).
    /// Fails if the graph uses top-level `await` or cannot complete synchronously.
    fn require_module(&self, agent: &mut Scope<'scope, '_>, _path: &str, _text: &str) -> Result<crate::JsObject<'scope>, Error> {
        Err(agent.throw(crate::ErrorKind::Type, "require_module is not supported by this executor"))
    }

    fn constructs(&self, closure: &crate::Closure<'scope>) -> bool;

    /// Whether the function does nothing but subtract its second parameter from its first, as `(a, b) => a - b`, or the first from the second, for which
    /// this gives `Some(true)`, and nobody could tell if it is not called.
    fn subtracts(&self, _agent: &Scope<'scope, '_>, _callee: Value<'scope>) -> Option<bool> {
        None
    }

    fn resume(&self, agent: &mut Scope<'scope, '_>, coroutine: crate::JsObject<'scope>, mode: Resume, value: Value<'scope>) -> Result<Step<'scope>, Error>;

    fn callback(&self, _agent: &mut Scope<'scope, '_>, callee: Value<'scope>, this: Value<'scope>) -> Callback<'scope> {
        Callback::from((callee, this))
    }

    fn capture(&self, _agent: &Scope<'scope, '_>, _limit: usize) -> Vec<crate::Captured> {
        Vec::new()
    }

    fn call_site(&self, _agent: &Scope<'scope, '_>, _frame: &crate::Captured) -> crate::CallSite {
        crate::CallSite::default()
    }

    fn source_text(&self, _closure: &crate::Closure<'scope>) -> Option<alloc::string::String> {
        None
    }

    /// Collect the heap at once from inside the running native, keeping `held` and updating it in place, when the native was called straight from running
    /// code at a safe point and nothing else on the stack keeps values the collector cannot see. Returns whether it collected.
    fn collect(&self, _agent: &mut Scope<'scope, '_>, _held: &mut [Value<'scope>]) -> bool {
        false
    }

    /// Pay for work of a native worth `units` bytecode instructions.
    fn spend(&self, _a: &Scope<'scope, '_>, _units: usize) {}

    /// What the implementation keeps under `brand`, for the natives that come with it: as `HostObject::find`.
    fn find(&self, _brand: core::any::TypeId) -> Option<core::ptr::NonNull<()>> {
        None
    }
}

/// Calls a callback. None if it threw, which is then in [`Callback::failed`], or if the call is to go the long way. What it gives fits into two registers:
/// a result that goes through memory in parts takes longer than all the rest of the call.
pub type CallbackRun = for<'scope, 'x> unsafe fn(&mut Scope<'scope, 'x>, &Callback<'scope>, &[Value<'scope>]) -> Option<Value<'scope>>;

/// A function that a native one calls, maybe many times.
pub struct Callback<'scope> {
    pub callee: Value<'scope>,
    pub this: Value<'scope>,
    pub run: Option<CallbackRun>,
    pub code: usize,
    pub arity: usize,
    pub env: *mut (),
    pub release: Option<unsafe fn(*mut ())>,
    pub quiet: core::cell::Cell<bool>,
    pub failed: core::cell::Cell<Option<Error>>,
}

impl<'scope> From<(Value<'scope>, Value<'scope>)> for Callback<'scope> {
    fn from((callee, this): (Value<'scope>, Value<'scope>)) -> Self {
        Self { callee, this, run: None, code: 0, arity: 0, env: core::ptr::null_mut(), release: None, quiet: core::cell::Cell::new(false), failed: core::cell::Cell::new(None) }
    }
}

impl Drop for Callback<'_> {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            unsafe { release(self.env) };
        }
    }
}

impl<'scope> Callback<'scope> {
    #[inline]
    pub fn passed(&self) -> Option<usize> {
        self.run.map(|_| self.arity)
    }

    #[inline]
    pub fn call(&self, a: &mut Scope<'scope, '_>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        self.quiet.set(false);
        self.enter(a, args)
    }

    #[inline]
    pub fn again(&self, a: &mut Scope<'scope, '_>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        self.quiet.set(true);
        self.enter(a, args)
    }

    /// As [`Callback::call`], with only as many of `args` as the function takes.
    #[inline]
    pub fn give(&self, a: &mut Scope<'scope, '_>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        self.call(a, &args[..self.passed().unwrap_or(usize::MAX).min(args.len())])
    }

    #[inline]
    fn enter(&self, a: &mut Scope<'scope, '_>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if let Some(run) = self.run
            && let Some(v) = unsafe { run(a, self, args) }
        {
            return Ok(v);
        }
        self.enter_slowly(a, args)
    }

    #[cold]
    #[inline(never)]
    fn enter_slowly(&self, a: &mut Scope<'scope, '_>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if let Some(e) = self.failed.take() {
            return Err(e);
        }
        let invoke = a.invoke;
        invoke.call(a, self.callee, self.this, args)
    }
}

pub struct Scope<'scope, 'x> {
    pub mc: &'x Mutation<'scope>,
    pub platform: &'x dyn Platform,
    pub profiler: &'x mut Profiler,
    pub context: ScopeLocal<'scope, Context<'scope>>,
    pub new_target: Value<'scope>,
    pub invoke: &'x dyn Invoke<'scope>,
    pub spawned: Option<&'x j8lockfree::Fifo<crate::AsyncJob<'x>>>,
    pub timers: Option<&'x crate::Timers<'x>>,
    pub stop: &'x crate::Termination,
    pub parked: &'x core::cell::RefCell<crate::Parked<'x>>,
    pub(crate) async_waits: &'x crate::backing::wait_async::AsyncWaits<'x>,
    pub spare_regs: Vec<Vec<Value<'scope>>>,
    pub(crate) heap_limit: Option<&'x crate::HeapLimit<'x>>,
    pub(crate) stack_limit: usize,
    pub(crate) allow_atomics_wait: bool,
    pub(crate) joining: Visiting<'scope>,
    pub gc_safe: core::cell::Cell<bool>,
    pub handles: Vec<Value<'scope>>,
    #[cfg(all(target_os = "linux", feature = "crossheap"))]
    pub shares: &'x mut crate::Shares<'x>,
}

#[derive(Default)]
pub struct Visiting<'scope>(Vec<JsObject<'scope>>);

impl<'scope> Visiting<'scope> {
    pub fn enter(&mut self, o: JsObject<'scope>) -> bool {
        if self.0.iter().any(|&v| ScopeLocal::ptr_eq(v, o)) {
            return false;
        }
        self.0.push(o);
        true
    }

    pub fn leave(&mut self) {
        self.0.pop();
    }
}

impl<'scope> Scope<'scope, '_> {
    pub fn can_block(&self) -> bool {
        self.allow_atomics_wait
    }

    /// Pays for work of a native worth `units` bytecode instructions, before doing it: fails when the isolate is terminating.
    pub fn work(&self, units: usize) -> Result<(), Error> {
        self.invoke.spend(self, units);
        if self.stop.observe() { Err(Error::Terminated) } else { Ok(()) }
    }

    /// As [`Scope::work`] for going once over `bytes` of text or numbers.
    pub fn work_on(&self, bytes: usize) -> Result<(), Error> {
        self.work(bytes / Self::BYTES_PER_UNIT)
    }

    const BYTES_PER_UNIT: usize = 16;

    /// Throws what a compilation or a load failed with, where a script can catch it.
    pub fn raise(&self, e: Error) -> Error {
        match e {
            Error::Syntax(m, _) => self.throw(crate::ErrorKind::Syntax, &m),
            Error::Range(m) => self.throw(crate::ErrorKind::Range, &m),
            e => e,
        }
    }

    pub fn heap_used(&self) -> usize {
        self.mc.gc_scope().used()
    }

    pub fn check_heap_limit(&self) {
        let Some(limit) = self.heap_limit else { return };
        let gc = self.mc.gc_scope();
        let bound = limit.bound(gc.external());
        if gc.used() > bound {
            limit.pending().set(true);
            self.stop.request_collect();
        } else {
            gc.set_limit(Some(bound));
        }
    }

    /// Count `bytes` that an object is about to own outside the heap (a buffer's bytes) in the heap's use, or refuse them with a RangeError when they would take
    /// the heap past its limit (see [`crate::Isolate::set_heap_limit`]). Ask before taking the memory, and keep the charge with it: dropping the charge gives
    /// the bytes back. Under a limit, once the bytes taken since the last collection could fill the room left, the limit asks for a full collection at the
    /// next safe point, so that the next buffer is judged on what is live rather than on garbage.
    pub fn charge_external(&self, bytes: usize) -> Result<crate::ExternalCharge, Error> {
        self.try_charge_external(bytes).ok_or_else(|| self.throw(crate::ErrorKind::Range, "Array buffer allocation failed"))
    }

    /// As [`Scope::charge_external`], refusing with None (and no exception), for an operation that reports failure itself (a WebAssembly memory's grow).
    pub fn try_charge_external(&self, bytes: usize) -> Option<crate::ExternalCharge> {
        self.charge_or_refuse(bytes, true)
    }

    /// As [`Scope::charge_external`], for a native called straight from running code whose only live values are `held`: when the bytes are refused, the
    /// heap is collected at once, keeping `held` (updated in place, as objects move), and they are asked for again, so that buffers dropped since the last
    /// collection do not make this one fail. Every other value the caller kept is stale once this returns. Where no collection can run (the native was
    /// called by other Rust code, or compiled code is on the stack) it refuses as [`Scope::charge_external`] does.
    pub fn charge_external_holding(&mut self, bytes: usize, held: &mut [Value<'scope>]) -> Result<crate::ExternalCharge, Error> {
        if let Some(charge) = self.try_charge_external(bytes) {
            return Ok(charge);
        }
        let invoke = self.invoke;
        if invoke.collect(self, held)
            && let Some(charge) = self.charge_or_refuse(bytes, false)
        {
            return Ok(charge);
        }
        Err(self.throw(crate::ErrorKind::Range, "Array buffer allocation failed"))
    }

    fn charge_or_refuse(&self, bytes: usize, collect_if_refused: bool) -> Option<crate::ExternalCharge> {
        let gc = self.mc.gc_scope();
        let Some(limit) = self.heap_limit else { return Some(gc.charge_external(bytes)) };
        let external = gc.external();
        if !limit.admits(gc.used(), external, bytes) {
            if collect_if_refused {
                limit.pending().set(true);
                self.stop.request_collect();
            }
            return None;
        }
        let bound = limit.bound(external.saturating_add(bytes));
        if !limit.pending().get() {
            gc.set_limit(Some(bound));
        }
        let charge = gc.charge_external(bytes);
        if gc.taken_since_collection() >= bound.saturating_sub(gc.used()) {
            limit.pending().set(true);
            self.stop.request_collect();
        }
        Some(charge)
    }

    pub fn heap_limit_pending(&self) -> bool {
        self.heap_limit.is_some_and(|l| l.pending().get())
    }

    /// After a collection at a safe point, give back the buffer room that what buffers still hold leaves mostly unused, or, when another isolate asked
    /// for the collection (`short`), all room past what they hold, so that isolates drawing on the same budget can have it while this one runs on.
    pub fn settle_heap_room(&self, short: bool) {
        if let Some(limit) = self.heap_limit {
            limit.settle(self.mc.gc_scope().external(), short);
        }
    }

    /// The collection the heap limit asked for cannot run yet: raw frames are on the stack (compiled code that called JS through a helper,
    /// a nested execute) and nothing can be collected until they return, however long that takes. Until then the objects' limit is watched at
    /// twice its value: a heap whose objects double past the limit without a chance to collect is judged as it is (the callback may still raise
    /// it), instead of growing without bound. Garbage made in the meantime gets the other half as room.
    pub fn defer_heap_limit(&self) {
        let Some(limit) = self.heap_limit else { return };
        if !limit.pending().get() {
            return;
        }
        let gc = self.mc.gc_scope();
        let doubled = limit.bound(gc.external()).saturating_add(limit.current());
        if gc.used() > doubled {
            self.recheck_heap_limit();
        } else {
            gc.set_limit(Some(doubled));
        }
    }

    pub fn recheck_heap_limit(&self) {
        let Some(limit) = self.heap_limit else { return };
        if !limit.pending().replace(false) {
            return;
        }
        let gc = self.mc.gc_scope();
        let external = gc.external();
        if limit.exceeded(gc.used(), external) {
            limit.stopped().set(true);
            self.stop.request();
        } else {
            gc.set_limit(Some(limit.bound(external)));
        }
    }

    const SPARE_REGS: usize = 8;

    pub fn after(&self, delay: core::time::Duration, keep_alive: bool) -> Result<(crate::JsObject<'scope>, u64), Error> {
        let Some(timers) = self.timers else { return Err(self.throw(crate::ErrorKind::Type, "timers need a runtime with an event loop (j8::Runtime::run_until_idle)")) };
        let promise = self.new_promise();
        let (resolve, _) = self.promise_resolvers(promise);
        Ok((promise, timers.arm(self.platform.now().saturating_add(delay), keep_alive, self.global(resolve.into()))))
    }

    pub(crate) fn cancel_after(&self, id: u64) {
        if let Some(timers) = self.timers {
            timers.cancel(id);
        }
    }

    #[inline]
    fn stack_address() -> usize {
        let marker = 0u8;
        core::hint::black_box(core::ptr::addr_of!(marker)) as usize
    }

    pub(crate) fn stack_limit_here(size: usize) -> usize {
        Self::stack_address().saturating_sub(size)
    }

    /// Where the native stack is now, and how much is left of it.
    #[inline]
    pub fn stack_left(&self) -> (usize, usize) {
        let here = Self::stack_address();
        (here, here.saturating_sub(self.stack_limit))
    }

    #[inline]
    pub fn check_stack(&self) -> Result<(), Error> {
        if Self::stack_address() < self.stack_limit {
            return Err(self.throw(crate::ErrorKind::Range, "Maximum call stack size exceeded"));
        }
        Ok(())
    }

    pub fn joining(&mut self) -> &mut Visiting<'scope> {
        &mut self.joining
    }

    pub fn spawn<'i>(&self, job: crate::AsyncJob<'i>) -> Result<(), crate::AsyncJob<'i>> {
        match self.spawned {
            Some(q) => {
                q.push(unsafe { crate::rebrand(job) });
                Ok(())
            }
            None => Err(job),
        }
    }

    pub fn park(&self) -> crate::Error {
        let v = self.take_exception();
        let root = self.global(v);
        crate::Error::Parked(self.parked.borrow_mut().park(root))
    }

    pub fn unpark(&self, ticket: u64) -> crate::Error {
        let v = self.parked.borrow_mut().unpark(ticket).map_or(Value::Undefined, |root| self.local(&root));
        self.mc.raise(v)
    }

    pub fn take_regs(&mut self) -> Vec<Value<'scope>> {
        self.spare_regs.pop().unwrap_or_default()
    }

    pub fn give_regs(&mut self, mut regs: Vec<Value<'scope>>) {
        if self.spare_regs.len() < Self::SPARE_REGS {
            regs.clear();
            self.spare_regs.push(regs);
        }
    }
}

impl<'scope> Scope<'scope, '_> {
    pub fn call(&mut self, callee: Value<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let invoke = self.invoke;
        invoke.call(self, callee, this, args)
    }

    /// The realm's host object (`Context::host`), made on first use as a plain object with no prototype. Script
    /// cannot reach it; the host passes it to code it trusts (`ScriptKind::Entry`).
    pub fn host_object(&mut self) -> JsObject<'scope> {
        if let Some(o) = *self.context.host.get() {
            return o;
        }
        let o = crate::ObjectData { proto: None, ..crate::ObjectData::default() }.alloc(self.mc);
        self.context.host.set(self.mc, Some(o));
        o
    }

    /// Load and evaluate an ES module synchronously, returning its namespace object.
    pub fn require_module(&mut self, path: &str, text: &str) -> Result<JsObject<'scope>, Error> {
        let invoke = self.invoke;
        invoke.require_module(self, path, text)
    }

    pub fn holding<R>(&mut self, held: &mut [Value<'scope>], f: impl FnOnce(&mut Self) -> R) -> (R, bool) {
        let mark = self.handles.len();
        let before = self.mc.generation();
        self.handles.extend_from_slice(held);
        self.gc_safe.set(true);
        let r = f(self);
        self.gc_safe.set(false);
        held.copy_from_slice(&self.handles[mark..mark + held.len()]);
        self.handles.truncate(mark);
        (r, self.mc.generation() != before)
    }

    pub fn call_safe(&mut self, callee: Value<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        self.gc_safe.set(true);
        let invoke = self.invoke;
        invoke.call(self, callee, this, args)
    }

    pub fn callback(&mut self, callee: Value<'scope>, this: Value<'scope>) -> Callback<'scope> {
        let invoke = self.invoke;
        invoke.callback(self, callee, this)
    }

    pub fn is_constructor(&self, mut v: Value<'scope>) -> bool {
        // Bound functions may be bound again any number of times.
        loop {
            let Some(o) = v.as_object() else { return false };
            v = match &o.borrow().kind {
                crate::ObjectKind::Function(c) => return self.invoke.constructs(c),
                crate::ObjectKind::Native(n) => return n.constructor,
                crate::ObjectKind::NativeClosure(c) => return c.constructor,
                crate::ObjectKind::Bound(b) => b.target,
                crate::ObjectKind::Proxy(p) => return p.constructor,
                crate::ObjectKind::Exotic { by, .. } => return by.calls() == crate::Calls::Construct,
                _ => return false,
            };
        }
    }

    pub fn proto_from_ctor(&mut self, new_target: Value<'scope>, fallback: JsObject<'scope>) -> Result<JsObject<'scope>, Error> {
        if new_target == Value::Undefined {
            return Ok(fallback);
        }
        match (self.get_named(new_target, "prototype")?).kind() {
            ValueKind::Object(p) => Ok(p),
            _ => Ok(fallback),
        }
    }

    pub fn create_from_ctor(&mut self, new_target: Value<'scope>, fallback: JsObject<'scope>, kind: crate::ObjectKind<'scope>) -> Result<JsObject<'scope>, Error> {
        let proto = self.proto_from_ctor(new_target, fallback)?;
        Ok(crate::ObjectData { kind, proto: Some(proto), ..crate::ObjectData::default() }.alloc(self.mc))
    }

    pub fn wrap_primitive(&mut self, new_target: Value<'scope>, v: Value<'scope>, fallback: JsObject<'scope>) -> Result<Value<'scope>, Error> {
        if new_target == Value::Undefined {
            return Ok(v);
        }
        Ok(self.create_from_ctor(new_target, fallback, crate::ObjectKind::Primitive(v))?.into())
    }

    pub fn eval_code(&mut self, src: &str, kind: CodeKind) -> Result<Value<'scope>, Error> {
        self.eval_text(src, kind, false)
    }

    pub fn eval_code_safe(&mut self, src: &str, kind: CodeKind) -> Result<Value<'scope>, Error> {
        self.gc_safe.set(true);
        self.eval_text(src, kind, false)
    }

    pub fn eval_text(&mut self, src: &str, kind: CodeKind, hidden: bool) -> Result<Value<'scope>, Error> {
        let invoke = self.invoke;
        invoke.eval_code(self, src, kind, hidden)
    }

    pub fn resume(&mut self, coroutine: crate::JsObject<'scope>, mode: Resume, value: Value<'scope>) -> Result<Step<'scope>, Error> {
        let invoke = self.invoke;
        invoke.resume(self, coroutine, mode, value)
    }

    pub fn construct(&mut self, callee: Value<'scope>, args: &[Value<'scope>], new_target: Value<'scope>) -> Result<Value<'scope>, Error> {
        let invoke = self.invoke;
        invoke.construct(self, callee, args, new_target)
    }
}
