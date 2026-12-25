use alloc::boxed::Box;
use core::time::Duration;

pub use j8taskqueue::{Job, Pool};

pub type Task<'t> = Job<'t>;

pub type Settle = Box<dyn for<'scope, 'x> FnOnce(&mut crate::Scope<'scope, 'x>) -> Result<crate::Value<'scope>, crate::Error> + Send>;

pub struct AsyncJob<'i> {
    pub resolve: crate::ScopeGlobal<'i, crate::ValueBrand>,
    pub reject: crate::ScopeGlobal<'i, crate::ValueBrand>,
    pub future: core::pin::Pin<Box<dyn core::future::Future<Output = Settle> + Send>>,
    pub keep_alive: bool,
}

impl<'i> AsyncJob<'i> {
    pub fn new(
        resolve: crate::ScopeGlobal<'i, crate::ValueBrand>,
        reject: crate::ScopeGlobal<'i, crate::ValueBrand>,
        future: core::pin::Pin<Box<dyn core::future::Future<Output = Settle> + Send>>,
    ) -> Self {
        Self { resolve, reject, future, keep_alive: true }
    }

    #[must_use]
    pub fn unref(self) -> Self {
        Self { keep_alive: false, ..self }
    }
}

pub enum TimerRequest<'i> {
    Arm { id: u64, due: Duration, keep_alive: bool, resolve: crate::ScopeGlobal<'i, crate::ValueBrand> },
    Cancel(u64),
}

#[derive(Default)]
pub struct Timers<'i> {
    next: core::sync::atomic::AtomicU64,
    requests: j8lockfree::Fifo<TimerRequest<'i>>,
}

impl<'i> Timers<'i> {
    pub fn arm(&self, due: Duration, keep_alive: bool, resolve: crate::ScopeGlobal<'i, crate::ValueBrand>) -> u64 {
        let id = self.next.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        self.requests.push(TimerRequest::Arm { id, due, keep_alive, resolve });
        id
    }

    pub fn cancel(&self, id: u64) {
        self.requests.push(TimerRequest::Cancel(id));
    }

    pub fn take(&self) -> alloc::vec::Vec<TimerRequest<'i>> {
        core::iter::from_fn(|| self.requests.pop()).collect()
    }
}

/// An opaque host fingerprint for source bytes and the mode used to load them.
pub type ModuleFingerprint = [u8; 32];

/// The current realm's lookup for a previously transformed module.
pub type ModuleLookup<'a> = dyn Fn(&str, &ModuleFingerprint) -> Option<u32> + 'a;

pub enum ModuleLoad {
    Source {
        path: alloc::string::String,
        text: alloc::string::String,
        fingerprint: Option<ModuleFingerprint>,
    },
    /// Reuse the ID returned by the most recent lookup in this load request.
    Cached(u32),
    /// A module with no source: it has the given export names, and `Platform::host_module` gives each one's value
    /// once, when the module is created. Nothing it exports is read from script.
    Host {
        path: alloc::string::String,
        exports: alloc::vec::Vec<alloc::string::String>,
    },
}

impl From<(alloc::string::String, alloc::string::String)> for ModuleLoad {
    fn from((path, text): (alloc::string::String, alloc::string::String)) -> Self {
        Self::Source { path, text, fingerprint: None }
    }
}

/// Where text that is to run as code comes from.
#[derive(Clone, Copy)]
pub enum CodeSource<'a, 'scope> {
    /// `eval(value)`, called by that name or otherwise.
    Eval { direct: bool, value: crate::Value<'scope> },
    /// A function constructor: its arguments, and the text of each parameter and of the body.
    Function { parameters: &'a [crate::Value<'scope>], texts: &'a [alloc::string::String], body: Option<crate::Value<'scope>>, body_text: &'a str },
    /// A WebAssembly module. There is no text to show.
    WebAssembly,
}

pub trait Platform: Sync + Pool {
    fn now(&self) -> Duration;

    fn wall_clock(&self) -> Duration {
        Duration::ZERO
    }

    fn load_module(&self, scope: &mut crate::Scope<'_, '_>, referrer: &str, specifier: &str) -> Result<(alloc::string::String, alloc::string::String), crate::Error> {
        Err(scope.module_not_found(referrer, specifier))
    }

    /// Resolve and validate the request as usual. A host may consult `cached` before
    /// transforming freshly read bytes if its fingerprint covers all transform inputs.
    /// A cached response must echo that lookup's successful result for this request.
    /// An ID from an earlier request or a lookup followed by a miss is invalid.
    /// When `cached` misses, falling back to `ModuleLoad::Source` still reuses an already
    /// loaded module at the same canonical path in the current realm (ES module map semantics)
    /// rather than replacing it.
    fn load_module_with_cache(&self, scope: &mut crate::Scope<'_, '_>, referrer: &str, specifier: &str, _cached: &ModuleLookup<'_>) -> Result<ModuleLoad, crate::Error> {
        self.load_module(scope, referrer, specifier).map(ModuleLoad::from)
    }

    /// The value of export `name` of the module that `load_module_with_cache` answered with `ModuleLoad::Host`.
    fn host_module<'scope>(&self, scope: &mut crate::Scope<'scope, '_>, path: &str, name: &str) -> Result<crate::Value<'scope>, crate::Error> {
        let _ = name;
        Err(scope.module_not_found("", path))
    }

    fn locale(&self) -> Option<alloc::string::String> {
        None
    }

    fn time_zone(&self) -> Option<alloc::string::String> {
        None
    }

    fn print(&self, line: &str);

    /// Takes a microtask into a queue of the embedder's own, or gives it back for the engine's.
    fn take_job<'scope>(&self, scope: &crate::Scope<'scope, '_>, job: crate::Job<'scope>) -> Option<crate::Job<'scope>> {
        let _ = scope;
        Some(job)
    }

    /// `promise` was rejected with no handler, or (`handled`) got its first one after that. Whether the embedder keeps track of it: if not, the
    /// engine reports the promises left without a handler once the microtasks are done.
    fn rejection<'scope>(&self, scope: &crate::Scope<'scope, '_>, promise: crate::JsObject<'scope>, handled: bool) -> bool {
        let _ = (scope, promise, handled);
        false
    }

    /// The code `eval` is to run when given `object`, which is not a string but may stand for one: none returns the object instead.
    fn code_for_eval<'scope>(&self, scope: &mut crate::Scope<'scope, '_>, object: crate::JsObject<'scope>) -> Result<Option<crate::JsString<'scope>>, crate::Error> {
        let _ = (scope, object);
        Ok(None)
    }

    /// Asked before `code` from `eval` or a function constructor is compiled; an error is thrown in its place.
    fn allow_code<'scope>(&self, scope: &mut crate::Scope<'scope, '_>, code: &str, from: CodeSource<'_, 'scope>) -> Result<(), crate::Error> {
        let _ = (scope, code, from);
        Ok(())
    }

    /// Reads the response `source`, which `WebAssembly.compileStreaming` or `instantiateStreaming` was given: a promise of an `ArrayBuffer` with
    /// its body. Only called where `WebAssembly` was made with `streaming`.
    fn response_body<'scope>(&self, scope: &mut crate::Scope<'scope, '_>, source: crate::Value<'scope>) -> Result<crate::JsObject<'scope>, crate::Error> {
        let _ = source;
        Err(scope.throw(crate::ErrorKind::Type, "expected a Response"))
    }

    fn unhandled_rejection<'scope>(&self, scope: &mut crate::Scope<'scope, '_>, promise: crate::JsObject<'scope>, reason: crate::Value<'scope>) {
        let _ = (scope, promise, reason);
    }
}
