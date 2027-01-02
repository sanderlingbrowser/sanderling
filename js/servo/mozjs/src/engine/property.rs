/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */
//! Properties.

use std::ffi::c_uint;

use super::*;
use crate::sys::jsval::{Int32Value, UndefinedValue};

type Handle<T> = root::JS::Handle<T>;
type HandleObject = Handle<*mut root::JSObject>;
type HandleId = Handle<root::jsid>;
type HandleValue = Handle<JSVal>;

/// A property's descriptor from SpiderMonkey's `JSPROP_*` flags.
fn with_attributes(attrs: c_uint, descriptor: f::Descriptor<'static>) -> f::Descriptor<'static> {
    f::Descriptor {
        enumerable: Some(attrs & root::JSPROP_ENUMERATE as c_uint != 0),
        configurable: Some(attrs & root::JSPROP_PERMANENT as c_uint == 0),
        ..descriptor
    }
}

pub(crate) fn property(v: Value, attrs: c_uint) -> f::Descriptor<'static> {
    let writable = Some(attrs & root::JSPROP_READONLY as c_uint == 0);
    with_attributes(attrs, f::Descriptor { value: Some(v), writable, ..Default::default() })
}

fn accessor(get: Option<Object>, set: Option<Object>, attrs: c_uint) -> f::Descriptor<'static> {
    let descriptor = f::Descriptor { get: Some(get), set: Some(set), ..Default::default() };
    with_attributes(attrs, descriptor)
}

/// The key named by a C string.
unsafe fn named(cx: &Cx, name: *const c_char) -> PropertyKey {
    PropertyKey::String(cx.scope().string(&text(name)))
}

fn indexed(cx: &Cx, index: u32) -> PropertyKey {
    PropertyKey::String(cx.scope().string(&index.to_string()))
}

unsafe fn key(cx: &Cx, id: HandleId) -> PropertyKey {
    to_key(cx.scope(), *id.ptr)
}

unsafe fn give(cx: &Cx, r: Result<Value, f::Error>, out: root::JS::MutableHandle<JSVal>) -> bool {
    cx.checked(r).map(|v| *out.ptr = from_value(v)).is_some()
}

unsafe fn found(cx: &Cx, r: Result<bool, f::Error>, out: *mut bool) -> bool {
    cx.checked(r).map(|v| *out = v).is_some()
}

/// Reports a refused operation as SpiderMonkey does: the caller decides if that is an error.
unsafe fn outcome(
    cx: &Cx,
    r: Result<bool, f::Error>,
    refused: root::JSErrNum,
    out: *mut root::JS::ObjectOpResult,
) -> bool {
    cx.checked(r).map(|ok| (*out).code_ = if ok { 0 } else { refused as usize }).is_some()
}

unsafe fn get(cx: &Cx, obj: HandleObject, key: f::Key<'_, 'static>, vp: root::JS::MutableHandle<JSVal>) -> bool {
    let object = to_object(*obj.ptr).into();
    let r = cx.scope().get_key(object, key, object);
    give(cx, r, vp)
}

/// Assigns as sloppy code does: a refused assignment is ignored.
unsafe fn set(cx: &Cx, obj: HandleObject, key: PropertyKey, v: HandleValue) -> bool {
    let object = to_object(*obj.ptr).into();
    let r = cx.scope().set_key(object, key.key(), to_value(*v.ptr), object);
    cx.checked(r).is_some()
}

unsafe fn define(cx: &Cx, obj: HandleObject, key: PropertyKey, d: f::Descriptor<'static>) -> bool {
    let r = cx.scope().define_property_or_throw(to_object(*obj.ptr), key.key(), d);
    cx.checked(r).is_some()
}

pub(crate) unsafe fn JS_GetProperty(
    cx: *mut root::JSContext,
    obj: HandleObject,
    name: *const c_char,
    vp: root::JS::MutableHandle<JSVal>,
) -> bool {
    let cx = Cx::from_raw(cx);
    get(cx, obj, f::Key::Str(&text(name)), vp)
}

/// Gives what the object has under `name` and true, or false if it has no such property: as `JS_HasProperty` and then
/// `JS_GetProperty`, but ordinary objects are searched once.
pub(crate) unsafe fn get_if_there(
    cx: *mut root::JSContext,
    obj: HandleObject,
    name: &CStr,
    vp: root::JS::MutableHandle<JSVal>,
) -> Result<bool, ()> {
    let object = to_object(*obj.ptr);
    give_if_there(Cx::from_raw(cx), object, f::Key::Str(&name.to_string_lossy()), object.into(), vp)
}

/// As `JS_HasPropertyById` and then `JS_ForwardGetPropertyTo`, in the same way.
pub(crate) unsafe fn forward_get_if_there(
    cx: *mut root::JSContext,
    obj: HandleObject,
    id: HandleId,
    receiver: HandleValue,
    vp: root::JS::MutableHandle<JSVal>,
) -> Result<bool, ()> {
    let cx = Cx::from_raw(cx);
    give_if_there(cx, to_object(*obj.ptr), key(cx, id).key(), to_value(*receiver.ptr), vp)
}

unsafe fn give_if_there(
    cx: &Cx,
    object: Object,
    key: f::Key<'_, 'static>,
    receiver: Value,
    vp: root::JS::MutableHandle<JSVal>,
) -> Result<bool, ()> {
    match cx.checked(cx.scope().get_if_there(object, key, receiver)) {
        Some(Some(v)) => {
            *vp.ptr = from_value(v);
            Ok(true)
        },
        Some(None) => Ok(false),
        None => Err(()),
    }
}

pub(crate) unsafe fn JS_GetPropertyById(
    cx: *mut root::JSContext,
    obj: HandleObject,
    id: HandleId,
    vp: root::JS::MutableHandle<JSVal>,
) -> bool {
    let cx = Cx::from_raw(cx);
    get(cx, obj, key(cx, id).key(), vp)
}

pub(crate) unsafe fn JS_GetElement(
    cx: *mut root::JSContext,
    obj: HandleObject,
    index: u32,
    vp: root::JS::MutableHandle<JSVal>,
) -> bool {
    let cx = Cx::from_raw(cx);
    let r = cx.scope().get_index(to_object(*obj.ptr).into(), index.into());
    give(cx, r, vp)
}

pub(crate) unsafe fn JS_ForwardGetPropertyTo(
    cx: *mut root::JSContext,
    obj: HandleObject,
    id: HandleId,
    receiver: HandleValue,
    vp: root::JS::MutableHandle<JSVal>,
) -> bool {
    let cx = Cx::from_raw(cx);
    let key = key(cx, id);
    let r = cx.scope().get_key(to_object(*obj.ptr).into(), key.key(), to_value(*receiver.ptr));
    give(cx, r, vp)
}

pub(crate) unsafe fn JS_SetProperty(
    cx: *mut root::JSContext,
    obj: HandleObject,
    name: *const c_char,
    v: HandleValue,
) -> bool {
    let cx = Cx::from_raw(cx);
    set(cx, obj, named(cx, name), v)
}

pub(crate) unsafe fn JS_SetPropertyById(
    cx: *mut root::JSContext,
    obj: HandleObject,
    id: HandleId,
    v: HandleValue,
) -> bool {
    let cx = Cx::from_raw(cx);
    set(cx, obj, key(cx, id), v)
}

pub(crate) unsafe fn JS_SetElement(
    cx: *mut root::JSContext,
    obj: HandleObject,
    index: u32,
    v: HandleValue,
) -> bool {
    let cx = Cx::from_raw(cx);
    set(cx, obj, indexed(cx, index), v)
}

pub(crate) unsafe fn JS_ForwardSetPropertyTo(
    cx: *mut root::JSContext,
    obj: HandleObject,
    id: HandleId,
    v: HandleValue,
    receiver: HandleValue,
    result: *mut root::JS::ObjectOpResult,
) -> bool {
    let cx = Cx::from_raw(cx);
    let key = key(cx, id);
    let object = to_object(*obj.ptr).into();
    let r = cx.scope().set_key(object, key.key(), to_value(*v.ptr), to_value(*receiver.ptr));
    outcome(cx, r, root::JSErrNum::JSMSG_READ_ONLY, result)
}

pub(crate) unsafe fn JS_HasProperty(
    cx: *mut root::JSContext,
    obj: HandleObject,
    name: *const c_char,
    foundp: *mut bool,
) -> bool {
    let cx = Cx::from_raw(cx);
    let r = cx.scope().has_key(to_object(*obj.ptr), f::Key::Str(&text(name)));
    found(cx, r, foundp)
}

pub(crate) unsafe fn JS_HasPropertyById(
    cx: *mut root::JSContext,
    obj: HandleObject,
    id: HandleId,
    foundp: *mut bool,
) -> bool {
    let cx = Cx::from_raw(cx);
    let key = key(cx, id);
    let r = cx.scope().has_key(to_object(*obj.ptr), key.key());
    found(cx, r, foundp)
}

pub(crate) unsafe fn JS_HasOwnPropertyById(
    cx: *mut root::JSContext,
    obj: HandleObject,
    id: HandleId,
    foundp: *mut bool,
) -> bool {
    let cx = Cx::from_raw(cx);
    let key = key(cx, id);
    let r = cx.scope().has_own_property(to_object(*obj.ptr), key.key());
    found(cx, r, foundp)
}

pub(crate) unsafe fn JS_AlreadyHasOwnPropertyById(
    cx: *mut root::JSContext,
    obj: HandleObject,
    id: HandleId,
    foundp: *mut bool,
) -> bool {
    JS_HasOwnPropertyById(cx, obj, id, foundp)
}

pub(crate) unsafe fn JS_DeletePropertyById(
    cx: *mut root::JSContext,
    obj: HandleObject,
    id: HandleId,
    result: *mut root::JS::ObjectOpResult,
) -> bool {
    let cx = Cx::from_raw(cx);
    let key = key(cx, id);
    let r = cx.scope().delete_property(to_object(*obj.ptr), key.key());
    outcome(cx, r, root::JSErrNum::JSMSG_CANT_DELETE, result)
}

pub(crate) unsafe fn JS_DeletePropertyById1(
    cx: *mut root::JSContext,
    obj: HandleObject,
    id: HandleId,
) -> bool {
    let mut ignored = root::JS::ObjectOpResult { code_: 0 };
    JS_DeletePropertyById(cx, obj, id, &mut ignored)
}

pub(crate) unsafe fn JS_DefineProperty(
    cx: *mut root::JSContext,
    obj: HandleObject,
    name: *const c_char,
    value: HandleValue,
    attrs: c_uint,
) -> bool {
    let cx = Cx::from_raw(cx);
    define(cx, obj, named(cx, name), property(to_value(*value.ptr), attrs))
}

/// The getter and setter made of a pair of natives.
unsafe fn accessors(
    cx: &Cx,
    key: PropertyKey,
    getter: root::JSNativeWrapper,
    setter: root::JSNativeWrapper,
    attrs: c_uint,
) -> f::Descriptor<'static> {
    let name = cx.scope().key_text(key.key());
    let name = match key {
        PropertyKey::String(_) => name,
        PropertyKey::Symbol(_) => symbol_name(cx, key),
    };
    let make = |wrapper: root::JSNativeWrapper, prefix, length| {
        wrapper.op.is_some().then(|| {
            let name = &format!("{prefix} {name}");
            NewNative { native: wrapper.op, info: wrapper.info, name, length, constructor: false }.make(cx)
        })
    };
    let get = make(getter, "get", 0);
    accessor(get, make(setter, "set", 1), attrs)
}

/// The name of a function kept under the symbol `key`: its description in brackets.
fn symbol_name(cx: &Cx, key: PropertyKey) -> String {
    let PropertyKey::Symbol(s) = key else { unreachable!("a symbol") };
    let described = cx.scope().symbol_descriptive(s);
    let text = described.get().as_str();
    let inner = text.strip_prefix("Symbol(").and_then(|t| t.strip_suffix(')')).unwrap_or(text);
    if inner.is_empty() { String::new() } else { format!("[{inner}]") }
}

pub(crate) unsafe fn JS_DefineProperty1(
    cx: *mut root::JSContext,
    obj: HandleObject,
    name: *const c_char,
    getter: root::JSNative,
    setter: root::JSNative,
    attrs: c_uint,
) -> bool {
    let cx = Cx::from_raw(cx);
    let key = named(cx, name);
    let wrap = |op| root::JSNativeWrapper { op, info: ptr::null() };
    let descriptor = accessors(cx, key, wrap(getter), wrap(setter), attrs);
    define(cx, obj, key, descriptor)
}

pub(crate) unsafe fn JS_DefineElement(
    cx: *mut root::JSContext,
    obj: HandleObject,
    index: u32,
    value: HandleValue,
    attrs: c_uint,
) -> bool {
    let cx = Cx::from_raw(cx);
    define(cx, obj, indexed(cx, index), property(to_value(*value.ptr), attrs))
}

pub(crate) unsafe fn JS_DefinePropertyById2(
    cx: *mut root::JSContext,
    obj: HandleObject,
    id: HandleId,
    value: HandleValue,
    attrs: c_uint,
) -> bool {
    let cx = Cx::from_raw(cx);
    define(cx, obj, key(cx, id), property(to_value(*value.ptr), attrs))
}

pub(crate) unsafe fn to_descriptor(d: &root::JS::PropertyDescriptor) -> f::Descriptor<'static> {
    let when = |has: bool, v: bool| has.then_some(v);
    f::Descriptor {
        value: d.hasValue_().then(|| to_value(d.value_)),
        writable: when(d.hasWritable_(), d.writable_()),
        get: d.hasGetter_().then(|| to_object_or_none(d.getter_)),
        set: d.hasSetter_().then(|| to_object_or_none(d.setter_)),
        enumerable: when(d.hasEnumerable_(), d.enumerable_()),
        configurable: when(d.hasConfigurable_(), d.configurable_()),
    }
}

pub(crate) fn set_descriptor(to: &mut root::JS::PropertyDescriptor, d: f::Descriptor<'static>) {
    to.set_hasEnumerable_(d.enumerable.is_some());
    to.set_enumerable_(d.enumerable == Some(true));
    to.set_hasConfigurable_(d.configurable.is_some());
    to.set_configurable_(d.configurable == Some(true));
    to.set_hasWritable_(d.writable.is_some());
    to.set_writable_(d.writable == Some(true));
    to.set_hasValue_(d.value.is_some());
    to.value_ = d.value.map_or_else(UndefinedValue, from_value);
    to.set_hasGetter_(d.get.is_some());
    to.getter_ = from_object_or_none(d.get.flatten());
    to.set_hasSetter_(d.set.is_some());
    to.setter_ = from_object_or_none(d.set.flatten());
}

pub(crate) unsafe fn JS_DefinePropertyById(
    cx: *mut root::JSContext,
    obj: HandleObject,
    id: HandleId,
    desc: Handle<root::JS::PropertyDescriptor>,
    result: *mut root::JS::ObjectOpResult,
) -> bool {
    let cx = Cx::from_raw(cx);
    let key = key(cx, id);
    let descriptor = to_descriptor(&*desc.ptr);
    let r = cx.scope().define_own_property(to_object(*obj.ptr), key.key(), descriptor);
    outcome(cx, r, root::JSErrNum::JSMSG_CANT_REDEFINE_PROP, result)
}

pub(crate) unsafe fn JS_DefinePropertyById1(
    cx: *mut root::JSContext,
    obj: HandleObject,
    id: HandleId,
    desc: Handle<root::JS::PropertyDescriptor>,
) -> bool {
    let cx = Cx::from_raw(cx);
    define(cx, obj, key(cx, id), to_descriptor(&*desc.ptr))
}

pub(crate) unsafe fn SetDataPropertyDescriptor(
    desc: root::JS::MutableHandle<root::JS::PropertyDescriptor>,
    value: HandleValue,
    attrs: u32,
) {
    set_descriptor(&mut *desc.ptr, property(to_value(*value.ptr), attrs));
}

pub(crate) unsafe fn SetAccessorPropertyDescriptor(
    desc: root::JS::MutableHandle<root::JS::PropertyDescriptor>,
    getter: HandleObject,
    setter: HandleObject,
    attrs: u32,
) {
    let (get, set) = (to_object_or_none(*getter.ptr), to_object_or_none(*setter.ptr));
    set_descriptor(&mut *desc.ptr, accessor(get, set, attrs));
}

unsafe fn give_descriptor(
    p: Option<f::Property<'static>>,
    desc: root::JS::MutableHandle<root::JS::PropertyDescriptor>,
    is_none: *mut bool,
) {
    *is_none = p.is_none();
    set_descriptor(&mut *desc.ptr, p.map_or_else(Default::default, Into::into));
}

pub(crate) unsafe fn JS_GetOwnPropertyDescriptorById(
    cx: *mut root::JSContext,
    obj: HandleObject,
    id: HandleId,
    desc: root::JS::MutableHandle<root::JS::PropertyDescriptor>,
    isNone: *mut bool,
) -> bool {
    let cx = Cx::from_raw(cx);
    let key = key(cx, id);
    let r = cx.scope().get_own_property(to_object(*obj.ptr), key.key());
    cx.checked(r).map(|p| give_descriptor(p, desc, isNone)).is_some()
}

pub(crate) unsafe fn JS_GetPropertyDescriptorById(
    cx: *mut root::JSContext,
    obj: HandleObject,
    id: HandleId,
    desc: root::JS::MutableHandle<root::JS::PropertyDescriptor>,
    holder: root::JS::MutableHandleObject,
    isNone: *mut bool,
) -> bool {
    let cx = Cx::from_raw(cx);
    let key = key(cx, id);
    let mut at = Some(to_object(*obj.ptr));
    while let Some(object) = at {
        let r = cx.scope().get_own_property(object, key.key());
        let Some(p) = cx.checked(r) else { return false };
        if p.is_some() {
            *holder.ptr = from_object(object);
            give_descriptor(p, desc, isNone);
            return true;
        }
        let r = cx.scope().get_prototype_of(object);
        let Some(proto) = cx.checked(r) else { return false };
        at = proto;
    }
    *holder.ptr = ptr::null_mut();
    give_descriptor(None, desc, isNone);
    true
}

pub(crate) unsafe fn FromPropertyDescriptor(
    cx: *mut root::JSContext,
    desc_: Handle<root::JS::PropertyDescriptor>,
    vp: root::JS::MutableHandle<JSVal>,
) -> bool {
    let p = to_descriptor(&*desc_.ptr).complete();
    *vp.ptr = from_value(Cx::from_raw(cx).scope().from_property_descriptor(Some(p)));
    true
}

/// The key a table of properties or functions names: a string, or a well-known symbol's code
/// plus one.
unsafe fn spec_key(cx: &Cx, name: root::JSPropertySpec_Name) -> PropertyKey {
    let code = name.symbol_;
    if code != 0 && code - 1 < root::JS::SymbolCode::Limit as usize {
        let which: root::JS::SymbolCode = std::mem::transmute((code - 1) as u32);
        return PropertyKey::Symbol(to_symbol(GetWellKnownSymbol(cx.as_raw(), which)));
    }
    named(cx, name.string_)
}

pub(crate) unsafe fn JS_DefineProperties(
    cx: *mut root::JSContext,
    obj: HandleObject,
    ps: *const root::JSPropertySpec,
) -> bool {
    let cx = Cx::from_raw(cx);
    let mut at = ps;
    while !(*at).name.string_.is_null() {
        let spec = &*at;
        let key = spec_key(cx, spec.name);
        let attrs = spec.attributes_ as c_uint;
        let descriptor = match spec.kind_ {
            root::JSPropertySpec_Kind::NativeAccessor => {
                let pair = &spec.u.accessors;
                accessors(cx, key, pair.getter.native, pair.setter.native, attrs)
            }
            root::JSPropertySpec_Kind::Value => {
                use root::JSPropertySpec_ValueWrapper_Type as T;
                let value = &spec.u.value;
                let v = match value.type_ {
                    T::String => {
                        from_value(cx.scope().string(&text(value.__bindgen_anon_1.string)).into())
                    }
                    T::Int32 => Int32Value(value.__bindgen_anon_1.int32),
                    T::Double => crate::sys::jsval::DoubleValue(value.__bindgen_anon_1.double_),
                };
                property(to_value(v), attrs)
            }
            root::JSPropertySpec_Kind::SelfHostedAccessor => {
                panic!("self-hosted accessors are not implemented")
            }
        };
        if !define(cx, obj, key, descriptor) {
            return false;
        }
        at = at.add(1);
    }
    true
}

pub(crate) unsafe fn JS_DefineFunctions(
    cx: *mut root::JSContext,
    obj: HandleObject,
    fs: *const root::JSFunctionSpec,
) -> bool {
    let cx = Cx::from_raw(cx);
    let mut at = fs;
    while !(*at).name.string_.is_null() {
        let spec = &*at;
        let key = spec_key(cx, spec.name);
        let attrs = spec.flags as c_uint;
        let function: Value = if spec.selfHostedName.is_null() {
            let name = match key {
                PropertyKey::String(s) => s.get().as_str().to_owned(),
                PropertyKey::Symbol(_) => symbol_name(cx, key),
            };
            NewNative {
                native: spec.call.op,
                info: spec.call.info,
                name: &name,
                length: spec.nargs.into(),
                constructor: attrs & root::JSFUN_CONSTRUCTOR != 0,
            }
            .make(cx)
            .into()
        } else {
            match self_hosted(cx, &text(spec.selfHostedName)) {
                Some(v) => v,
                None => return false,
            }
        };
        if !define(cx, obj, key, property(function, attrs)) {
            return false;
        }
        at = at.add(1);
    }
    true
}

/// SpiderMonkey's own JavaScript functions that the DOM bindings name: the array methods that
/// iterable interfaces share.
fn self_hosted(cx: &Cx, name: &str) -> Option<Value> {
    let method = match name {
        "$ArrayValues" => "values",
        "ArrayEntries" => "entries",
        "ArrayKeys" => "keys",
        "ArrayForEach" => "forEach",
        name => panic!("self-hosted function {name} is not implemented"),
    };
    let array = cx.scope().context.array_proto.into();
    let r = cx.scope().get_named(array, method);
    cx.checked(r)
}

pub(crate) unsafe fn GetPropertyKeys(
    cx: *mut root::JSContext,
    obj: HandleObject,
    flags: c_uint,
    props: root::JS::MutableHandleIdVector,
) -> bool {
    let cx = Cx::from_raw(cx);
    let has = |flag: u32| flags & flag != 0;
    let mut at = Some(to_object(*obj.ptr));
    let mut seen = std::collections::HashSet::new();
    while let Some(object) = at {
        let r = cx.scope().own_property_keys(object);
        let Some(keys) = cx.checked(r) else { return false };
        for key in keys {
            let symbol = matches!(key, PropertyKey::Symbol(_));
            if symbol && !has(root::JSITER_SYMBOLS | root::JSITER_SYMBOLSONLY)
                || !symbol && has(root::JSITER_SYMBOLSONLY)
            {
                continue;
            }
            if !has(root::JSITER_OWNONLY) {
                let new = match key {
                    PropertyKey::String(s) => seen.insert(s.get().units().to_vec()),
                    PropertyKey::Symbol(_) => true,
                };
                if !new {
                    continue;
                }
            }
            if !has(root::JSITER_HIDDEN) {
                let r = cx.scope().get_own_property(object, key.key());
                match cx.checked(r) {
                    None => return false,
                    Some(p) if !p.is_some_and(|p| p.enumerable) => continue,
                    Some(_) => {}
                }
            }
            id_vector(props).push(from_key(key));
        }
        if has(root::JSITER_OWNONLY) {
            break;
        }
        let r = cx.scope().get_prototype_of(object);
        let Some(proto) = cx.checked(r) else { return false };
        at = proto;
    }
    true
}

/// A handle to `ids` for hooks that fill a list.
pub(crate) fn id_vector_handle(ids: &mut Vec<root::jsid>) -> root::JS::MutableHandleIdVector {
    root::JS::MutableHandleIdVector { ptr: ptr::from_mut(ids).cast() }
}

unsafe fn id_vector<'a>(v: root::JS::MutableHandleIdVector) -> &'a mut Vec<root::jsid> {
    &mut *v.ptr.cast()
}

/// Lists of ids that Rust owns are rooted while they exist.
pub(crate) unsafe fn CreateRootedIdVector(
    cx: *mut root::JSContext,
) -> *mut root::JS::PersistentRootedIdVector {
    let v = Box::into_raw(Box::<Vec<root::jsid>>::default());
    Cx::from_raw(cx).roots.ids.borrow_mut().push(v);
    v.cast()
}

pub(crate) unsafe fn DestroyRootedIdVector(v: *mut root::JS::PersistentRootedIdVector) {
    if let Some(cx) = try_current() {
        cx.roots.ids.borrow_mut().retain(|p| !ptr::eq(*p, v.cast()));
    }
    drop(Box::from_raw(v.cast::<Vec<root::jsid>>()));
}

pub(crate) unsafe fn GetIdVectorAddress(
    v: *mut root::JS::PersistentRootedIdVector,
) -> Data {
    v.cast()
}

pub(crate) unsafe fn SliceRootedIdVector(
    v: *const root::JS::PersistentRootedIdVector,
    length: *mut usize,
) -> *const root::jsid {
    let v = &*v.cast::<Vec<root::jsid>>();
    *length = v.len();
    v.as_ptr()
}

pub(crate) unsafe fn AppendToIdVector(v: root::JS::MutableHandleIdVector, id: HandleId) -> bool {
    id_vector(v).push(*id.ptr);
    true
}

pub(crate) unsafe fn JS_GetPrototype(
    cx: *mut root::JSContext,
    obj: HandleObject,
    result: root::JS::MutableHandleObject,
) -> bool {
    let cx = Cx::from_raw(cx);
    let r = cx.scope().get_prototype_of(to_object(*obj.ptr));
    cx.checked(r).map(|p| *result.ptr = from_object_or_none(p)).is_some()
}

pub(crate) unsafe fn JS_SetPrototype(
    cx: *mut root::JSContext,
    obj: HandleObject,
    proto: HandleObject,
) -> bool {
    let cx = Cx::from_raw(cx);
    let r = cx.scope().set_prototype_of(to_object(*obj.ptr), to_object_or_none(*proto.ptr));
    match cx.checked(r) {
        Some(false) => {
            let _ = cx.scope().throw(f::ErrorKind::Type, "can't set prototype of this object");
            false
        }
        r => r.is_some(),
    }
}

pub(crate) unsafe fn JS_IsExtensible(
    cx: *mut root::JSContext,
    obj: HandleObject,
    extensible: *mut bool,
) -> bool {
    let cx = Cx::from_raw(cx);
    let r = cx.scope().is_extensible(to_object(*obj.ptr));
    found(cx, r, extensible)
}

pub(crate) unsafe fn JS_PreventExtensions(
    cx: *mut root::JSContext,
    obj: HandleObject,
    result: *mut root::JS::ObjectOpResult,
) -> bool {
    let cx = Cx::from_raw(cx);
    let r = cx.scope().prevent_extensions(to_object(*obj.ptr));
    outcome(cx, r, root::JSErrNum::JSMSG_CANT_CHANGE_EXTENSIBILITY, result)
}

pub(crate) unsafe fn GetStaticPrototype(obj: *mut root::JSObject) -> *mut root::JSObject {
    from_object_or_none(to_object(obj).get().proto())
}

pub(crate) unsafe fn GetObjectProto(
    cx: *mut root::JSContext,
    obj: HandleObject,
    proto: root::JS::MutableHandleObject,
) -> bool {
    JS_GetPrototype(cx, obj, proto)
}

pub(crate) unsafe fn JS_HasOwnProperty(
    cx: *mut root::JSContext,
    obj: root::JS::Handle<*mut root::JSObject>,
    name: *const c_char,
    foundp: *mut bool,
) -> bool {
    let cx = Cx::from_raw(cx);
    let r = cx.scope().get_own_property(to_object(*obj.ptr), named(cx, name).key());
    cx.checked(r).map(|p| *foundp = p.is_some()).is_some()
}

pub(crate) unsafe fn JS_DefineProperty3(
    cx: *mut root::JSContext,
    obj: root::JS::Handle<*mut root::JSObject>,
    name: *const c_char,
    value: root::JS::Handle<*mut root::JSObject>,
    attrs: c_uint,
) -> bool {
    let v = crate::sys::jsval::ObjectOrNullValue(*value.ptr);
    JS_DefineProperty(cx, obj, name, handle(&v), attrs)
}

pub(crate) unsafe fn JS_DefineProperty4(
    cx: *mut root::JSContext,
    obj: root::JS::Handle<*mut root::JSObject>,
    name: *const c_char,
    value: root::JS::Handle<*mut root::JSString>,
    attrs: c_uint,
) -> bool {
    let v = crate::sys::jsval::StringValue(&**value.ptr);
    JS_DefineProperty(cx, obj, name, handle(&v), attrs)
}

pub(crate) unsafe fn JS_DefineProperty5(
    cx: *mut root::JSContext,
    obj: root::JS::Handle<*mut root::JSObject>,
    name: *const c_char,
    value: i32,
    attrs: c_uint,
) -> bool {
    JS_DefineProperty(cx, obj, name, handle(&crate::sys::jsval::Int32Value(value)), attrs)
}

pub(crate) unsafe fn JS_DefinePropertyById5(
    cx: *mut root::JSContext,
    obj: root::JS::Handle<*mut root::JSObject>,
    id: root::JS::Handle<root::jsid>,
    value: root::JS::Handle<*mut root::JSObject>,
    attrs: c_uint,
) -> bool {
    let v = crate::sys::jsval::ObjectOrNullValue(*value.ptr);
    JS_DefinePropertyById2(cx, obj, id, handle(&v), attrs)
}

pub(crate) unsafe fn JS_DefineUCProperty2(
    cx: *mut root::JSContext,
    obj: root::JS::Handle<*mut root::JSObject>,
    name: *const u16,
    namelen: usize,
    value: root::JS::Handle<JSVal>,
    attrs: c_uint,
) -> bool {
    let cx = Cx::from_raw(cx);
    let units = if namelen == 0 { &[] } else { std::slice::from_raw_parts(name, namelen) };
    let key = PropertyKey::String(cx.scope().string_units(units));
    define(cx, obj, key, property(to_value(*value.ptr), attrs))
}
