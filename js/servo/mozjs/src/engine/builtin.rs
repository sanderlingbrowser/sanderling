/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */
//! Calls to JavaScript's built-ins: JSON, maps, dates, regular expressions and iteration.
//!
//! The functions are the realm's own, read when it was made, so that a page that replaces them
//! does not get between.

use std::ffi::c_uint;

use super::*;

type HandleObject = root::JS::HandleObject;
type HandleValue = root::JS::HandleValue;

/// A built-in that Rust calls: its place in the realm's list.
#[derive(Clone, Copy)]
pub(crate) enum Builtin {
    JsonParse,
    JsonStringify,
    RegExpExec,
    RegExpTest,
    MapEntries,
    WeakMap,
    WeakMapGet,
    WeakMapSet,
}

impl Builtin {
    /// The built-ins of the realm of `c`, in an array.
    pub fn list(a: &Scope, c: &f::Context<'static>) -> Object {
        let own = |o: Object, name: &str| {
            o.get_own(a.mc, name).and_then(|p| p.value()).unwrap_or(Value::Undefined)
        };
        let object = |v: Value| v.as_object().expect("a standard object");
        let json = object(own(c.global, "JSON"));
        // As `Builtin`.
        let items = [
            own(json, "parse"),
            own(json, "stringify"),
            own(c.regexp_proto, "exec"),
            own(c.regexp_proto, "test"),
            own(c.map_proto, "entries"),
            own(c.weakmap_proto, "constructor"),
            own(c.weakmap_proto, "get"),
            own(c.weakmap_proto, "set"),
        ];
        let proto = Some(c.array_proto);
        let list = f::ObjectData::ordinary(a.mc, proto, 0);
        for (i, v) in items.into_iter().enumerate() {
            list.define(a.mc, &i.to_string(), f::Property::data(v));
        }
        list
    }
}

impl Cx {
    fn builtin(&self, which: Builtin) -> Value {
        let list = to_object(self.realm().heap().builtins.get());
        let v = list.get_own(self.scope().mc, &(which as usize).to_string());
        v.and_then(|p| p.value()).expect("a built-in")
    }

    pub fn call_builtin(&self, which: Builtin, this: Value, args: &[Value]) -> Option<Value> {
        let callee = self.builtin(which);
        let r = self.scope().call(callee, this, args);
        self.checked(r)
    }
}

pub(crate) unsafe fn units<'a>(chars: *const u16, length: usize) -> &'a [u16] {
    if length == 0 { &[] } else { std::slice::from_raw_parts(chars, length) }
}

pub(crate) unsafe fn JS_ParseJSON(
    cx: *mut root::JSContext,
    chars: *const u16,
    len: u32,
    vp: root::JS::MutableHandle<JSVal>,
) -> bool {
    let cx = Cx::from_raw(cx);
    let text = cx.scope().string_units(units(chars, len as usize)).into();
    let v = cx.call_builtin(Builtin::JsonParse, Value::Undefined, &[text]);
    v.map(|v| *vp.ptr = from_value(v)).is_some()
}

/// Gives `callback` the JSON text of `value`; `nothing` if there is none.
unsafe fn stringify(
    cx: *mut root::JSContext,
    value: JSVal,
    replacer: *mut root::JSObject,
    space: JSVal,
    nothing: &[u16],
    callback: root::JSONWriteCallback,
    data: Data,
) -> bool {
    let cx = Cx::from_raw(cx);
    let replacer = to_object_or_none(replacer).map_or(Value::Null, Value::Object);
    let args = [to_value(value), replacer, to_value(space)];
    let Some(text) = cx.call_builtin(Builtin::JsonStringify, Value::Undefined, &args) else {
        return false;
    };
    let units = text.as_string().map(|s| s.get().units().to_vec());
    let units = units.as_deref().unwrap_or(nothing);
    let callback = callback.expect("a JSON callback");
    callback(units.as_ptr(), units.len() as u32, data)
}

pub(crate) unsafe fn JS_Stringify(
    cx: *mut root::JSContext,
    value: root::JS::MutableHandle<JSVal>,
    replacer: root::JS::Handle<*mut root::JSObject>,
    space: root::JS::Handle<JSVal>,
    callback: root::JSONWriteCallback,
    data: Data,
) -> bool {
    let null: Vec<u16> = "null".encode_utf16().collect();
    stringify(cx, *value.ptr, *replacer.ptr, *space.ptr, &null, callback, data)
}

pub(crate) unsafe fn ToJSON(
    cx: *mut root::JSContext,
    value: root::JS::Handle<JSVal>,
    replacer: root::JS::Handle<*mut root::JSObject>,
    space: root::JS::Handle<JSVal>,
    callback: root::JSONWriteCallback,
    data: Data,
) -> bool {
    stringify(cx, *value.ptr, *replacer.ptr, *space.ptr, &[], callback, data)
}

pub(crate) unsafe fn MapSize(_: *mut root::JSContext, obj: HandleObject) -> u32 {
    match &to_object(*obj.ptr).get().borrow().kind {
        f::ObjectKind::Map(m) => m.size as u32,
        _ => 0,
    }
}

pub(crate) unsafe fn MapEntries(
    cx: *mut root::JSContext,
    obj: HandleObject,
    rval: root::JS::MutableHandleValue,
) -> bool {
    let entries = Cx::from_raw(cx).call_builtin(Builtin::MapEntries, to_object(*obj.ptr).into(), &[]);
    entries.map(|v| *rval.ptr = from_value(v)).is_some()
}

pub(crate) unsafe fn NewWeakMapObject(cx: *mut root::JSContext) -> *mut root::JSObject {
    let cx = Cx::from_raw(cx);
    let ctor = cx.builtin(Builtin::WeakMap);
    let r = cx.scope().construct(ctor, &[], ctor);
    cx.checked(r).map_or(ptr::null_mut(), |v| from_value(v).to_object())
}

pub(crate) unsafe fn IsWeakMapObject(obj: *mut root::JSObject) -> bool {
    matches!(&to_object(obj).get().borrow().kind, f::ObjectKind::Map(m) if m.weak)
}

pub(crate) unsafe fn GetWeakMapEntry(
    cx: *mut root::JSContext,
    mapObj: HandleObject,
    key: HandleValue,
    val: root::JS::MutableHandleValue,
) -> bool {
    let map = to_object(*mapObj.ptr).into();
    let v = Cx::from_raw(cx).call_builtin(Builtin::WeakMapGet, map, &[to_value(*key.ptr)]);
    v.map(|v| *val.ptr = from_value(v)).is_some()
}

pub(crate) unsafe fn SetWeakMapEntry(
    cx: *mut root::JSContext,
    mapObj: HandleObject,
    key: HandleValue,
    val: HandleValue,
) -> bool {
    let args = [to_value(*key.ptr), to_value(*val.ptr)];
    let map = to_object(*mapObj.ptr).into();
    Cx::from_raw(cx).call_builtin(Builtin::WeakMapSet, map, &args).is_some()
}

pub(crate) unsafe fn NewDateObject(
    cx: *mut root::JSContext,
    time: root::JS::ClippedTime,
) -> *mut root::JSObject {
    let a = Cx::from_raw(cx).scope();
    let kind = f::ObjectKind::Date(time.t);
    let proto = Some(a.context.date_proto);
    from_object(f::ObjectData { kind, proto, ..Default::default() }.alloc(a.mc))
}

pub(crate) unsafe fn DateGetMsecSinceEpoch(
    _: *mut root::JSContext,
    obj: HandleObject,
    msecSinceEpoch: *mut f64,
) -> bool {
    *msecSinceEpoch = match to_object(UnwrapObjectStatic(*obj.ptr)).get().borrow().kind {
        f::ObjectKind::Date(t) => t,
        _ => 0.0,
    };
    true
}

fn flag_text(flags: root::JS::RegExpFlags) -> String {
    let all = [
        (root::JS::RegExpFlag_HasIndices, 'd'),
        (root::JS::RegExpFlag_Global, 'g'),
        (root::JS::RegExpFlag_IgnoreCase, 'i'),
        (root::JS::RegExpFlag_Multiline, 'm'),
        (root::JS::RegExpFlag_DotAll, 's'),
        (root::JS::RegExpFlag_Unicode, 'u'),
        (root::JS::RegExpFlag_UnicodeSets, 'v'),
        (root::JS::RegExpFlag_Sticky, 'y'),
    ];
    all.into_iter().filter(|(bit, _)| flags.flags_ & bit != 0).map(|(_, c)| c).collect()
}

pub(crate) unsafe fn NewUCRegExpObject(
    cx: *mut root::JSContext,
    chars: *const u16,
    length: usize,
    flags: root::JS::RegExpFlags,
) -> *mut root::JSObject {
    let cx = Cx::from_raw(cx);
    let a = cx.scope();
    let args = [a.string_units(units(chars, length)).into(), a.string(&flag_text(flags)).into()];
    let ctor = a.context.regexp_ctor.into();
    // It makes a new object only when called without `new`, by the engine or here.
    let r = a.call(ctor, Value::Undefined, &args);
    cx.checked(r).map_or(ptr::null_mut(), |v| from_value(v).to_object())
}

/// Gives the error of a bad pattern in `error`, undefined for a good one.
pub(crate) unsafe fn CheckRegExpSyntax(
    cx: *mut root::JSContext,
    chars: *const u16,
    length: usize,
    flags: root::JS::RegExpFlags,
    error: root::JS::MutableHandle<JSVal>,
) -> bool {
    *error.ptr = crate::sys::jsval::UndefinedValue();
    if NewUCRegExpObject(cx, chars, length, flags).is_null() {
        let Some(e) = Cx::from_raw(cx).scope().mc.take_exception() else { return false };
        *error.ptr = from_value(e);
    }
    true
}

pub(crate) unsafe fn ExecuteRegExpNoStatics(
    cx: *mut root::JSContext,
    reobj: root::JS::Handle<*mut root::JSObject>,
    chars: *const u16,
    length: usize,
    indexp: *mut usize,
    test: bool,
    rval: root::JS::MutableHandle<JSVal>,
) -> bool {
    let cx = Cx::from_raw(cx);
    let a = cx.scope();
    let regexp = to_object(*reobj.ptr);
    let text = a.string_units(units(chars, length)).into();
    let r = a.set_named(regexp.into(), "lastIndex", Value::from(*indexp as f64));
    if cx.checked(r).is_none() {
        return false;
    }
    let which = if test { Builtin::RegExpTest } else { Builtin::RegExpExec };
    let regexp = to_object(*reobj.ptr).into();
    let Some(v) = cx.call_builtin(which, regexp, &[text]) else { return false };
    // SpiderMonkey says null when nothing matches, also when it is only asked whether something does.
    let result = from_value(v);
    *rval.ptr = if test && result.is_boolean() && !result.to_boolean() {
        crate::sys::jsval::NullValue()
    } else {
        result
    };
    let last = cx.scope().get_named(to_object(*reobj.ptr).into(), "lastIndex");
    let Some(last) = cx.checked(last) else { return false };
    *indexp = last.as_number().unwrap_or(0.0) as usize;
    true
}

/// The `index` of an iteration that has a real iterator.
const NOT_ARRAY: u32 = u32::MAX;

pub(crate) unsafe fn JS_ForOfIteratorInit(
    iterator: *mut root::JS::ForOfIterator,
    iterable: HandleValue,
    nonIterableBehavior: root::JS::ForOfIterator_NonIterableBehavior,
) -> bool {
    use root::JS::ForOfIterator_NonIterableBehavior as B;
    let it = &mut *iterator;
    let cx = Cx::from_raw(it.cx_);
    let a = cx.scope();
    let v = to_value(*iterable.ptr);
    it.iterator.data = ptr::null_mut();
    it.index = NOT_ARRAY;
    // An array that nobody has changed the iteration of needs no iterator. Callers still see each of
    // its elements as it is when its turn comes.
    if a.iterates_plainly(v) {
        it.iterator.data = from_value(v).to_object();
        it.index = 0;
        return true;
    }
    if nonIterableBehavior == B::AllowNonIterable {
        let symbol = a.context.symbols.iterator;
        let r = if v.is_nullish() {
            Ok(Value::Undefined)
        } else {
            a.get_keyed(v, symbol.into())
        };
        match cx.checked(r) {
            None => return false,
            Some(v) if v.is_nullish() => return true,
            Some(_) => {}
        }
    }
    let r = cx.scope().get_iterator(v);
    let Some(record) = cx.checked(r) else { return false };
    it.iterator.data = from_value(record.iterator).to_object();
    it.nextMethod.data = from_value(record.next);
    true
}

pub(crate) unsafe fn JS_ForOfIteratorNext(
    iterator: *mut root::JS::ForOfIterator,
    val: root::JS::MutableHandleValue,
    done: *mut bool,
) -> bool {
    let it = &mut *iterator;
    let cx = Cx::from_raw(it.cx_);
    if it.index != NOT_ARRAY {
        let r = cx.scope().array_values_step(to_object(it.iterator.data).into(), it.index as usize);
        let Some(step) = cx.checked(r) else { return false };
        it.index += 1;
        *done = step.is_none();
        *val.ptr = step.map_or(crate::sys::jsval::UndefinedValue(), from_value);
        return true;
    }
    let next = to_value(it.nextMethod.data);
    let record = f::IterRecord { iterator: to_object(it.iterator.data).into(), next };
    let r = cx.scope().iterator_step(record);
    let Some(step) = cx.checked(r) else { return false };
    *done = step.is_none();
    *val.ptr = step.map_or(crate::sys::jsval::UndefinedValue(), from_value);
    true
}

pub(crate) unsafe fn JS_ForOfIteratorValueIsIterable(
    iterator: *const root::JS::ForOfIterator,
) -> bool {
    !(*iterator).iterator.data.is_null()
}

pub(crate) unsafe fn GetBuiltinClass(
    _: *mut root::JSContext,
    obj: root::JS::Handle<*mut root::JSObject>,
    cls: *mut root::js::ESClass,
) -> bool {
    use f::ObjectKind as K;
    use root::js::ESClass as C;
    let object = to_object(UnwrapObjectStatic(*obj.ptr));
    *cls = match &object.get().borrow().kind {
        K::Array => C::Array,
        K::Arguments(_) => C::Arguments,
        K::Error(_) => C::Error,
        K::Function(_) | K::Native(_) | K::NativeClosure(_) | K::Bound(_) => C::Function,
        K::RegExp(_) => C::RegExp,
        K::Primitive(v) => match v {
            v if from_value(*v).is_boolean() => C::Boolean,
            v if v.as_string().is_some() => C::String,
            v if v.as_number().is_some() => C::Number,
            v if from_value(*v).is_bigint() => C::BigInt,
            _ => C::Other,
        },
        K::Map(m) if !m.weak => C::Map,
        K::Set(s) if !s.weak => C::Set,
        K::ArrayBuffer(b) if b.shared => C::SharedArrayBuffer,
        K::ArrayBuffer(_) => C::ArrayBuffer,
        K::Date(_) => C::Date,
        K::Promise { .. } => C::Promise,
        K::Ordinary => C::Object,
        _ => C::Other,
    };
    true
}

pub(crate) unsafe fn IsArgumentsObject(obj: HandleObject) -> bool {
    matches!(to_object(*obj.ptr).get().borrow().kind, f::ObjectKind::Arguments(_))
}

pub(crate) unsafe fn JS_FreezeObject(
    cx: *mut root::JSContext,
    obj: root::JS::Handle<*mut root::JSObject>,
) -> bool {
    let cx = Cx::from_raw(cx);
    let r = cx.scope().set_integrity_level(to_object(*obj.ptr), f::Integrity::Frozen);
    match cx.checked(r) {
        Some(false) => {
            let _ = cx.scope().throw(f::ErrorKind::Type, "can't freeze this object");
            false
        }
        r => r.is_some(),
    }
}

pub(crate) unsafe fn SetArrayLength(
    cx: *mut root::JSContext,
    obj: root::JS::Handle<*mut root::JSObject>,
    length: u32,
) -> bool {
    let cx = Cx::from_raw(cx);
    let r = cx.scope().set_named(to_object(*obj.ptr).into(), "length", Value::from(f64::from(length)));
    cx.checked(r).is_some()
}

pub(crate) unsafe fn JS_ValueToObject(
    cx: *mut root::JSContext,
    v: HandleValue,
    objp: root::JS::MutableHandleObject,
) -> bool {
    *objp.ptr = ptr::null_mut();
    if (*v.ptr).is_null_or_undefined() {
        return true;
    }
    let cx = Cx::from_raw(cx);
    let r = cx.scope().to_object(to_value(*v.ptr));
    cx.checked(r).map(|o| *objp.ptr = from_object(o)).is_some()
}

/// Text for messages: strings in quotes, other values as `String()` gives them.
pub(crate) unsafe fn JS_ValueToSource(
    cx: *mut root::JSContext,
    v: root::JS::Handle<JSVal>,
) -> *mut root::JSString {
    let cx = Cx::from_raw(cx);
    let v = to_value(*v.ptr);
    if v.as_string().is_some() {
        let text = cx.call_builtin(Builtin::JsonStringify, Value::Undefined, &[v]);
        return text.and_then(|v| v.as_string()).map_or(ptr::null_mut(), from_str);
    }
    if from_value(v).is_symbol() {
        return from_str(cx.scope().string("Symbol()"));
    }
    let r = cx.scope().to_string(v);
    cx.checked(r).map_or(ptr::null_mut(), from_str)
}

unsafe fn own_name(cx: *mut root::JSContext, fun: *mut root::JSFunction) -> Option<Str> {
    let name = to_object(fun.cast()).get_own(Cx::from_raw(cx).scope().mc, "name");
    name.and_then(|p| p.value()).and_then(|v| v.as_string()).filter(|s| !s.is_empty())
}

pub(crate) unsafe fn JS_GetFunctionId(
    cx: *mut root::JSContext,
    fun: root::JS::Handle<*mut root::JSFunction>,
    name: root::JS::MutableHandle<*mut root::JSString>,
) -> bool {
    *name.ptr = own_name(cx, *fun.ptr).map_or(ptr::null_mut(), from_str);
    true
}

pub(crate) unsafe fn JS_GetFunctionDisplayId(
    cx: *mut root::JSContext,
    fun: root::JS::Handle<*mut root::JSFunction>,
    name: root::JS::MutableHandle<*mut root::JSString>,
) -> bool {
    JS_GetFunctionId(cx, fun, name)
}

pub(crate) unsafe fn JS_GetFunctionArity(fun: *mut root::JSFunction) -> u16 {
    let length = to_object(fun.cast()).get_own(current().scope().mc, "length");
    length.and_then(|p| p.value()).and_then(|v| v.as_number()).unwrap_or(0.0) as u16
}

pub(crate) unsafe fn JS_LinkConstructorAndPrototype(
    cx: *mut root::JSContext,
    ctor: root::JS::Handle<*mut root::JSObject>,
    proto: root::JS::Handle<*mut root::JSObject>,
) -> bool {
    let link = |from, name: &CStr, to: *mut root::JSObject, attrs: u32| {
        let v = crate::sys::jsval::ObjectValue(to);
        JS_DefineProperty(cx, from, name.as_ptr(), handle(&v), attrs as c_uint)
    };
    let fixed = root::JSPROP_PERMANENT | root::JSPROP_READONLY;
    link(ctor, c"prototype", *proto.ptr, fixed as u32) && link(proto, c"constructor", *ctor.ptr, 0)
}
