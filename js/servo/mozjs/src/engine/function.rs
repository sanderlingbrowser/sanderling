/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Native functions and calls.

use std::ffi::c_uint;

use super::*;
use crate::sys::jsval::{MagicValue, PrivateValue, UNDEFINED_VALUE};

/// Slots of a native function: the `JSNative`, its `JSJitInfo`, the global it belongs to, and the
/// embedder's reserved slots.
const NATIVE: usize = 0;
const JITINFO: usize = 1;
const GLOBAL: usize = 2;
const RESERVED: usize = 3;
const RESERVED_COUNT: usize = 2;
/// Only for objects of a `JSClass` that can be called: the class, and what `new` calls instead.
const CLASS: usize = RESERVED + RESERVED_COUNT;
const CONSTRUCT: usize = CLASS + 1;

/// Marks a call as a construction, in place of `this`.
fn constructing() -> JSVal {
    MagicValue(root::JSWhyMagic::JS_IS_CONSTRUCTING as u32)
}

type NativeFn = unsafe extern "C" fn(*mut root::JSContext, c_uint, *mut JSVal) -> bool;

/// Sanderling: whether cross-compartment wrap callbacks (isolated worlds) are installed on `cx`.
#[inline]
pub(crate) unsafe fn has_wrap_callbacks(cx: *mut root::JSContext) -> bool {
    !Cx::from_raw(cx).options.wrap.get().is_null()
}

#[inline]
fn is_mozjs_native_fn(f: f::ClosureFn) -> bool {
    let addr = f as usize;
    addr == call_native as f::ClosureFn as usize
        || addr == call_native_getter as f::ClosureFn as usize
        || addr == call_native_setter as f::ClosureFn as usize
        || addr == call_native_method as f::ClosureFn as usize
}

#[inline(always)]
fn native_fn_of(callee: Object) -> NativeFn {
    let native = if let Some((_, [native, _])) = callee.get().host_closure() {
        from_value(native)
    } else {
        native_fn_slow(callee)
    };
    unsafe { std::mem::transmute(native.to_private()) }
}

/// Sanderling: normalizes `document.all` before exposing `this` to a native callback.
#[inline(always)]
fn native_this(a: &Scope, this: Value) -> JSVal {
    // Natives know nothing of `document.all`, only of the object behind it.
    a.document_all(this).map_or_else(|| from_value(this), |all| from_value(all.into()))
}

#[cold]
#[inline(never)]
fn native_fn_slow(callee: Object) -> JSVal {
    let state = callee.get().borrow();
    let f::ObjectKind::NativeClosure(c) = &state.kind else { unreachable!("a native function") };
    from_value(c.slots[NATIVE])
}

#[cold]
#[inline(never)]
fn enter_callee_realm(cx: &Cx, callee: Object) {
    cx.enter(unsafe { object_realm(from_object(callee)) });
}

#[cold]
#[inline(never)]
fn leave_callee_realm(cx: &Cx) {
    cx.leave();
}

/// Sanderling: shared fast invocation core for native calls with stack-framed `vp`.
#[inline(always)]
fn invoke_native<'scope>(
    a: &Scope,
    callee: Object,
    native: NativeFn,
    argc: c_uint,
    vp: &mut [JSVal],
) -> Result<f::Value<'scope>, f::Error> {
    let cx = current();
    let frame = Frame { vp: vp.as_mut_ptr(), len: vp.len() };
    // A function runs in its own realm, which most often is the one it is called from.
    let elsewhere = callee.get().owner() != a.mc.owner() || !cx.is_entered();
    #[cfg(debug_assertions)]
    let depth = cx.realms.borrow().len();
    #[cfg(debug_assertions)]
    debug_assert_eq!(cx.realms.entered_depth.get() as usize + 1, depth);
    if elsewhere {
        enter_callee_realm(cx, callee);
    }
    // Sanderling: push/pop directly on `UnsafeCell<Vec<Frame>>` to avoid two `RefCell`
    // borrow-flag writes on every WebIDL/native call.
    unsafe { cx.push_frame(frame) };
    let ok = unsafe { native(cx.as_raw(), argc, frame.vp) };
    unsafe { cx.pop_frame() };
    if elsewhere {
        leave_callee_realm(cx);
    }
    #[cfg(debug_assertions)]
    debug_assert_eq!(cx.realms.borrow().len(), depth, "a native left a realm entered");
    if ok {
        // Read through the pointer the native and the collector wrote to.
        Ok(unsafe { std::mem::transmute::<Value, f::Value<'scope>>(to_value(*frame.vp)) })
    } else {
        Err(cx.failure())
    }
}

/// Sanderling: specialized fast dispatch for non-constructor DOM `JSJitInfo_OpType::Getter`
/// functions (skips `construct`/`new_target`, `Vec` fallback, and 8-slot `vp` initialization).
fn call_native_getter<'scope>(
    a: &mut f::Scope<'scope, '_>,
    callee: f::JsObject<'scope>,
    this: f::Value<'scope>,
    _args: &[f::Value<'scope>],
) -> Result<f::Value<'scope>, f::Error> {
    let (a, callee, this) = unsafe {
        (
            &mut *ptr::from_mut(a).cast::<Scope>(),
            f::gc_from_raw::<f::Object<'static>>(callee.as_ptr().cast()),
            std::mem::transmute::<f::Value<'scope>, Value>(this),
        )
    };
    let native = native_fn_of(callee);
    let this = native_this(a, this);
    let mut vp = [from_value(callee.into()), this];
    invoke_native(a, callee, native, 0, &mut vp)
}

/// Sanderling: specialized fast dispatch for non-constructor DOM `JSJitInfo_OpType::Setter`
/// functions (skips `construct`/`new_target`, `Vec` fallback, and uses a fixed 3-slot `vp`).
fn call_native_setter<'scope>(
    a: &mut f::Scope<'scope, '_>,
    callee: f::JsObject<'scope>,
    this: f::Value<'scope>,
    args: &[f::Value<'scope>],
) -> Result<f::Value<'scope>, f::Error> {
    let (a, callee, this, args) = unsafe {
        (
            &mut *ptr::from_mut(a).cast::<Scope>(),
            f::gc_from_raw::<f::Object<'static>>(callee.as_ptr().cast()),
            std::mem::transmute::<f::Value<'scope>, Value>(this),
            std::slice::from_raw_parts(args.as_ptr().cast::<Value>(), args.len()),
        )
    };
    let native = native_fn_of(callee);
    let this = native_this(a, this);
    let (arg0, argc) = match args.first() {
        Some(&v) => (from_value(v), 1),
        None => (UNDEFINED_VALUE, 0),
    };
    let mut vp = [from_value(callee.into()), this, arg0];
    invoke_native(a, callee, native, argc, &mut vp)
}

/// Sanderling: specialized fast dispatch for non-constructor native functions/methods
/// (skips `construct`/`new_target` and keeps the `> 6` arguments `Vec` allocation cold).
fn call_native_method<'scope>(
    a: &mut f::Scope<'scope, '_>,
    callee: f::JsObject<'scope>,
    this: f::Value<'scope>,
    args: &[f::Value<'scope>],
) -> Result<f::Value<'scope>, f::Error> {
    let (a, callee, this, args) = unsafe {
        (
            &mut *ptr::from_mut(a).cast::<Scope>(),
            f::gc_from_raw::<f::Object<'static>>(callee.as_ptr().cast()),
            std::mem::transmute::<f::Value<'scope>, Value>(this),
            std::slice::from_raw_parts(args.as_ptr().cast::<Value>(), args.len()),
        )
    };
    let native = native_fn_of(callee);
    let this = native_this(a, this);
    if args.len() <= 6 {
        // Sanderling: avoid zero/undefined-filling unused stack slots past `2 + args.len()`.
        let mut few = [std::mem::MaybeUninit::<JSVal>::uninit(); 8];
        few[0].write(from_value(callee.into()));
        few[1].write(this);
        for (to, &from) in few[2..2 + args.len()].iter_mut().zip(args) {
            to.write(from_value(from));
        }
        let vp = unsafe {
            std::slice::from_raw_parts_mut(few.as_mut_ptr().cast::<JSVal>(), 2 + args.len())
        };
        invoke_native(a, callee, native, args.len() as c_uint, vp)
    } else {
        call_native_method_many(a, callee, native, this, args)
    }
}

#[cold]
#[inline(never)]
fn call_native_method_many<'scope>(
    a: &Scope,
    callee: Object,
    native: NativeFn,
    this: JSVal,
    args: &[Value],
) -> Result<f::Value<'scope>, f::Error> {
    let mut many = Vec::with_capacity(2 + args.len());
    many.push(from_value(callee.into()));
    many.push(this);
    many.extend(args.iter().map(|&v| from_value(v)));
    invoke_native(a, callee, native, args.len() as c_uint, &mut many)
}

fn call_native<'scope>(
    a: &mut f::Scope<'scope, '_>,
    callee: f::JsObject<'scope>,
    this: f::Value<'scope>,
    args: &[f::Value<'scope>],
) -> Result<f::Value<'scope>, f::Error> {
    // The scope of a runtime stays open for as long as the runtime lives, and natives are called
    // in no other.
    let (a, callee, this, args) = unsafe {
        (
            &mut *ptr::from_mut(a).cast::<Scope>(),
            f::gc_from_raw::<f::Object<'static>>(callee.as_ptr().cast()),
            std::mem::transmute::<f::Value<'scope>, Value>(this),
            std::slice::from_raw_parts(args.as_ptr().cast::<Value>(), args.len()),
        )
    };
    let new_target = a.new_target;
    let construct = !matches!(new_target.kind(), f::ValueKind::Undefined);
    let native = if let (false, Some((_, [native, _]))) = (construct, callee.get().host_closure()) {
        from_value(native)
    } else {
        let state = callee.get().borrow();
        let f::ObjectKind::NativeClosure(c) = &state.kind else { unreachable!("a native function") };
        from_value(c.slots[if construct && c.slots.len() > CONSTRUCT { CONSTRUCT } else { NATIVE }])
    };
    let native: NativeFn = unsafe { std::mem::transmute(native.to_private()) };
    let this = if construct { constructing() } else { native_this(a, this) };
    // Most calls have few arguments, for which it is not worth to ask for memory.
    let count = 2 + args.len() + usize::from(construct);
    let (mut few, mut many) = ([UNDEFINED_VALUE; 8], Vec::new());
    let vp = if count <= few.len() {
        &mut few[..count]
    } else {
        many.resize(count, UNDEFINED_VALUE);
        &mut many[..]
    };
    vp[0] = from_value(callee.into());
    vp[1] = this;
    for (to, from) in vp[2..].iter_mut().zip(args) {
        *to = from_value(*from);
    }
    if construct {
        vp[count - 1] = from_value(new_target);
    }
    invoke_native(a, callee, native, args.len() as c_uint, vp)
}

/// The parts of a native function that is made.
pub(crate) struct NewNative<'a> {
    pub native: root::JSNative,
    pub info: *const root::JSJitInfo,
    pub name: &'a str,
    pub length: u32,
    pub constructor: bool,
}

impl NewNative<'_> {
    pub fn make(self, cx: &Cx) -> Object {
        let a = cx.scope();
        let native = self.native.expect("a native function");
        let mut slots = vec![Value::Undefined; RESERVED + RESERVED_COUNT];
        slots[NATIVE] = to_value(PrivateValue(native as *const c_void));
        slots[JITINFO] = to_value(PrivateValue(self.info.cast()));
        slots[GLOBAL] = a.context.global.into();
        // What depends on nothing is a getter that is marked as constant in the interface.
        let info_ref = unsafe { self.info.as_ref() };
        let constant = info_ref.is_some_and(|info| {
            info.type_() == root::JSJitInfo_OpType::Getter as u32
                && info.aliasSet_() == root::JSJitInfo_AliasSet::AliasNone as u32
        });
        // Sanderling: choose a specialized ClosureFn for non-constructor getters/setters/methods.
        let f: f::ClosureFn = if self.constructor {
            call_native
        } else {
            match info_ref.map(|info| info.type_()) {
                Some(t) if t == root::JSJitInfo_OpType::Getter as u32 => call_native_getter,
                Some(t) if t == root::JSJitInfo_OpType::Setter as u32 => call_native_setter,
                _ => call_native_method,
            }
        };
        let kind = f::ObjectKind::NativeClosure(f::NativeClosure {
            f,
            slots,
            constructor: self.constructor,
            constant,
        });
        let proto = Some(a.context.function_proto);
        let function = f::ObjectData { kind, proto, ..Default::default() }.alloc(a.mc);
        a.context.name_function(a.mc, function, self.name, Some(self.length));
        function
    }
}

/// The kind of an object of a class with hooks for calls. It is a native function here.
pub(crate) unsafe fn callable_kind(
    a: &Scope,
    clasp: *const root::JSClass,
) -> Option<f::ObjectKind<'static>> {
    let ops = (*clasp).cOps.as_ref()?;
    let native = ops.call.or(ops.construct)?;
    let pointer = |p: *const c_void| to_value(PrivateValue(p));
    let mut slots = vec![Value::Undefined; CONSTRUCT + 1];
    slots[NATIVE] = pointer(native as *const c_void);
    slots[JITINFO] = pointer(ptr::null());
    slots[GLOBAL] = a.context.global.into();
    slots[CLASS] = pointer(clasp.cast());
    slots[CONSTRUCT] = pointer(ops.construct.unwrap_or(native) as *const c_void);
    let constructor = ops.construct.is_some();
    Some(f::ObjectKind::NativeClosure(f::NativeClosure { f: call_native, slots, constructor, constant: false }))
}

/// The class of a function that is an object of a `JSClass`.
pub(crate) fn function_class(obj: *mut root::JSObject) -> Option<*const root::JSClass> {
    with_native(obj, |c| c.slots.get(CLASS).map(|v| from_value(*v).to_private().cast()))?
}

fn with_native<R>(obj: *mut root::JSObject, f: impl FnOnce(&f::NativeClosure<'static>) -> R) -> Option<R> {
    let object = to_object(obj).get();
    let state = object.borrow();
    match &state.kind {
        f::ObjectKind::NativeClosure(c) if is_mozjs_native_fn(c.f) => Some(f(c)),
        _ => None,
    }
}

/// The global of a native function's realm.
pub(crate) fn native_global(obj: *mut root::JSObject) -> Option<*mut root::JSObject> {
    with_native(obj, |c| from_value(c.slots[GLOBAL]).to_object())
}

pub(crate) unsafe fn RUST_FUNCTION_VALUE_TO_JITINFO(v: JSVal) -> *const root::JSJitInfo {
    // This is asked at each call.
    let obj = v.to_object();
    let kept = if !is_shell(obj) {
        f::gc_from_raw::<f::Object<'static>>(obj.cast()).get().host_closure()
    } else {
        None
    };
    if let Some((_, [_, info])) = kept.filter(|(f, _)| is_mozjs_native_fn(*f)) {
        return from_value(info).to_private().cast();
    }
    with_native(obj, |c| from_value(c.slots[JITINFO]).to_private().cast()).unwrap_or(ptr::null())
}

/// The reserved slots are handed out by address, so they are read into a place of their own.
pub(crate) unsafe fn GetFunctionNativeReserved(
    fun: *mut root::JSObject,
    which: usize,
) -> *const JSVal {
    with_native(fun, |c| ptr::from_ref(&c.slots[RESERVED + which]).cast())
        .expect("a native function")
}

pub(crate) unsafe fn SetFunctionNativeReserved(
    fun: *mut root::JSObject,
    which: usize,
    val: *const JSVal,
) {
    let a = current().scope();
    let object = to_object(fun);
    let mut state = object.get().borrow_mut(a.mc);
    let f::ObjectKind::NativeClosure(c) = &mut state.kind else { panic!("not a native function") };
    c.slots[RESERVED + which] = to_value(*val);
}

unsafe fn new_function(
    cx: *mut root::JSContext,
    native: root::JSNative,
    nargs: c_uint,
    flags: c_uint,
    name: &str,
) -> *mut root::JSFunction {
    let constructor = flags & root::JSFUN_CONSTRUCTOR != 0;
    let new = NewNative { native, info: ptr::null(), name, length: nargs, constructor };
    from_object(new.make(Cx::from_raw(cx))).cast()
}

pub(crate) unsafe fn JS_NewFunction(
    cx: *mut root::JSContext,
    call: root::JSNative,
    nargs: c_uint,
    flags: c_uint,
    name: *const c_char,
) -> *mut root::JSFunction {
    new_function(cx, call, nargs, flags, &text(name))
}

pub(crate) unsafe fn NewFunctionWithReserved(
    cx: *mut root::JSContext,
    call: root::JSNative,
    nargs: c_uint,
    flags: c_uint,
    name: *const c_char,
) -> *mut root::JSFunction {
    new_function(cx, call, nargs, flags, &text(name))
}

pub(crate) unsafe fn JS_DefineFunction(
    cx: *mut root::JSContext,
    obj: root::JS::Handle<*mut root::JSObject>,
    name: *const c_char,
    call: root::JSNative,
    nargs: c_uint,
    attrs: c_uint,
) -> *mut root::JSFunction {
    let name = text(name);
    let function = new_function(cx, call, nargs, attrs, &name);
    let property = property(to_object(function.cast()).into(), attrs);
    let cx = Cx::from_raw(cx);
    let r = cx.scope().define_property_or_throw(to_object(*obj.ptr), f::Key::Str(&name), property);
    if cx.checked(r).is_some() { function } else { ptr::null_mut() }
}

pub(crate) unsafe fn DefineFunctionWithReserved(
    cx: *mut root::JSContext,
    obj: *mut root::JSObject,
    name: *const c_char,
    call: root::JSNative,
    nargs: c_uint,
    attrs: c_uint,
) -> *mut root::JSFunction {
    JS_DefineFunction(cx, root::JS::Handle::from_marked_location(&obj), name, call, nargs, attrs)
}

pub(crate) unsafe fn JS_GetFunctionObject(fun: *mut root::JSFunction) -> *mut root::JSObject {
    fun.cast()
}

pub(crate) unsafe fn JS_ValueToFunction(
    cx: *mut root::JSContext,
    v: root::JS::HandleValue,
) -> *mut root::JSFunction {
    let v = *v.ptr;
    if v.is_object() && IsCallable(v.to_object()) {
        return v.to_object().cast();
    }
    let a = Cx::from_raw(cx).scope();
    let _ = a.throw(f::ErrorKind::Type, "value is not a function");
    ptr::null_mut()
}

pub(crate) unsafe fn IsCallable(obj: *mut root::JSObject) -> bool {
    current().scope().is_callable(to_object(obj).into())
}

pub(crate) unsafe fn IsConstructor(obj: *mut root::JSObject) -> bool {
    current().scope().is_constructor(to_object(obj).into())
}

pub(crate) unsafe fn arguments<'a>(args: *const root::JS::HandleValueArray) -> std::borrow::Cow<'a, [Value]> {
    if (*args).length_ == 0 {
        return Default::default();
    }
    to_values(std::slice::from_raw_parts((*args).elements_, (*args).length_))
}

/// Sanderling: converts `HandleValueArray` into a `&[Value]` using an inline `[Value; 4]` stack
/// buffer for `argc <= 4` (avoiding heap `Vec` allocation for `EventListener::HandleEvent`,
/// `requestAnimationFrame`, and Promise reactions even when an argument is an unexposed shell),
/// falling back to `to_values` only for `argc > 4`.
#[inline]
unsafe fn with_arguments<R>(
    args: *const root::JS::HandleValueArray,
    f: impl FnOnce(&[Value]) -> R,
) -> R {
    let len = (*args).length_;
    if len == 0 {
        return f(&[]);
    }
    let elements = (*args).elements_;
    if len <= 4 {
        let mut stack = [Value::Undefined; 4];
        for (dst, &src) in stack[..len].iter_mut().zip(std::slice::from_raw_parts(elements, len)) {
            *dst = to_value(src);
        }
        return f(&stack[..len]);
    }
    let many = to_values(std::slice::from_raw_parts(elements, len));
    f(&many)
}

pub(crate) unsafe fn Call(
    cx: *mut root::JSContext,
    thisv: root::JS::Handle<JSVal>,
    fun: root::JS::Handle<JSVal>,
    args: *const root::JS::HandleValueArray,
    rval: root::JS::MutableHandle<JSVal>,
) -> bool {
    let cx = Cx::from_raw(cx);
    let fun = to_value(*fun.ptr);
    let this = to_value(*thisv.ptr);
    let r = with_arguments(args, |argv| cx.scope().call_safe(fun, this, argv));
    let done = cx.checked(r);
    if let Some(v) = done {
        *rval.ptr = from_value(v);
    }
    let done = done.is_some();
    cx.script_ended();
    done
}

pub(crate) unsafe fn JS_CallFunctionValue(
    cx: *mut root::JSContext,
    obj: root::JS::Handle<*mut root::JSObject>,
    fval: root::JS::Handle<JSVal>,
    args: *const root::JS::HandleValueArray,
    rval: root::JS::MutableHandle<JSVal>,
) -> bool {
    let this = crate::sys::jsval::ObjectOrNullValue(*obj.ptr);
    Call(cx, root::JS::Handle::from_marked_location(&this), fval, args, rval)
}

pub(crate) unsafe fn JS_CallFunctionName(
    cx: *mut root::JSContext,
    obj: root::JS::Handle<*mut root::JSObject>,
    name: *const c_char,
    args: *const root::JS::HandleValueArray,
    rval: root::JS::MutableHandle<JSVal>,
) -> bool {
    let engine = Cx::from_raw(cx);
    let r = engine.scope().get_named(to_object(*obj.ptr).into(), &text(name));
    let Some(function) = engine.checked(r) else { return false };
    let function = from_value(function);
    JS_CallFunctionValue(cx, obj, root::JS::Handle::from_marked_location(&function), args, rval)
}

pub(crate) unsafe fn Construct(
    cx: *mut root::JSContext,
    fun: root::JS::Handle<JSVal>,
    newTarget: root::JS::Handle<*mut root::JSObject>,
    args: *const root::JS::HandleValueArray,
    objp: root::JS::MutableHandle<*mut root::JSObject>,
) -> bool {
    let cx = Cx::from_raw(cx);
    let target = to_object(*newTarget.ptr).into();
    let fun = to_value(*fun.ptr);
    let r = with_arguments(args, |argv| cx.scope().construct(fun, argv, target));
    match cx.checked(r) {
        Some(v) => {
            *objp.ptr = from_value(v).to_object();
            true
        }
        None => false,
    }
}

pub(crate) unsafe fn Construct1(
    cx: *mut root::JSContext,
    fun: root::JS::Handle<JSVal>,
    args: *const root::JS::HandleValueArray,
    objp: root::JS::MutableHandle<*mut root::JSObject>,
) -> bool {
    let target = (*fun.ptr).to_object();
    Construct(cx, fun, root::JS::Handle::from_marked_location(&target), args, objp)
}
