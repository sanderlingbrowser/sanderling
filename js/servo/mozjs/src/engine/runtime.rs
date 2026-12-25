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

    fn time_zone(&self) -> Option<String> {
        self.0.time_zone()
    }

    fn print(&self, line: &str) {
        self.0.print(line);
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
    _parentRuntime: *mut root::JSRuntime,
) -> *mut root::JSContext {
    let platform = Box::into_raw(Box::new(HostPlatform::default()));
    let params = f::CreateParams {
        // Rust's tracing hooks run on this thread only (see `leave_to_caller`).
        collector_threads: std::num::NonZeroUsize::new((f::Pool::threads(&*platform) / 2).clamp(1, 4)),
        ..Default::default()
    };
    let isolate = Box::into_raw(Box::new(f::Isolate::new(&*platform, params)));
    let executor = Box::into_raw(Box::new(Executor::default().with_wasm_tier(j8::cranelift::Cranelift::default())));
    // Servo's allocator is mimalloc, on Linux, Windows and macOS.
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
        scripts: Default::default(),
        reports: Default::default(),
        options: Default::default(),
        modules: Default::default(),
        handle: (*isolate).handle(),
        collecting: Cell::new(false),
        collect_after_script: Cell::new(false),
        warning_reporter: Cell::new(None),
        destroy_principals: Cell::new(None),
    }));
    (*executor).module_hooks.set(j8::executor::ModuleHooks {
        import: Some(dynamic_import),
        meta: Some(module_meta),
    });
    (*executor).interrupt_hook.set(Some(interrupted));
    (*executor).unseen_writes.set(true);
    CURRENT.with(|c| c.set(cx));
    (*cx).realms.borrow_mut().push(RealmData::new((*cx).scope(), || (*cx).scope().context, None));
    (*cx).install_roots();
    cx.cast()
}

pub(crate) unsafe fn JS_DestroyContext(cx: *mut root::JSContext) {
    let cx = cx as *mut Cx;
    (*cx).drop_roots();
    (*cx).realms.borrow_mut().clear();
    (*cx).tasks.clear();
    let scope = *Box::from_raw((*cx).scope.get());
    f::Isolate::close(scope);
    drop(Box::from_raw((*cx).executor));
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

/// `JSGC_MAX_NURSERY_BYTES` is how much scripts can make at least before a collection is due. The
/// size of the heap decides whether it is more.
pub(crate) unsafe fn JS_SetGCParameter(
    cx: *mut root::JSContext,
    key: root::JSGCParamKey,
    value: u32,
) {
    if key == root::JSGCParamKey::JSGC_MAX_NURSERY_BYTES {
        let gc = Cx::from_raw(cx).scope().mc.gc_scope();
        gc.set_least_collect_threshold(value as usize);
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
