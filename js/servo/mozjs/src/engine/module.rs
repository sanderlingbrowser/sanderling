/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */
//! ES modules.
//!
//! The embedder loads modules itself: `LoadRequestedModules1` walks the graph (ECMA-262's
//! GraphLoadingState) and asks its hook for each request that is not loaded yet, which answers
//! with `FinishLoadingImportedModule`. What was loaded is given to the engine when the module is
//! linked.
//!
//! Module records, requests and loads are objects of classes of our own, with all their state in
//! slots, so that the collector sees it.

use super::*;
use crate::rooted;
use crate::sys::jsval::{
    BooleanValue, Int32Value, ObjectOrNullValue, ObjectValue, StringValue, UndefinedValue,
};

type HandleObject = root::JS::Handle<*mut root::JSObject>;
type HandleValue = root::JS::Handle<JSVal>;

#[derive(Default)]
pub(crate) struct Modules {
    load: Cell<root::JS::ModuleLoadHook>,
    metadata: Cell<root::JS::ModuleMetadataHook>,
}

static MODULE: root::JSClass = class(c"Module", 0);
static REQUEST: root::JSClass = class(c"ModuleRequest", 0);
static LOAD: root::JSClass = class(c"GraphLoadingState", 0);

/// Slots of a module record; after them come, for each request, the module it loaded and the
/// request's object.
mod module {
    /// The module's number in the engine.
    pub const INDEX: usize = 0;
    /// The `JSScript*`; undefined if the module is not JavaScript.
    pub const SCRIPT: usize = 1;
    /// The private value of a module without a script.
    pub const PRIVATE: usize = 2;
    /// Whether everything below it was loaded once.
    pub const LOADED: usize = 3;
    /// The load that visited it last.
    pub const VISITOR: usize = 4;
    pub const REQUESTS: usize = 5;
}

/// Slots of a request.
mod request {
    pub const SPECIFIER: usize = 0;
    pub const TYPE: usize = 1;
    /// The module it is in and its place there; null for `import()`.
    pub const REFERRER: usize = 2;
    pub const PLACE: usize = 3;
}

/// Slots of a load.
mod load {
    pub const PROMISE: usize = 0;
    pub const HOST_DEFINED: usize = 1;
    pub const LOADING: usize = 2;
    pub const PENDING: usize = 3;
    pub const ROOT: usize = 4;
}

unsafe fn is(obj: *mut root::JSObject, class: &'static root::JSClass) -> bool {
    !obj.is_null() && ptr::eq(object_class(obj), class)
}

unsafe fn get(obj: *mut root::JSObject, slot: usize) -> JSVal {
    object_data(obj).expect("a record").slots[slot].get()
}

unsafe fn set(obj: *mut root::JSObject, slot: usize, v: JSVal) {
    object_data(obj).expect("a record").slots[slot].set(v);
}

unsafe fn requests(module: *mut root::JSObject) -> usize {
    (object_data(module).expect("a module").slots.len() - module::REQUESTS) / 2
}

fn loaded_slot(i: usize) -> usize {
    module::REQUESTS + 2 * i
}

/// The record of module `index` of the current realm.
unsafe fn new_module(cx: &Cx, index: u32, script: Option<*mut Script>, n: usize) -> *mut root::JSObject {
    let mut slots = vec![UndefinedValue(); module::REQUESTS + 2 * n];
    slots[module::INDEX] = Int32Value(index as i32);
    if let Some(script) = script {
        slots[module::SCRIPT] = crate::sys::jsval::PrivateValue(script as *const c_void);
    }
    slots[module::LOADED] = BooleanValue(n == 0);
    let record = new_record(cx, &MODULE, slots);
    if let Some(script) = script {
        (*script).module.set(record);
    }
    record
}

fn module_type(name: Option<&str>) -> root::JS::ModuleType {
    use root::JS::ModuleType as T;
    match name {
        None => T::JavaScript,
        Some("json") => T::JSON,
        Some("css") => T::CSS,
        Some("text") => T::Text,
        Some(_) => T::Unknown,
    }
}

pub(crate) unsafe fn CompileModule1(
    cx: *mut root::JSContext,
    options: *const root::JS::ReadOnlyCompileOptions,
    srcBuf: *mut root::JS::SourceText<root::mozilla::Utf8Unit>,
) -> *mut root::JSObject {
    let cx = Cx::from_raw(cx);
    let options = CompileOptions::from_raw(options);
    let file = options.filename.to_string_lossy();
    let made = options.cache.module(options.base.lineno, &utf8_text(srcBuf), &file);
    let Some(made) = cx.compiled(made, &file, options.base.lineno) else { return ptr::null_mut() };
    load_from(options.is_from_a_file(), || made_module(cx, &file, made))
}

/// The record of a new module of the current realm.
pub(crate) unsafe fn made_module(cx: &Cx, file: &str, made: Made) -> *mut root::JSObject {
    let unit = made.unit();
    let Made { text, info, .. } = made;
    let info = info.expect("compiled as a module");
    let (index, main) = (*cx.executor).create_compiled_module(cx.scope(), file, text, unit, info);
    cx.note_script(main, debug::ScriptKind::Module);
    let n = cx.scope().modules()[index as usize].info.requests.len();
    new_module(cx, index, Some(cx.add_script(main)), n)
}

/// A module that only exports `default`.
unsafe fn synthetic(cx: &Cx, default: JSVal) -> *mut root::JSObject {
    let r = (*cx.executor).create_module(cx.scope(), "", "let v;export{v as default};".into());
    let Some((index, _)) = cx.checked(r) else { return ptr::null_mut() };
    let a = cx.scope();
    let (env, slot) = {
        let record = &a.modules()[index as usize];
        (record.env, record.info.local_exports[0].1)
    };
    f::Env::set(env, a.mc, usize::from(slot), to_value(default));
    a.update_module(index, |r| r.status = f::ModuleStatus::Evaluated);
    new_module(cx, index, None, 0)
}

pub(crate) unsafe fn CreateDefaultExportSyntheticModule(
    cx: *mut root::JSContext,
    defaultExport: HandleValue,
) -> *mut root::JSObject {
    synthetic(Cx::from_raw(cx), *defaultExport.ptr)
}

pub(crate) unsafe fn CompileJsonModule1(
    cx: *mut root::JSContext,
    _options: *const root::JS::ReadOnlyCompileOptions,
    srcBuf: *mut root::JS::SourceText<root::mozilla::Utf8Unit>,
) -> *mut root::JSObject {
    let cx = Cx::from_raw(cx);
    let text = cx.scope().string(&utf8_text(srcBuf)).into();
    match cx.call_builtin(Builtin::JsonParse, Value::Undefined, &[text]) {
        Some(v) => synthetic(cx, from_value(v)),
        None => ptr::null_mut(),
    }
}

unsafe fn script_of(module: *mut root::JSObject) -> Option<*mut Script> {
    let v = get(module, module::SCRIPT);
    (!v.is_undefined()).then(|| v.to_private().cast_mut().cast())
}

pub(crate) unsafe fn GetModuleScript(moduleRecord: HandleObject) -> *mut root::JSScript {
    script_of(*moduleRecord.ptr).map_or(ptr::null_mut(), |s| s.cast())
}

pub(crate) unsafe fn SetModulePrivate(module: *mut root::JSObject, value: *const JSVal) {
    match script_of(module) {
        Some(script) => SetScriptPrivate(script.cast(), value),
        None => set(module, module::PRIVATE, *value),
    }
}

pub(crate) unsafe fn JS_GetModulePrivate(
    module: *mut root::JSObject,
    dest: root::JS::MutableHandleValue,
) {
    *dest.ptr = match script_of(module) {
        Some(script) => (*script).private.get(),
        None => get(module, module::PRIVATE),
    };
}

pub(crate) unsafe fn SetModuleLoadHook(_: *mut root::JSRuntime, func: root::JS::ModuleLoadHook) {
    current().modules.load.set(func);
}

pub(crate) unsafe fn GetModuleLoadHook(_: *mut root::JSRuntime) -> root::JS::ModuleLoadHook {
    current().modules.load.get()
}

pub(crate) unsafe fn SetModuleMetadataHook(
    _: *mut root::JSRuntime,
    func: root::JS::ModuleMetadataHook,
) {
    current().modules.metadata.set(func);
}

// Requests.

unsafe fn new_request(
    cx: &Cx,
    specifier: Str,
    kind: root::JS::ModuleType,
    referrer: *mut root::JSObject,
    place: usize,
) -> *mut root::JSObject {
    let slots = vec![
        StringValue(&*from_str(specifier)),
        Int32Value(kind as i32),
        ObjectOrNullValue(referrer),
        Int32Value(place as i32),
    ];
    new_record(cx, &REQUEST, slots)
}

/// The object for request `i` of `module`: the hook sees the same one each time.
unsafe fn module_request(cx: &Cx, module: *mut root::JSObject, i: usize) -> *mut root::JSObject {
    let slot = loaded_slot(i) + 1;
    let v = get(module, slot);
    if v.is_object() {
        return v.to_object();
    }
    let a = cx.scope();
    let info = a.modules()[get(module, module::INDEX).to_int32() as usize].info.clone();
    let kind = module_type(info.types[i].as_deref());
    let request = new_request(cx, a.string(&info.requests[i]), kind, module, i);
    set(module, slot, ObjectValue(request));
    request
}

pub(crate) unsafe fn GetModuleRequestSpecifier(
    _: *mut root::JSContext,
    moduleRequestArg: HandleObject,
) -> *mut root::JSString {
    get(*moduleRequestArg.ptr, request::SPECIFIER).to_string()
}

pub(crate) unsafe fn GetModuleRequestType(
    _: *mut root::JSContext,
    moduleRequestArg: HandleObject,
) -> root::JS::ModuleType {
    use root::JS::ModuleType as T;
    let kind = get(*moduleRequestArg.ptr, request::TYPE).to_int32();
    [T::JavaScript, T::JSON, T::CSS, T::Text]
        .into_iter()
        .find(|t| *t as i32 == kind)
        .unwrap_or(T::Unknown)
}

// Loading.

/// HostLoadImportedModule: the load fails with the hook's exception if it returns false.
unsafe fn host_load(
    cx: *mut root::JSContext,
    referrer: *mut root::JSScript,
    request: *mut root::JSObject,
    hostDefined: JSVal,
    payload: JSVal,
) -> bool {
    rooted!(in(cx) let request = request);
    rooted!(in(cx) let host_defined = hostDefined);
    rooted!(in(cx) let payload = payload);
    let ok = match Cx::from_raw(cx).modules.load.get() {
        Some(hook) => hook(
            cx,
            handle(&referrer),
            request.handle().into(),
            host_defined.handle().into(),
            payload.handle().into(),
            0,
            root::JS::ColumnNumberOneOrigin { _base: 1 },
        ),
        None => {
            let _ = Cx::from_raw(cx).scope().throw(f::ErrorKind::Type, "Module load hook not set");
            false
        }
    };
    ok || FinishLoadingImportedModuleFailedWithPendingException(cx, payload.handle().into())
}

/// Settles the promise of a load that ended.
unsafe fn settle(cx: &Cx, state: *mut root::JSObject, error: Option<JSVal>) -> bool {
    set(state, load::LOADING, BooleanValue(false));
    let promise = to_object(get(state, load::PROMISE).to_object());
    match error {
        Some(e) => cx.scope().reject_promise(promise, to_value(e)),
        None => {
            let r = cx.scope().resolve_promise(promise, Value::Undefined);
            return cx.checked(r).is_some();
        }
    }
    true
}

fn pending_exception(cx: &Cx) -> JSVal {
    cx.scope().mc.take_exception().map_or(UndefinedValue(), from_value)
}

/// Marks what `state` visited from `module` on as loaded.
unsafe fn mark_loaded(state: *mut root::JSObject, module: *mut root::JSObject) {
    let mut todo = vec![module];
    while let Some(module) = todo.pop() {
        let visitor = get(module, module::VISITOR);
        if get(module, module::LOADED).to_boolean()
            || !visitor.is_object()
            || visitor.to_object() != state
        {
            continue;
        }
        set(module, module::LOADED, BooleanValue(true));
        let loaded = (0..requests(module)).map(|i| get(module, loaded_slot(i)));
        todo.extend(loaded.filter(|v| v.is_object()).map(|v| v.to_object()));
    }
}

/// InnerModuleLoading. The hook may finish loads before it returns, which comes back here: all
/// state is read again from the slots after it.
unsafe fn inner_load(
    cx: *mut root::JSContext,
    state: root::JS::HandleObject,
    module: root::JS::HandleObject,
) -> bool {
    let engine = Cx::from_raw(cx);
    if let Err(e) = engine.scope().check_stack() {
        engine.fail(e);
        return settle(engine, *state.ptr, Some(pending_exception(engine)));
    }
    let visitor = get(*module.ptr, module::VISITOR);
    let visited = visitor.is_object() && visitor.to_object() == *state.ptr;
    if !get(*module.ptr, module::LOADED).to_boolean() && !visited {
        set(*module.ptr, module::VISITOR, ObjectValue(*state.ptr));
        let n = requests(*module.ptr);
        let pending = get(*state.ptr, load::PENDING).to_int32();
        set(*state.ptr, load::PENDING, Int32Value(pending + n as i32));
        let index = get(*module.ptr, module::INDEX).to_int32() as usize;
        let unsupported = engine.scope().modules()[index].info.unsupported_attribute.clone();
        if let Some(name) = unsupported {
            let message = format!("Unsupported import attribute: {name}");
            let _ = engine.scope().throw(f::ErrorKind::Syntax, &message);
            return settle(engine, *state.ptr, Some(pending_exception(engine)));
        }
        for i in 0..n {
            let loaded = get(*module.ptr, loaded_slot(i));
            let ok = if loaded.is_object() {
                rooted!(in(cx) let loaded = loaded.to_object());
                inner_load(cx, state, loaded.handle().into())
            } else {
                let request = module_request(engine, *module.ptr, i);
                let referrer = GetModuleScript(module);
                let host_defined = get(*state.ptr, load::HOST_DEFINED);
                host_load(cx, referrer, request, host_defined, ObjectValue(*state.ptr))
            };
            if !ok {
                return false;
            }
            if !get(*state.ptr, load::LOADING).to_boolean() {
                return true;
            }
        }
    }
    let pending = get(*state.ptr, load::PENDING).to_int32() - 1;
    set(*state.ptr, load::PENDING, Int32Value(pending));
    if pending == 0 {
        mark_loaded(*state.ptr, get(*state.ptr, load::ROOT).to_object());
        return settle(engine, *state.ptr, None);
    }
    true
}

pub(crate) unsafe fn LoadRequestedModules1(
    cx: *mut root::JSContext,
    module: HandleObject,
    hostDefined: HandleValue,
    promiseOut: root::JS::MutableHandle<*mut root::JSObject>,
) -> bool {
    let engine = Cx::from_raw(cx);
    let promise = from_object(engine.scope().new_promise());
    *promiseOut.ptr = promise;
    let slots = vec![
        ObjectValue(promise),
        *hostDefined.ptr,
        BooleanValue(true),
        Int32Value(1),
        ObjectValue(*module.ptr),
    ];
    rooted!(in(cx) let state = unsafe { new_record(engine, &LOAD, slots) });
    inner_load(cx, state.handle().into(), module)
}

/// Records what a request loaded; those of `import()` keep nothing.
unsafe fn record_loaded(request: *mut root::JSObject, result: *mut root::JSObject) {
    let referrer = get(request, request::REFERRER);
    if referrer.is_object() {
        let place = get(request, request::PLACE).to_int32() as usize;
        set(referrer.to_object(), loaded_slot(place), ObjectValue(result));
    }
}

pub(crate) unsafe fn FinishLoadingImportedModule(
    cx: *mut root::JSContext,
    _referrer: root::JS::Handle<*mut root::JSScript>,
    moduleRequest: HandleObject,
    payload: HandleValue,
    result: HandleObject,
    _usePromise: bool,
) -> bool {
    record_loaded(*moduleRequest.ptr, *result.ptr);
    let state = (*payload.ptr).to_object();
    assert!(is(state, &LOAD), "import() is finished with FinishLoadingDynamicImportedModule");
    if !get(state, load::LOADING).to_boolean() {
        return true;
    }
    rooted!(in(cx) let state = state);
    inner_load(cx, state.handle().into(), result)
}

pub(crate) unsafe fn FinishLoadingDynamicImportedModule(
    _: *mut root::JSContext,
    _referrer: root::JS::Handle<*mut root::JSScript>,
    moduleRequest: HandleObject,
    _payload: HandleValue,
    result: HandleObject,
) -> bool {
    record_loaded(*moduleRequest.ptr, *result.ptr);
    true
}

pub(crate) unsafe fn FinishLoadingImportedModuleFailed(
    cx: *mut root::JSContext,
    payload: HandleValue,
    error: HandleValue,
) -> bool {
    let cx = Cx::from_raw(cx);
    let payload = (*payload.ptr).to_object();
    if is(payload, &LOAD) {
        return !get(payload, load::LOADING).to_boolean() || settle(cx, payload, Some(*error.ptr));
    }
    cx.scope().reject_promise(to_object(payload), to_value(*error.ptr));
    true
}

pub(crate) unsafe fn FinishLoadingImportedModuleFailedWithPendingException(
    cx: *mut root::JSContext,
    payload: HandleValue,
) -> bool {
    let error = pending_exception(Cx::from_raw(cx));
    FinishLoadingImportedModuleFailed(cx, payload, handle(&error))
}

// Linking and evaluation.

/// Tells the engine what the modules from `module` on loaded.
unsafe fn give_requested(cx: &Cx, module: *mut root::JSObject) -> bool {
    let mut todo = vec![module];
    while let Some(module) = todo.pop() {
        let index = get(module, module::INDEX).to_int32() as u32;
        let n = requests(module);
        if cx.scope().modules()[index as usize].requested.len() == n {
            continue;
        }
        let mut requested = Vec::with_capacity(n);
        for i in 0..n {
            let loaded = get(module, loaded_slot(i));
            if !loaded.is_object() {
                let _ = cx.scope().throw(f::ErrorKind::Type, "module request was not loaded");
                return false;
            }
            requested.push(get(loaded.to_object(), module::INDEX).to_int32() as u32);
            todo.push(loaded.to_object());
        }
        cx.scope().update_module(index, |r| r.requested = requested);
    }
    true
}

pub(crate) unsafe fn ModuleLink(cx: *mut root::JSContext, moduleRecord: HandleObject) -> bool {
    let cx = Cx::from_raw(cx);
    if !give_requested(cx, *moduleRecord.ptr) {
        return false;
    }
    let index = get(*moduleRecord.ptr, module::INDEX).to_int32() as u32;
    let r = j8::executor::Executor::link(cx.scope(), index, &mut Vec::new());
    cx.checked(r).is_some()
}

pub(crate) unsafe fn ModuleEvaluate(
    cx: *mut root::JSContext,
    moduleRecord: HandleObject,
    rval: root::JS::MutableHandleValue,
) -> bool {
    let cx = Cx::from_raw(cx);
    let index = get(*moduleRecord.ptr, module::INDEX).to_int32() as u32;
    let r = cx.scope().evaluate_module(index);
    cx.checked(r).map(|promise| *rval.ptr = from_value(promise.into())).is_some()
}

pub(crate) unsafe fn GetModuleNamespace(
    cx: *mut root::JSContext,
    moduleRecord: HandleObject,
) -> *mut root::JSObject {
    let index = get(*moduleRecord.ptr, module::INDEX).to_int32() as u32;
    from_object(Cx::from_raw(cx).scope().module_namespace(index))
}

/// What the embedder's script environment preparer is given: running it throws `error`.
#[repr(C)]
struct Report {
    error: JSVal,
}

pub(crate) unsafe fn RunScriptEnvironmentPreparerClosure(
    cx: *mut root::JSContext,
    closure: *mut root::js::ScriptEnvironmentPreparer_Closure,
) -> bool {
    let error = (*closure.cast::<Report>()).error;
    let _ = Cx::from_raw(cx).scope().throw_value(to_value(error));
    false
}

unsafe extern "C" fn report_rejection(cx: *mut root::JSContext, argc: u32, vp: *mut JSVal) -> bool {
    let engine = Cx::from_raw(cx);
    let mut report = Report { error: if argc > 0 { *vp.add(2) } else { UndefinedValue() } };
    *vp = UndefinedValue();
    if let Some(prepare) = engine.options.preparer.get() {
        prepare(handle(&*CurrentGlobal(cx)), (&raw mut report).cast());
    }
    true
}

pub(crate) unsafe fn ThrowOnModuleEvaluationFailure(
    cx: *mut root::JSContext,
    evaluationPromise: HandleObject,
    errorBehaviour: root::JS::ModuleErrorBehaviour,
) -> bool {
    let promise = *evaluationPromise.ptr;
    if promise.is_null() {
        return false;
    }
    let state = GetPromiseState(evaluationPromise);
    let report = errorBehaviour == root::JS::ModuleErrorBehaviour::ReportModuleErrorsAsync;
    if report || state == root::JS::PromiseState::Pending {
        let f = JS_NewFunction(cx, Some(report_rejection), 1, 0, ptr::null());
        let f = JS_GetFunctionObject(f);
        return AddPromiseReactions(cx, evaluationPromise, handle(&ptr::null_mut()), handle(&f));
    }
    if state != root::JS::PromiseState::Rejected {
        return true;
    }
    SetAnyPromiseIsHandled(cx, evaluationPromise);
    let mut reason = UndefinedValue();
    JS_GetPromiseResult(evaluationPromise, handle_mut(&mut reason));
    let _ = Cx::from_raw(cx).scope().throw_value(to_value(reason));
    false
}

// The engine's hooks.

/// `import.meta`, on first use.
pub(crate) fn module_meta<'scope>(
    _: &mut f::Scope<'scope, '_>,
    script: u32,
    meta: f::JsObject<'scope>,
) -> Result<(), f::Error> {
    let cx = current();
    let Some(hook) = cx.modules.metadata.get() else { return Ok(()) };
    let _raw = cx.raw();
    let meta: *mut root::JSObject = meta.as_ptr().cast_mut().cast();
    let module = unsafe { (*cx.script_anywhere(script)).module.get() };
    if module.is_null() || unsafe { hook(cx.as_raw(), handle(&module), handle(&meta)) } {
        Ok(())
    } else {
        Err(cx.failure())
    }
}

/// `import(specifier, options)` in the script `script`. `import.defer()` loads and runs the module at once, as Servo loads none later;
/// `import.source()` finds no module that has a source.
pub(crate) fn dynamic_import<'scope>(
    _: &mut f::Scope<'scope, '_>,
    script: u32,
    specifier: f::Value<'scope>,
    options: f::Value<'scope>,
    phase: f::ImportPhase,
) -> Result<f::Value<'scope>, f::Error> {
    let cx = current();
    let _raw = cx.raw();
    let (specifier, options) = unsafe {
        (
            std::mem::transmute::<f::Value<'scope>, Value>(specifier),
            std::mem::transmute::<f::Value<'scope>, Value>(options),
        )
    };
    let promise = cx.scope().new_promise();
    let r = request_of(cx, specifier, options);
    let r = match phase {
        f::ImportPhase::Source => r.and_then(|_| Err(cx.scope().throw(f::ErrorKind::Syntax, "the module has no source object"))),
        _ => r,
    };
    match cx.checked(r) {
        Some((specifier, kind)) => unsafe {
            let request = new_request(cx, specifier, kind, ptr::null_mut(), 0);
            let script = cx.script_anywhere(script).cast();
            let payload = ObjectValue(from_object(promise));
            host_load(cx.as_raw(), script, request, UndefinedValue(), payload);
        },
        None => {
            let error = pending_exception(cx);
            cx.scope().reject_promise(promise, to_value(error));
        }
    }
    Ok(unsafe { std::mem::transmute::<Value, f::Value<'scope>>(promise.into()) })
}

fn request_of(
    cx: &Cx,
    specifier: Value,
    options: Value,
) -> Result<(Str, root::JS::ModuleType), f::Error> {
    let a = cx.scope();
    let specifier = a.to_string(specifier)?;
    let mut kind = None;
    if options != Value::Undefined {
        if options.as_object().is_none() {
            return Err(a.throw(f::ErrorKind::Type, "the second argument of import() must be an object"));
        }
        let with = a.get_named(options, "with")?;
        if with != Value::Undefined {
            let Some(with) = with.as_object() else {
                return Err(a.throw(f::ErrorKind::Type, "the 'with' option of import() must be an object"));
            };
            for key in a.own_property_keys(with)? {
                let Some(name) = (match key.key() {
                    f::Key::Str(s) => Some(s.to_owned()),
                    f::Key::Sym(_) => None,
                }) else {
                    continue;
                };
                if name != "type" {
                    let message = format!("Unsupported import attribute: {name}");
                    return Err(a.throw(f::ErrorKind::Type, &message));
                }
                let v = a.get_named(with.into(), "type")?;
                let Some(v) = v.as_string() else {
                    return Err(a.throw(f::ErrorKind::Type, "import attributes must be strings"));
                };
                kind = Some(v.to_string());
            }
        }
    }
    Ok((specifier, module_type(kind.as_deref())))
}
