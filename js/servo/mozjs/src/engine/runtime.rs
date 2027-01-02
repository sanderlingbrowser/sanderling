/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Start and end of a runtime.

use super::*;

/// The engine's platform, with microtasks and unhandled rejections left to the embedder.
#[derive(Default)]
pub(crate) struct HostPlatform(j8::platform::DefaultPlatform);

impl f::Pool for HostPlatform {
    fn threads(&self) -> usize {
        f::Pool::threads(&self.0)
    }

    fn run(&self, jobs: Vec<f::Task<'_>>) {
        f::Pool::run(&self.0, jobs);
    }
}

impl f::Platform for HostPlatform {
    fn now(&self) -> std::time::Duration {
        self.0.now()
    }

    fn wall_clock(&self) -> std::time::Duration {
        self.0.wall_clock()
    }

    fn locale(&self) -> Option<String> {
        self.0.locale()
    }

    fn is_locale(&self, known: Option<&str>) -> bool {
        self.0.is_locale(known)
    }

    fn time_zone(&self) -> Option<String> {
        self.0.time_zone()
    }

    fn is_time_zone(&self, known: Option<&str>) -> bool {
        self.0.is_time_zone(known)
    }

    fn print(&self, line: &str) {
        self.0.print(line);
    }

    fn has_realm(&self, owner: u16) -> bool {
        can_enter(owner)
    }

    fn enter_realm(&self, _: &mut f::Scope<'_, '_>, owner: u16) {
        let cx = current();
        cx.enter(unsafe { owner_realm(owner) }.unwrap_or_else(|| cx.realm()));
    }

    fn leave_realm(&self, _: &mut f::Scope<'_, '_>) {
        current().leave();
    }

    fn take_job<'scope>(
        &self,
        _: &f::Scope<'scope, '_>,
        job: f::Job<'scope>,
    ) -> Option<f::Job<'scope>> {
        let cx = current();
        // The queue is traced, so the job may outlive the scope it was made in.
        let job = unsafe { std::mem::transmute::<f::Job<'scope>, f::Job<'static>>(job) };
        cx.tasks.push(cx, job);
        None
    }

    fn rejection<'scope>(
        &self,
        _: &f::Scope<'scope, '_>,
        promise: f::JsObject<'scope>,
        handled: bool,
    ) -> bool {
        let cx = current();
        let promise = unsafe { std::mem::transmute::<f::JsObject<'scope>, Object>(promise) };
        cx.tasks.rejection(cx, promise, handled)
    }

    fn code_for_eval<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        object: f::JsObject<'scope>,
    ) -> Result<Option<f::JsString<'scope>>, f::Error> {
        let object = unsafe { std::mem::transmute::<f::JsObject<'scope>, Object>(object) };
        let code = code_for_eval(current(), object)?;
        Ok(unsafe { std::mem::transmute::<Option<Str>, Option<f::JsString<'scope>>>(code) })
    }

    fn allow_code<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        code: &str,
        from: f::CodeSource<'_, 'scope>,
    ) -> Result<(), f::Error> {
        let from = unsafe {
            std::mem::transmute::<f::CodeSource<'_, 'scope>, f::CodeSource<'_, 'static>>(from)
        };
        allow_code(current(), code, from)
    }

    fn response_body<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        source: f::Value<'scope>,
    ) -> Result<f::JsObject<'scope>, f::Error> {
        let source = unsafe { std::mem::transmute::<f::Value<'scope>, Value>(source) };
        let body = response_body(current(), source)?;
        Ok(unsafe { std::mem::transmute::<Object, f::JsObject<'scope>>(body) })
    }
}

/// What a new realm gets.
pub(crate) fn intrinsics() -> impl f::Intrinsics {
    j8::executor::WebAssembly::from(j8::builtins::Builtins).streaming()
}

pub(crate) unsafe fn JS_Init() -> bool {
    true
}

pub(crate) unsafe fn JS_ShutDown() {}

pub(crate) unsafe fn JS_NewContext(
    _maxbytes: u32,
    parentRuntime: *mut root::JSRuntime,
) -> *mut root::JSContext {
    let platform = Box::into_raw(Box::new(HostPlatform::default()));
    let params = f::CreateParams {
        // Rust's tracing hooks run on this thread only (see `leave_to_caller`). The page stands still while these mark,
        // and with twice as many it does for little more than half as long.
        collector_threads: std::num::NonZeroUsize::new((f::Pool::threads(&*platform) / 2).clamp(1, 8)),
        // Only a worker's thread may wait for others. That of a page has the user waiting.
        allow_atomics_wait: !parentRuntime.is_null(),
        ..Default::default()
    };
    let isolate = Box::into_raw(Box::new(f::Isolate::new(&*platform, params)));
    // Somebody looks at a page, its workers are behind it.
    let tier = j8::cranelift::Cranelift::default();
    let tier = if parentRuntime.is_null() { tier } else { tier.behind() };
    let mut executor = Executor::default().with_wasm_tier(tier);
    // Workers have none.
    let host = parentRuntime.is_null().then(debug::take_host).flatten();
    let hook: *const debug::Hook = host.map_or(ptr::null(), |host| Box::into_raw(Box::new(debug::Hook::new(host))));
    if let Some(hook) = hook.as_ref() {
        executor = executor.with_debugger(hook);
    }
    let executor = Box::into_raw(Box::new(executor));
    // Servo's allocator is sanderling-memory, on Linux, Windows and macOS.
    (*executor).held_words.set(Some(j8::platform::Held::words));
    let context = (*isolate).create_context(&intrinsics());
    let scope = f::Isolate::open(isolate, &context, &*executor);
    let cx = Box::into_raw(Box::new(Cx {
        rooting: UnsafeCell::new(std::mem::zeroed()),
        scope: Cell::new(Box::into_raw(Box::new(scope))),
        executor,
        isolate,
        platform,
        realms: Default::default(),
        frames: Default::default(),
        resolving: Default::default(),
        terminated: Cell::new(false),
        roots: Default::default(),
        tasks: Default::default(),
        scripts: std::sync::Arc::new(Scripts::new(!hook.is_null())),
        reports: Default::default(),
        options: Default::default(),
        modules: Default::default(),
        handle: (*isolate).handle(),
        collecting: Cell::new(false),
        collect_after_script: Cell::new(false),
        warning_reporter: Cell::new(None),
        destroy_principals: Cell::new(None),
        hook,
    }));
    (*executor).module_hooks.set(j8::executor::ModuleHooks {
        import: Some(dynamic_import),
        meta: Some(module_meta),
    });
    let on_interrupt = if hook.is_null() { interrupted } else { debug::interrupted_with_debugger };
    (*executor).interrupt_hook.set(Some(on_interrupt));
    (*executor).unseen_writes.set(true);
    CURRENT.with(|c| c.set(cx));
    (*cx).realms.borrow_mut().push(RealmData::new((*cx).scope(), || (*cx).scope().context, None));
    (*cx).install_roots();
    if let Some(hook) = hook.as_ref() {
        hook.started((*isolate).handle());
    }
    cx.cast()
}

pub(crate) unsafe fn JS_DestroyContext(cx: *mut root::JSContext) {
    let cx = cx as *mut Cx;
    stop_event_loop_dispatch(&*cx);
    (*cx).drop_roots();
    (*cx).realms.borrow_mut().clear();
    (*cx).tasks.clear();
    let scope = *Box::from_raw((*cx).scope.get());
    f::Isolate::close((*cx).isolate, scope);
    drop(Box::from_raw((*cx).executor));
    if !(*cx).hook.is_null() {
        drop(Box::from_raw((*cx).hook.cast_mut()));
        (*cx).hook = ptr::null();
    }
    // Finalizes every object; the realms go with their globals. `current` still answers.
    drop(Box::from_raw((*cx).isolate));
    drop(Box::from_raw((*cx).platform));
    CURRENT.with(|c| c.set(ptr::null()));
    drop(Box::from_raw(cx));
}

pub(crate) unsafe fn JS_GetRuntime(cx: *mut root::JSContext) -> *mut root::JSRuntime {
    // One runtime for each context: they share an address.
    cx.cast()
}

/// `JSGC_MAX_NURSERY_BYTES` is how much scripts can make at least from now on before a collection is
/// due. The size of the heap decides whether it is more.
pub(crate) unsafe fn JS_SetGCParameter(
    cx: *mut root::JSContext,
    key: root::JSGCParamKey,
    value: u32,
) {
    if key == root::JSGCParamKey::JSGC_MAX_NURSERY_BYTES {
        let gc = Cx::from_raw(cx).scope().mc.gc_scope();
        // What was made up to now would otherwise be taken from it.
        let least = match value as usize {
            0 => 0,
            room => gc.taken_since_collection() + room,
        };
        gc.set_least_collect_threshold(least);
    }
}

pub(crate) unsafe fn JS_SetNativeStackQuota(
    _cx: *mut root::JSContext,
    _systemCodeStackSize: root::JS::NativeStackSize,
    _trustedScriptStackSize: root::JS::NativeStackSize,
    _untrustedScriptStackSize: root::JS::NativeStackSize,
) {
}

pub(crate) unsafe fn InitSelfHostedCode(
    _cx: *mut root::JSContext,
    _cache: root::JS::SelfHostedCache,
    _writer: root::JS::SelfHostedWriter,
) -> bool {
    true
}

pub(crate) unsafe fn SetWarningReporter(
    cx: *mut root::JSContext,
    reporter: root::JS::WarningReporter,
) -> root::JS::WarningReporter {
    Cx::from_raw(cx).warning_reporter.replace(reporter)
}
