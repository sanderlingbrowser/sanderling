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
    let cx = current();
    let new_target = a.new_target;
    let construct = !matches!(new_target.kind(), f::ValueKind::Undefined);
    let native = if let (false, Some((_, [native, _]))) = (construct, callee.get().host_closure()) {
        from_value(native)
    } else {
        let state = callee.get().borrow();
        let f::ObjectKind::NativeClosure(c) = &state.kind else { unreachable!("a native function") };
        from_value(c.slots[if construct && c.slots.len() > CONSTRUCT { CONSTRUCT } else { NATIVE }])
    };
    let native: unsafe extern "C" fn(*mut root::JSContext, c_uint, *mut JSVal) -> bool =
        unsafe { std::mem::transmute(native.to_private()) };
    let this = if construct {
        constructing()
    } else {
        // Natives know nothing of `document.all`, only of the object behind it.
        a.document_all(this).map_or_else(|| from_value(this), |all| from_value(all.into()))
    };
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
    let frame = Frame { vp: vp.as_mut_ptr(), len: count };
    // A function runs in its own realm, which most often is the one it is called from.
    let elsewhere = callee.get().owner() != a.mc.owner() || !cx.is_entered();
    let depth = cx.realms.borrow().len();
    if elsewhere {
        cx.enter(unsafe { object_realm(from_object(callee)) });
    }
    cx.frames.borrow_mut().push(frame);
    let ok = unsafe { native(cx.as_raw(), args.len() as c_uint, frame.vp) };
    cx.frames.borrow_mut().pop();
    if elsewhere {
        cx.leave();
    }
    debug_assert_eq!(cx.realms.borrow().len(), depth, "a native left a realm entered");
    if ok {
        // Read through the pointer the native and the collector wrote to.
        Ok(unsafe { std::mem::transmute::<Value, f::Value<'scope>>(to_value(*frame.vp)) })
    } else {
        Err(cx.failure())
    }
}

/// What a getter of a page that `is_quiet` gives for `o`: as [`call_native`], without what only a call needs.
fn give_quietly<'scope>(getter: f::JsObject<'scope>, o: f::JsObject<'scope>) -> Option<f::Value<'scope>> {
    unsafe {
        let (_, [_, info]) = getter.get().host_closure()?;
        let info = &*from_value(std::mem::transmute::<f::Value<'scope>, Value>(info)).to_private().cast::<root::JSJitInfo>();
        let object = from_object(f::gc_from_raw::<f::Object<'static>>(o.as_ptr().cast()));
        let behind = class::behind(object, getter.get().owner(), info);
        if behind.is_null() {
            return None;
        }
        let mut v = UNDEFINED_VALUE;
        let args = root::JSJitGetterCallArgs { _base: root::JS::MutableHandle::from_marked_location(&mut v) };
        let this = root::JS::Handle::from_marked_location(&object);
        let given = (info.__bindgen_anon_1.getter?)(current().as_raw(), this, behind, args);
        // One that panicked is called again, by [`call_native`].
        given.then(|| std::mem::transmute::<Value, f::Value<'scope>>(to_value(v)))
    }
}

/// Whether the interface says of the getter of `info` that it only reads and never fails. What it gives of no kind that is
/// made anew although it is always the same is better kept: see [`f::NativeClosure::constant`].
fn is_quiet(info: &root::JSJitInfo) -> bool {
    let alias = info.aliasSet_();
    let ready = [root::JSValueType::JSVAL_TYPE_INT32, root::JSValueType::JSVAL_TYPE_BOOLEAN, root::JSValueType::JSVAL_TYPE_DOUBLE];
    info.type_() == root::JSJitInfo_OpType::Getter as u32
        && info.isInfallible() != 0
        && (alias == root::JSJitInfo_AliasSet::AliasDOMSets as u32
            || alias == root::JSJitInfo_AliasSet::AliasNone as u32 && ready.iter().any(|kind| info.returnType_() == *kind as u32))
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
        let constant = unsafe { self.info.as_ref() }.is_some_and(|info| {
            info.type_() == root::JSJitInfo_OpType::Getter as u32
                && info.aliasSet_() == root::JSJitInfo_AliasSet::AliasNone as u32
        });
        let kind = f::ObjectKind::NativeClosure(f::NativeClosure {
            f: call_native,
            slots,
            constructor: self.constructor,
            constant,
            quiet: unsafe { self.info.as_ref() }.is_some_and(is_quiet).then_some(give_quietly),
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
    Some(f::ObjectKind::NativeClosure(f::NativeClosure { f: call_native, slots, constructor, constant: false, quiet: None }))
}

/// The class of a function that is an object of a `JSClass`.
pub(crate) fn function_class(obj: *mut root::JSObject) -> Option<*const root::JSClass> {
    with_native(obj, |c| c.slots.get(CLASS).map(|v| from_value(*v).to_private().cast()))?
}

fn with_native<R>(obj: *mut root::JSObject, f: impl FnOnce(&f::NativeClosure<'static>) -> R) -> Option<R> {
    let object = to_object(obj).get();
    let state = object.borrow();
    match &state.kind {
        f::ObjectKind::NativeClosure(c) if c.f as usize == call_native as f::ClosureFn as usize => Some(f(c)),
        _ => None,
    }
}

/// The global of a native function's realm.
pub(crate) fn native_global(obj: *mut root::JSObject) -> Option<*mut root::JSObject> {
    with_native(obj, |c| from_value(c.slots[GLOBAL]).to_object())
}

pub(crate) unsafe fn RUST_FUNCTION_VALUE_TO_JITINFO(v: JSVal) -> *const root::JSJitInfo {
    // This is asked at each call.
    let kept = to_object(v.to_object()).get().host_closure();
    if let Some((_, [_, info])) = kept.filter(|(f, _)| *f as usize == call_native as f::ClosureFn as usize) {
        return from_value(info).to_private().cast();
    }
    with_native(v.to_object(), |c| from_value(c.slots[JITINFO]).to_private().cast()).unwrap_or(ptr::null())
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

pub(crate) unsafe fn Call(
    cx: *mut root::JSContext,
    thisv: root::JS::Handle<JSVal>,
    fun: root::JS::Handle<JSVal>,
    args: *const root::JS::HandleValueArray,
    rval: root::JS::MutableHandle<JSVal>,
) -> bool {
    let cx = Cx::from_raw(cx);
    let r = cx.scope().call_safe(to_value(*fun.ptr), to_value(*thisv.ptr), &arguments(args));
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
    let r = cx.scope().construct(to_value(*fun.ptr), &arguments(args), target);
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
