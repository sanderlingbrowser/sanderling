/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Settings and services of SpiderMonkey's that mean nothing here, and other small calls.

use std::sync::atomic::{AtomicPtr, Ordering};

use super::*;

type HandleObject = root::JS::HandleObject;

pub(crate) struct Options {
    /// Written by the embedder through the address it is given.
    context: UnsafeCell<root::JS::ContextOptions>,
    /// Called as a script's private value is kept and let go.
    pub add_ref: Cell<root::JS::ScriptPrivateReferenceHook>,
    pub release: Cell<root::JS::ScriptPrivateReferenceHook>,
    interrupt: Cell<root::JSInterruptCallback>,
    /// Reads the body of a response, and throws the error for a number.
    consume: Cell<(root::JS::ConsumeStreamCallback, root::JS::ReportStreamErrorCallback)>,
    security: Cell<*const root::JSSecurityCallbacks>,
    pub preparer: Cell<crate::glue::InvokeScriptPreparerHook>,
    /// How to wrap objects; see `across`.
    pub wrap: Cell<*const root::JSWrapObjectCallbacks>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            context: UnsafeCell::new(unsafe { std::mem::zeroed() }),
            add_ref: Cell::new(None),
            release: Cell::new(None),
            interrupt: Cell::new(None),
            consume: Cell::new((None, None)),
            security: Cell::new(ptr::null()),
            preparer: Cell::new(None),
            wrap: Cell::new(ptr::null()),
        }
    }
}

// Nothing to do: there is no JIT to tune, and objects have one kind of memory.

pub(crate) unsafe fn AddAssociatedMemory(
    _: *mut root::JSObject,
    _: usize,
    _: root::JS::MemoryUse,
) {}

pub(crate) unsafe fn RemoveAssociatedMemory(
    _: *mut root::JSObject,
    _: usize,
    _: root::JS::MemoryUse,
) {}

pub(crate) unsafe fn AssertSameCompartment(_: *mut root::JSContext, _: *mut root::JSObject) {}

pub(crate) unsafe fn DisableJitBackend() {}

pub(crate) unsafe fn InitConsumeStreamCallback(
    cx: *mut root::JSContext,
    consume: root::JS::ConsumeStreamCallback,
    report: root::JS::ReportStreamErrorCallback,
) {
    Cx::from_raw(cx).options.consume.set((consume, report));
}

pub(crate) unsafe fn InitializeMemoryReporter(_: crate::glue::WantToMeasure) {}

pub(crate) unsafe fn JS_InitReadPrincipalsCallback(
    _: *mut root::JSContext,
    _: root::JSReadPrincipalsOp,
) {}

pub(crate) unsafe fn JS_SetGCCallback(
    _: *mut root::JSContext,
    _: root::JSGCCallback,
    _: *mut c_void,
) {}

pub(crate) unsafe fn JS_SetGlobalJitCompilerOption(
    _: *mut root::JSContext,
    _: root::JSJitCompilerOption,
    _: u32,
) {}

pub(crate) unsafe fn JS_SetOffthreadIonCompilationEnabled(_: *mut root::JSContext, _: bool) {}

pub(crate) unsafe fn JS_SetSecurityCallbacks(
    cx: *mut root::JSContext,
    callbacks: *const root::JSSecurityCallbacks,
) {
    Cx::from_raw(cx).options.security.set(callbacks);
}

pub(crate) unsafe fn JS_GetSecurityCallbacks(
    cx: *mut root::JSContext,
) -> *const root::JSSecurityCallbacks {
    Cx::from_raw(cx).options.security.get()
}

/// What stands for `object` as code, by the embedder's answer.
pub(crate) fn code_for_eval(cx: &Cx, object: Object) -> Result<Option<Str>, f::Error> {
    let callbacks = unsafe { cx.options.security.get().as_ref() };
    let Some(code) = callbacks.and_then(|c| c.codeForEvalGets) else { return Ok(None) };
    let _held = cx.raw();
    let object = from_object(object);
    let mut text = ptr::null_mut();
    if !unsafe { code(cx.as_raw(), handle(&object), handle_mut(&mut text)) } {
        return Err(cx.failure());
    }
    Ok((!text.is_null()).then(|| to_str(text)))
}

/// Asks the page's content security policy about code from `eval` or `Function`.
pub(crate) fn allow_code(
    cx: &Cx,
    code: &str,
    from: f::CodeSource<'_, 'static>,
) -> Result<(), f::Error> {
    use root::JS::CompilationType as T;
    let callbacks = unsafe { cx.options.security.get().as_ref() };
    let Some(allows) = callbacks.and_then(|c| c.contentSecurityPolicyAllows) else {
        return Ok(());
    };
    let _held = cx.raw();
    let a = cx.scope();
    let string = |s: &str| from_str(a.string(s));
    let code = string(code);
    let (kind, texts, body_text, args, body): (_, Vec<_>, _, Vec<_>, _) = match from {
        f::CodeSource::Eval { direct, value } => {
            let kind = if direct { T::DirectEval } else { T::IndirectEval };
            (kind, Vec::new(), code, Vec::new(), value)
        }
        f::CodeSource::Function { parameters, texts, body, body_text } => {
            let body_text = string(body_text);
            let texts = texts.iter().map(|t| string(t)).collect();
            let args = parameters.iter().map(|v| from_value(*v)).collect();
            (T::Function, texts, body_text, args, body.unwrap_or(Value::Undefined))
        }
        f::CodeSource::WebAssembly => (T::Undefined, Vec::new(), code, Vec::new(), Value::Undefined),
    };
    let body = from_value(body);
    let mut allowed = false;
    let done = unsafe {
        let kind_of_code = match from {
            f::CodeSource::WebAssembly => root::JS::RuntimeCode::WASM,
            _ => root::JS::RuntimeCode::JS,
        };
        let (texts, args) = (list_handle(&texts), list_handle(&args));
        let (code, body_text) = (handle(&code), handle(&body_text));
        allows(
            cx.as_raw(), kind_of_code, code, kind, texts, body_text, args, handle(&body), &mut allowed,
        )
    };
    match (done, allowed) {
        (false, _) => Err(cx.failure()),
        (true, true) => Ok(()),
        (true, false) => {
            let what = match kind {
                T::Function => "Function",
                T::Undefined => "WebAssembly",
                _ => "eval",
            };
            Err(a.throw(f::ErrorKind::Eval, &format!("call to {what}() blocked by CSP")))
        }
    }
}

pub(crate) unsafe fn JS_SetTrustedPrincipals(
    _: *mut root::JSContext,
    _: *mut root::JSPrincipals,
) {}

pub(crate) unsafe fn SetDOMCallbacks(_: *mut root::JSContext, callbacks: *const root::js::DOMCallbacks) {
    DOM_CALLBACKS.store(callbacks.cast_mut(), Ordering::Relaxed);
}

/// The same for all runtimes, and there as long as the program.
static DOM_CALLBACKS: AtomicPtr<root::js::DOMCallbacks> = AtomicPtr::new(ptr::null_mut());

/// Whether the objects of `class`, which is one of a page, have the interface that `info` is of a member of.
#[inline]
pub(super) unsafe fn has_interface_of(class: *const root::JSClass, info: &root::JSJitInfo) -> bool {
    let callbacks = DOM_CALLBACKS.load(Ordering::Relaxed).as_ref();
    callbacks.and_then(|all| all.instanceClassMatchesProto).is_some_and(|matches| {
        matches(class, info.__bindgen_anon_2.protoID.into(), info.__bindgen_anon_3.depth.into())
    })
}

pub(crate) unsafe fn SetPreserveWrapperCallbacks(
    _: *mut root::JSContext,
    _: root::js::PreserveWrapperCallback,
    _: root::js::HasReleasedWrapperCallback,
) {}

pub(crate) unsafe fn SetProcessBuildIdOp(_: root::JS::BuildIdOp) {}

/// For `Atomics.waitAsync`, the only thing here that ends on another thread: the callback has the event loop call `DispatchableRun`, which settles all
/// waits that are over. Not called any more once the context is destroyed (see `stop_event_loop_dispatch`).
pub(crate) unsafe fn SetUpEventLoopDispatch(
    cx: *mut root::JSContext,
    callback: crate::glue::RustDispatchToEventLoopCallback,
    _: root::JS::AsyncTaskStartedCallback,
    _: root::JS::AsyncTaskFinishedCallback,
    closure: *mut c_void,
) {
    /// The embedder keeps it until the context is gone, and lets any thread use it.
    struct Closure(*mut c_void);
    unsafe impl Send for Closure {}

    let closure = Closure(closure);
    let bell = callback.map(|callback| -> f::WaitsBell {
        Box::new(move || {
            let closure = &closure;
            // There is nothing to tell apart, so the embedder gets no address of ours.
            unsafe { callback(closure.0, ptr::null_mut()) };
        })
    });
    Cx::from_raw(cx).scope().set_waits_bell(bell);
}

/// Returns once no other thread uses the callback any more.
pub(super) fn stop_event_loop_dispatch(cx: &Cx) {
    cx.scope().set_waits_bell(None);
}

pub(crate) unsafe fn DispatchableRun(
    cx: *mut root::JSContext,
    _: *mut crate::glue::DispatchablePointer,
    shutting_down: root::JS::Dispatchable_MaybeShuttingDown,
) {
    if shutting_down == root::JS::Dispatchable_MaybeShuttingDown::NotShuttingDown {
        let cx = Cx::from_raw(cx);
        let settled = cx.scope().settle_waits(is_there);
        cx.checked(settled);
    }
}

pub(crate) unsafe fn StreamConsumerNoteResponseURLs(
    _: *mut root::JS::StreamConsumer,
    _: *const std::ffi::c_char,
    _: *const std::ffi::c_char,
) {}

/// What a SpiderMonkey `JS::StreamConsumer*` points to: collects the body of a response. Lives
/// until the end of the body, an error, or the refusal of the response.
struct Body {
    bytes: Vec<u8>,
    /// Gets the bytes. A root while this lives.
    promise: JSVal,
}

impl Body {
    unsafe fn alloc(cx: &Cx, promise: Object) -> *mut Self {
        let promise = crate::sys::jsval::ObjectValue(from_object(promise));
        let this = Box::into_raw(Box::new(Self { bytes: Vec::new(), promise }));
        AddRawValueRoot(cx.as_raw(), &mut (*this).promise, ptr::null());
        this
    }

    /// The bytes and the promise, with which this ends.
    unsafe fn finish(this: *mut Self, cx: &Cx) -> (Vec<u8>, Object) {
        RemoveRawValueRoot(cx.as_raw(), &mut (*this).promise);
        let this = Box::from_raw(this);
        (this.bytes, to_object(this.promise.to_object()))
    }
}

/// A promise of an `ArrayBuffer` with the body of the response `source`.
pub(crate) fn response_body(cx: &Cx, source: Value) -> Result<Object, f::Error> {
    let a = cx.scope();
    let (Some(consume), Some(source)) = (cx.options.consume.get().0, source.as_object()) else {
        return Err(a.throw(f::ErrorKind::Type, "expected a Response"));
    };
    let _held = cx.raw();
    let promise = a.new_promise();
    let source = from_object(source);
    unsafe {
        let body = Body::alloc(cx, promise);
        if consume(cx.as_raw(), handle(&source), root::JS::MimeType::Wasm, body.cast()) {
            Ok(promise)
        } else {
            Body::finish(body, cx);
            Err(cx.failure())
        }
    }
}

pub(crate) unsafe fn StreamConsumerStreamEnd(consumer: *mut root::JS::StreamConsumer) {
    let cx = current();
    let _held = cx.raw();
    let (bytes, promise) = Body::finish(consumer.cast(), cx);
    let a = cx.scope();
    let _ = match new_buffer(cx, bytes.into()) {
        Ok(buffer) => a.resolve_promise(promise, buffer.into()),
        Err(_) => Ok(a.reject_promise(promise, a.take_exception())),
    };
}

pub(crate) unsafe fn StreamConsumerStreamError(
    consumer: *mut root::JS::StreamConsumer,
    code: usize,
) {
    let cx = current();
    let _held = cx.raw();
    let (_, promise) = Body::finish(consumer.cast(), cx);
    if let Some(report) = cx.options.consume.get().1 {
        report(cx.as_raw(), code);
    }
    let a = cx.scope();
    a.reject_promise(promise, a.take_exception());
}

pub(crate) unsafe fn StreamConsumerConsumeChunk(
    consumer: *mut root::JS::StreamConsumer,
    begin: *const u8,
    length: usize,
) -> bool {
    if length > 0 {
        let body = &mut *consumer.cast::<Body>();
        body.bytes.extend_from_slice(std::slice::from_raw_parts(begin, length));
    }
    true
}

pub(crate) unsafe fn SetBuildId(
    _: *mut root::JS::BuildIdCharVector,
    _: *const std::ffi::c_char,
    _: usize,
) -> bool {
    true
}

pub(crate) unsafe fn JS_DefineDebuggerObject(
    _: *mut root::JSContext,
    _: root::JS::HandleObject,
) -> bool {
    true
}

pub(crate) unsafe fn IsSharableCompartment(_: *mut root::JS::Compartment) -> bool {
    false
}

pub(crate) unsafe fn IsSystemCompartment(_: *mut root::JS::Compartment) -> bool {
    false
}

pub(crate) unsafe fn SetGCSliceCallback(
    _: *mut root::JSContext,
    _: root::JS::GCSliceCallback,
) -> root::JS::GCSliceCallback {
    None
}

pub(crate) unsafe fn JS_GetGCParameter(cx: *mut root::JSContext, key: root::JSGCParamKey) -> u32 {
    match key {
        root::JSGCParamKey::JSGC_BYTES => {
            u32::try_from(Cx::from_raw(cx).scope().mc.gc_scope().used()).unwrap_or(u32::MAX)
        },
        _ => 0,
    }
}

/// Stacks are checked against their real end.
pub(crate) unsafe fn ThreadStackQuotaForSize(stackSize: usize) -> root::JS::NativeStackSize {
    stackSize
}

pub(crate) unsafe fn ContextOptionsRef(cx: *mut root::JSContext) -> *mut root::JS::ContextOptions {
    Cx::from_raw(cx).options.context.get()
}

pub(crate) unsafe fn GCTraceKindToAscii(_: root::JS::TraceKind) -> *const c_char {
    c"value".as_ptr()
}

pub(crate) unsafe fn RuntimeHeapState() -> root::JS::HeapState {
    // Finalizers and tracers are the only code that runs while the heap is busy.
    match try_current() {
        _ if class::Finalizing::is_on() => root::JS::HeapState::MajorCollecting,
        Some(cx) if cx.collecting.get() => root::JS::HeapState::MajorCollecting,
        _ => root::JS::HeapState::Idle,
    }
}

pub(crate) unsafe fn CollectServoSizes(
    cx: *mut root::JSContext,
    sizes: *mut root::JS::ServoSizes,
    _: crate::glue::GetSize,
) -> bool {
    let gc = Cx::from_raw(cx).scope().mc.gc_scope();
    (*sizes).gcHeapUsed += gc.used();
    (*sizes).mallocHeap += gc.external();
    true
}

pub(crate) unsafe fn JS_AddInterruptCallback(
    cx: *mut root::JSContext,
    callback: root::JSInterruptCallback,
) -> bool {
    Cx::from_raw(cx).options.interrupt.set(callback);
    true
}

/// Called from any thread: `cx` calls its interrupt callback soon, and stops the script if that
/// says so.
pub(crate) unsafe fn JS_RequestInterruptCallback(cx: *mut root::JSContext) {
    Cx::from_raw(cx).handle.interrupt();
}

/// Also says whether what runs has to end for good.
pub(crate) fn asked_to_end(a: &mut f::Scope<'_, '_>) -> bool {
    let cx = current();
    // Whoever asked for the interrupt, the callback runs too: requests that come together are one.
    sampling::take(cx);
    if let Some(callback) = cx.options.interrupt.get() {
        if !unsafe { callback(cx.as_raw()) } {
            a.stop.request();
            return true;
        }
    }
    false
}

pub(crate) fn interrupted(a: &mut f::Scope<'_, '_>) {
    asked_to_end(a);
}

pub(crate) unsafe fn SetScriptPrivateReferenceHooks(
    _: *mut root::JSRuntime,
    addRefHook: root::JS::ScriptPrivateReferenceHook,
    releaseHook: root::JS::ScriptPrivateReferenceHook,
) {
    let options = &current().options;
    options.add_ref.set(addRefHook);
    options.release.set(releaseHook);
}

pub(crate) unsafe fn RegisterScriptEnvironmentPreparer(
    cx: *mut root::JSContext,
    hook: crate::glue::InvokeScriptPreparerHook,
) {
    Cx::from_raw(cx).options.preparer.set(hook);
}

pub(crate) unsafe fn JS_IterateCompartments(
    cx: *mut root::JSContext,
    data: Data,
    compartmentCallback: root::JSIterateCompartmentCallback,
) {
    let callback = compartmentCallback.expect("a callback");
    for realm in all_realms() {
        if callback(cx, data, realm.cast()) == root::JS::CompartmentIterResult::Stop {
            break;
        }
    }
}

pub(crate) unsafe fn CurrentGlobal(cx: *mut root::JSContext) -> *const *mut root::JSObject {
    // The place is the realm's, which lives as long as the global.
    Cx::from_raw(cx).realm().global_place()
}

pub(crate) unsafe fn GetFunctionRealm(
    _: *mut root::JSContext,
    objArg: HandleObject,
) -> *mut root::JS::Realm {
    object_realm(UnwrapObjectStatic(*objArg.ptr)).as_raw()
}

pub(crate) unsafe fn GetRealmKeyObject(cx: *mut root::JSContext) -> *mut root::JSObject {
    from_object(Cx::from_raw(cx).scope().context.object_proto)
}

pub(crate) unsafe fn RealmBehaviorsRef(
    realm: *mut root::JS::Realm,
) -> *const root::JS::RealmBehaviors {
    &RealmData::from_raw(realm).behaviors
}

pub(crate) unsafe fn RealmCreationOptionsRef(
    realm: *mut root::JS::Realm,
) -> *const root::JS::RealmCreationOptions {
    &RealmData::from_raw(realm).creation
}

pub(crate) unsafe fn JS_NewEnumerateStandardClasses(
    _: *mut root::JSContext,
    _: HandleObject,
    _: root::JS::MutableHandleIdVector,
    _: bool,
) -> bool {
    // They are all on the global from the start.
    true
}

/// Not kept: such an object (a window, `Object.prototype`) can still get another prototype.
pub(crate) unsafe fn JS_SetImmutablePrototype(
    _: *mut root::JSContext,
    _: HandleObject,
    succeeded: *mut bool,
) -> bool {
    *succeeded = true;
    true
}

pub(crate) unsafe fn JS_InitializePropertiesFromCompatibleNativeObject(
    cx: *mut root::JSContext,
    dst: HandleObject,
    src: HandleObject,
) -> bool {
    let cx = Cx::from_raw(cx);
    // Every event of a page comes here, with one property.
    if to_object(*dst.ptr).get().start_with(cx.scope().mc, to_object(*src.ptr).get()) {
        return true;
    }
    let r = cx.scope().own_property_keys(to_object(*src.ptr));
    let Some(keys) = cx.checked(r) else { return false };
    for key in keys {
        let r = cx.scope().get_own_property(to_object(*src.ptr), key.key());
        let Some(Some(p)) = cx.checked(r) else { return false };
        let r = cx.scope().define_property_or_throw(to_object(*dst.ptr), key.key(), p.into());
        if cx.checked(r).is_none() {
            return false;
        }
    }
    true
}

// The outcome of a native getter, setter or method that the caller specialised.

pub(crate) unsafe fn CallJitGetterOp(
    info: *const root::JSJitInfo,
    cx: *mut root::JSContext,
    thisObj: HandleObject,
    specializedThis: Data,
    _argc: std::ffi::c_uint,
    vp: *mut JSVal,
) -> bool {
    let getter = (*info).__bindgen_anon_1.getter.expect("a getter");
    let args = root::JSJitGetterCallArgs { _base: root::JS::MutableHandle::from_marked_location(vp) };
    getter(cx, thisObj, specializedThis, args)
}

pub(crate) unsafe fn CallJitSetterOp(
    info: *const root::JSJitInfo,
    cx: *mut root::JSContext,
    thisObj: HandleObject,
    specializedThis: Data,
    argc: std::ffi::c_uint,
    vp: *mut JSVal,
) -> bool {
    let setter = (*info).__bindgen_anon_1.setter.expect("a setter");
    let mut undefined = crate::sys::jsval::UndefinedValue();
    let arg = if argc > 0 { vp.add(2) } else { &raw mut undefined };
    let args = root::JSJitSetterCallArgs { _base: root::JS::MutableHandle::from_marked_location(arg) };
    setter(cx, thisObj, specializedThis, args)
}

pub(crate) unsafe fn CallJitMethodOp(
    info: *const root::JSJitInfo,
    cx: *mut root::JSContext,
    thisObj: HandleObject,
    specializedThis: Data,
    argc: u32,
    vp: *mut JSVal,
) -> bool {
    let method = (*info).__bindgen_anon_1.method.expect("a method");
    let mut args: root::JSJitMethodCallArgs = std::mem::zeroed();
    args.argv_ = vp.add(2);
    args.argc_ = argc;
    args.set_constructing_((*vp.add(1)).is_magic());
    method(cx, thisObj, specializedThis, &args)
}

// Principals made by Rust.

#[repr(C)]
struct RustPrincipals {
    base: root::JSPrincipals,
    private: Data,
}

pub(crate) unsafe fn CreateRustJSPrincipals(
    _: *const crate::glue::JSPrincipalsCallbacks,
    privateData: Data,
) -> *mut root::JSPrincipals {
    let base = std::mem::zeroed();
    Box::into_raw(Box::new(RustPrincipals { base, private: privateData })).cast()
}

pub(crate) unsafe fn DestroyRustJSPrincipals(principals: *mut root::JSPrincipals) {
    drop(Box::from_raw(principals.cast::<RustPrincipals>()));
}

pub(crate) unsafe fn GetRustJSPrincipalsPrivate(principals: *mut root::JSPrincipals) -> Data {
    (*principals.cast::<RustPrincipals>()).private
}

// Lists of objects that Rust owns are rooted while they exist.

pub(crate) unsafe fn CreateRootedObjectVector(
    aCx: *mut root::JSContext,
) -> *mut root::JS::PersistentRootedObjectVector {
    let v = Box::into_raw(Box::<Vec<*mut root::JSObject>>::default());
    Cx::from_raw(aCx).roots.objects.borrow_mut().push(v);
    v.cast()
}

pub(crate) unsafe fn DeleteRootedObjectVector(v: *mut root::JS::PersistentRootedObjectVector) {
    if let Some(cx) = try_current() {
        cx.roots.objects.borrow_mut().retain(|p| !ptr::eq(*p, v.cast()));
    }
    drop(Box::from_raw(v.cast::<Vec<*mut root::JSObject>>()));
}

pub(crate) unsafe fn GetObjectVectorAddress(v: *mut root::JS::PersistentRootedObjectVector) -> Data {
    v.cast()
}

// Lists that hooks are given: a stand-in for SpiderMonkey's vector, made by `list_handle`.

/// A handle to `list` for hooks that read it.
pub(crate) fn list_handle<T, U>(list: &Vec<T>) -> root::JS::Handle<U> {
    root::JS::Handle { _phantom_0: std::marker::PhantomData, ptr: ptr::from_ref(list).cast() }
}

pub(crate) unsafe fn StackGCVectorStringLength(
    vec: root::JS::Handle<root::JS::StackGCVector<*mut root::JSString, root::js::TempAllocPolicy>>,
) -> u32 {
    (*vec.ptr.cast::<Vec<*mut root::JSString>>()).len() as u32
}

pub(crate) unsafe fn StackGCVectorStringAtIndex(
    vec: root::JS::Handle<root::JS::StackGCVector<*mut root::JSString, root::js::TempAllocPolicy>>,
    index: u32,
) -> *const *mut root::JSString {
    &(&*vec.ptr.cast::<Vec<*mut root::JSString>>())[index as usize]
}

pub(crate) unsafe fn StackGCVectorValueLength(
    vec: root::JS::Handle<root::JS::StackGCVector<root::JS::Value, root::js::TempAllocPolicy>>,
) -> u32 {
    (*vec.ptr.cast::<Vec<JSVal>>()).len() as u32
}

pub(crate) unsafe fn StackGCVectorValueAtIndex(
    vec: root::JS::Handle<root::JS::StackGCVector<root::JS::Value, root::js::TempAllocPolicy>>,
    index: u32,
) -> *const JSVal {
    &(&*vec.ptr.cast::<Vec<JSVal>>())[index as usize]
}


pub(crate) unsafe fn JS_RequestInterruptCallbackCanWait(cx: *mut root::JSContext) {
    JS_RequestInterruptCallback(cx);
}

pub(crate) unsafe fn RUST_js_GetErrorMessage(
    _: Data,
    _: u32,
) -> *const root::JSErrorFormatString {
    ptr::null()
}

pub(crate) unsafe fn AppendToRootedObjectVector(
    v: *mut root::JS::PersistentRootedObjectVector,
    obj: *mut root::JSObject,
) -> bool {
    (*v.cast::<Vec<*mut root::JSObject>>()).push(obj);
    true
}

/// The engine keeps no machine code for animations in particular.
pub(crate) unsafe fn NotifyAnimationActivity(_: *mut root::JSObject) {}
