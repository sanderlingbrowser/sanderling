/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */
//! Arrays, dates and other built-in objects.

use super::*;

type Handle<T> = root::JS::Handle<T>;
type HandleObject = Handle<*mut root::JSObject>;

pub(crate) unsafe fn NewArrayObject(
    cx: *mut root::JSContext,
    contents: *const root::JS::HandleValueArray,
) -> *mut root::JSObject {
    let items = &arguments(contents);
    from_object(Cx::from_raw(cx).scope().array_from_slice(items))
}

pub(crate) unsafe fn NewArrayObject1(
    cx: *mut root::JSContext,
    length: usize,
) -> *mut root::JSObject {
    let a = Cx::from_raw(cx).scope();
    let array = a.array(Vec::new());
    array.get().set_array_length(a.mc, length as u32);
    from_object(array)
}

pub(crate) unsafe fn GetArrayLength(
    _: *mut root::JSContext,
    obj: HandleObject,
    lengthp: *mut u32,
) -> bool {
    *lengthp = to_object(*obj.ptr).get().array_length().unwrap_or(0);
    true
}

pub(crate) unsafe fn IsArray(
    cx: *mut root::JSContext,
    obj: HandleObject,
    isArray: *mut bool,
) -> bool {
    let cx = Cx::from_raw(cx);
    let r = cx.scope().is_array(to_object(*obj.ptr).into());
    cx.checked(r).map(|b| *isArray = b).is_some()
}

/// Whether the value is an array itself, not a proxy for one.
pub(crate) unsafe fn IsArrayObject(
    _: *mut root::JSContext,
    value: Handle<JSVal>,
    isArray: *mut bool,
) -> bool {
    let v = *value.ptr;
    // Sanderling: avoid materializing an unexposed `Shell` (which is never an Array).
    *isArray = v.is_object() && {
        let obj = v.to_object();
        !is_shell(obj) && f::gc_from_raw::<f::Object<'static>>(obj.cast()).get().is_array()
    };
    true
}

unsafe fn kind<R>(obj: HandleObject, f: impl FnOnce(&f::ObjectKind<'static>) -> R) -> R {
    f(&to_object(*obj.ptr).get().borrow().kind)
}

pub(crate) unsafe fn ObjectIsRegExp(
    _: *mut root::JSContext,
    obj: HandleObject,
    isRegExp: *mut bool,
) -> bool {
    // Sanderling: unexposed `Shell`s are never RegExp objects.
    *isRegExp = !is_shell(*obj.ptr) && kind(obj, |k| matches!(k, f::ObjectKind::RegExp(_)));
    true
}

pub(crate) unsafe fn ObjectIsDate(
    _: *mut root::JSContext,
    obj: HandleObject,
    isDate: *mut bool,
) -> bool {
    // Sanderling: unexposed `Shell`s are never Date objects.
    *isDate = !is_shell(*obj.ptr) && kind(obj, |k| matches!(k, f::ObjectKind::Date(_)));
    true
}

pub(crate) unsafe fn StrictlyEqual(
    _: *mut root::JSContext,
    v1: Handle<JSVal>,
    v2: Handle<JSVal>,
    equal: *mut bool,
) -> bool {
    *equal = to_value(*v1.ptr) == to_value(*v2.ptr);
    true
}

pub(crate) unsafe fn SameValue(
    _: *mut root::JSContext,
    v1: Handle<JSVal>,
    v2: Handle<JSVal>,
    same: *mut bool,
) -> bool {
    *same = to_value(*v1.ptr).same_value(to_value(*v2.ptr));
    true
}

pub(crate) unsafe fn JS_TypeOfValue(
    cx: *mut root::JSContext,
    v: Handle<JSVal>,
) -> root::JSType {
    use root::JSType as T;
    let raw = *v.ptr;
    // Sanderling: unexposed `Shell`s are non-callable objects; avoid materializing them.
    if raw.is_object() && is_shell(raw.to_object()) {
        return T::JSTYPE_OBJECT;
    }
    match Cx::from_raw(cx).scope().type_of(to_value(raw)) {
        "undefined" => T::JSTYPE_UNDEFINED,
        "function" => T::JSTYPE_FUNCTION,
        "string" => T::JSTYPE_STRING,
        "number" => T::JSTYPE_NUMBER,
        "boolean" => T::JSTYPE_BOOLEAN,
        "symbol" => T::JSTYPE_SYMBOL,
        "bigint" => T::JSTYPE_BIGINT,
        _ => T::JSTYPE_OBJECT,
    }
}

pub(crate) unsafe fn ToObjectSlow(
    cx: *mut root::JSContext,
    v: Handle<JSVal>,
    _reportScanStack: bool,
) -> *mut root::JSObject {
    let cx = Cx::from_raw(cx);
    let r = cx.scope().to_object(to_value(*v.ptr));
    cx.checked(r).map_or(ptr::null_mut(), from_object)
}

/// The value of `document.all`, which has `obj` behind it from now on in this realm. To scripts it
/// is falsy, `== null` and of the type "undefined", but not `=== undefined`.
pub(crate) unsafe fn document_all(
    cx: *mut root::JSContext,
    obj: HandleObject,
) -> JSVal {
    let a = Cx::from_raw(cx).scope();
    a.set_document_all(to_object(*obj.ptr));
    from_value(f::Value::DocumentAll)
}
