/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */
//! Proxies with handlers written in Rust, wrappers, and window proxies.
//!
//! Such an object is one of the engine's exotic objects: the engine asks `RustProxy` for each
//! internal method, which calls the handler's traps. What a handler leaves out behaves as in
//! `js::BaseProxyHandler`, or is done on the object behind the proxy for the forwarding kinds.
//!
//! `across` has the wrappers that isolate realms from each other.

use std::sync::atomic::AtomicU8;

use super::*;
use crate::glue::ProxyTraps;
use crate::sys::jsval::{ObjectValue, UndefinedValue};

type HandleObject = root::JS::HandleObject;
type HandleId = root::JS::HandleId;
type HandleValue = root::JS::HandleValue;
type HasOwn = unsafe extern "C" fn(*mut root::JSContext, HandleObject, HandleId, *mut bool) -> bool;

pub(crate) fn handle<T>(p: &T) -> root::JS::Handle<T> {
    unsafe { root::JS::Handle::from_marked_location(p) }
}

pub(crate) fn handle_mut<T>(p: &mut T) -> root::JS::MutableHandle<T> {
    unsafe { root::JS::MutableHandle::from_marked_location(p) }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Base,
    Forwarding,
    /// As `Forwarding`, and `UnwrapObjectDynamic` and the like see through it.
    Wrapper,
}

/// What `CreateProxyHandler` and its siblings return.
pub(crate) struct ProxyHandler {
    pub traps: ProxyTraps,
    extra: *const c_void,
    kind: Kind,
}

// The traps of a handler without any, and nothing extra, can be shared.
unsafe impl Sync for ProxyHandler {}

impl ProxyHandler {
    /// For wrappers whose behaviour is the engine's own.
    pub const fn wrapper() -> Self {
        Self { traps: unsafe { std::mem::zeroed() }, extra: ptr::null(), kind: Kind::Wrapper }
    }
}

/// The part of a `ClassObject` that makes it a proxy.
pub(crate) struct ProxyPart {
    pub handler: *const ProxyHandler,
    pub private: Cell<JSVal>,
}

/// Only its address matters.
static FAMILY: AtomicU8 = AtomicU8::new(0);

fn new_handler(traps: *const ProxyTraps, extra: *const c_void, kind: Kind) -> *const c_void {
    let traps = unsafe { ptr::read(traps) };
    Box::into_raw(Box::new(ProxyHandler { traps, extra, kind })).cast_const().cast()
}

pub(crate) unsafe fn CreateProxyHandler(
    aTraps: *const ProxyTraps,
    aExtra: *const c_void,
) -> *const c_void {
    new_handler(aTraps, aExtra, Kind::Base)
}

pub(crate) unsafe fn CreateForwardingProxyHandler(
    aTraps: *const ProxyTraps,
    aExtra: *const c_void,
) -> *const c_void {
    new_handler(aTraps, aExtra, Kind::Forwarding)
}

pub(crate) unsafe fn CreateWrapperProxyHandler(aTraps: *const ProxyTraps) -> *const c_void {
    new_handler(aTraps, ptr::null(), Kind::Wrapper)
}

pub(crate) unsafe fn DeleteWrapperProxyHandler(handler: *const c_void) {
    drop(Box::from_raw(handler.cast_mut().cast::<ProxyHandler>()));
}

const fn proxy_class() -> root::JSClass {
    let mut class = class(c"Proxy", 2 << root::JSCLASS_RESERVED_SLOTS_SHIFT);
    class.flags |= root::JSClass_NON_NATIVE | root::JSCLASS_IS_PROXY;
    class
}

static PROXY: root::JSClass = proxy_class();
static WINDOW_PROXY: root::JSClass = proxy_class();

/// Makes a proxy. With a lazy prototype, the handler is asked for it each time.
unsafe fn new_proxy(
    cx: *mut root::JSContext,
    handler: *const c_void,
    private: JSVal,
    proto: Option<Object>,
    clasp: *const root::JSClass,
) -> *mut root::JSObject {
    let cx = Cx::from_raw(cx);
    let a = cx.scope();
    let clasp = if clasp.is_null() { &raw const PROXY } else { clasp };
    let proxy = ProxyPart { handler: handler.cast(), private: Cell::new(private) };
    let data = class_data(clasp, cx.realm(), Some(proxy));
    let kind = f::ObjectKind::Exotic { data, by: &RustProxy };
    from_object(f::ObjectData { kind, proto, ..Default::default() }.alloc(a.mc))
}

/// Makes a wrapper that behaves as `by` says, and keeps the realm of `target` alive.
pub(crate) unsafe fn new_wrapper(
    cx: &Cx,
    target: Object,
    handler: &'static ProxyHandler,
    by: &'static dyn f::Exotic,
) -> Object {
    let global = object_realm(from_object(target)).global();
    let proxy = ProxyPart { handler, private: Cell::new(ObjectValue(from_object(target))) };
    let data = class_data(&PROXY, cx.realm(), Some(proxy));
    let kind = f::ObjectKind::Exotic { data, by };
    let wrapper = f::ObjectData { kind, ..Default::default() }.alloc(cx.scope().mc);
    JS_SetReservedSlot(from_object(wrapper), 0, &ObjectValue(from_object(global)));
    wrapper
}

/// The object behind `wrapper`.
pub(crate) unsafe fn wrapped(wrapper: Object) -> Object {
    to_object(proxy(from_object(wrapper)).private.get().to_object())
}

pub(crate) unsafe fn NewProxyObject(
    aCx: *mut root::JSContext,
    aHandler: *const c_void,
    aPriv: HandleValue,
    proto: *mut root::JSObject,
    aClass: *const root::JSClass,
    aLazyProto: bool,
) -> *mut root::JSObject {
    let proto = if aLazyProto { None } else { to_object_or_none(proto) };
    new_proxy(aCx, aHandler, *aPriv.ptr, proto, aClass)
}

pub(crate) unsafe fn WrapperNew(
    aCx: *mut root::JSContext,
    aObj: HandleObject,
    aHandler: *const c_void,
    aClass: *const root::JSClass,
) -> *mut root::JSObject {
    let builtin = builtin_wrapper(Cx::from_raw(aCx), to_object(*aObj.ptr), aHandler);
    let new = || new_proxy(aCx, aHandler, ObjectValue(*aObj.ptr), None, aClass);
    builtin.map_or_else(new, from_object)
}

pub(crate) unsafe fn NewWindowProxy(
    aCx: *mut root::JSContext,
    aObj: HandleObject,
    aHandler: *const c_void,
) -> *mut root::JSObject {
    WrapperNew(aCx, aObj, aHandler, &WINDOW_PROXY)
}

pub(crate) unsafe fn GetWindowProxyClass() -> *const root::JSClass {
    &WINDOW_PROXY
}

pub(crate) unsafe fn SetWindowProxyClass(_: *mut root::JSContext, _: *const root::JSClass) {}

/// The proxy part of `obj`, if it is a proxy made by Rust.
unsafe fn part<'a>(obj: *mut root::JSObject) -> Option<&'a ProxyPart> {
    object_data(obj)?.proxy.as_ref()
}

unsafe fn proxy<'a>(obj: *mut root::JSObject) -> &'a ProxyPart {
    part(obj).expect("a proxy")
}

unsafe fn proxy_handler<'a>(obj: *mut root::JSObject) -> &'a ProxyHandler {
    &*proxy(obj).handler
}

pub(crate) unsafe fn GetProxyHandler(obj: *mut root::JSObject) -> *const c_void {
    proxy(obj).handler.cast()
}

pub(crate) unsafe fn GetProxyHandlerExtra(obj: *mut root::JSObject) -> *const c_void {
    proxy_handler(obj).extra
}

pub(crate) unsafe fn GetProxyHandlerFamily() -> *const c_void {
    FAMILY.as_ptr().cast_const().cast()
}

pub(crate) unsafe fn IsProxyHandlerFamily(obj: *mut root::JSObject) -> bool {
    part(obj).is_some_and(|p| (*p.handler).kind != Kind::Wrapper)
}

pub(crate) unsafe fn GetProxyPrivate(obj: *mut root::JSObject, dest: *mut JSVal) {
    *dest = proxy(obj).private.get();
}

pub(crate) unsafe fn SetProxyPrivate(obj: *mut root::JSObject, expando: *const JSVal) {
    proxy(obj).private.set(*expando);
}

pub(crate) unsafe fn GetProxyReservedSlot(obj: *mut root::JSObject, slot: u32, dest: *mut JSVal) {
    JS_GetReservedSlot(obj, slot, dest);
}

pub(crate) unsafe fn SetProxyReservedSlot(obj: *mut root::JSObject, slot: u32, val: *const JSVal) {
    JS_SetReservedSlot(obj, slot, val);
}

/// Tells SpiderMonkey's compiler which proxies keep added properties in an object of their own.
pub(crate) unsafe fn SetDOMProxyInformation(
    _: *const c_void,
    _: root::JS::DOMProxyShadowsCheck,
    _: *const c_void,
) {
}

pub(crate) unsafe fn IsWrapper(obj: *mut root::JSObject) -> bool {
    part(obj).is_some_and(|p| (*p.handler).kind == Kind::Wrapper)
}

pub(crate) unsafe fn IsWindowProxy(obj: *mut root::JSObject) -> bool {
    object_data(obj).is_some_and(|d| ptr::eq(d.clasp, &WINDOW_PROXY))
}

unsafe fn unwrap(mut obj: *mut root::JSObject, stop_at_window_proxy: bool) -> *mut root::JSObject {
    while !obj.is_null() && IsWrapper(obj) && !(stop_at_window_proxy && IsWindowProxy(obj)) {
        obj = proxy(obj).private.get().to_object_or_null();
    }
    obj
}

/// Whether one of the wrappers around an object hides it.
pub(crate) unsafe fn is_opaque(mut obj: *mut root::JSObject) -> bool {
    while !obj.is_null() && IsWrapper(obj) {
        if part(obj).is_some_and(|p| ptr::eq(p.handler, &raw const across::OPAQUE)) {
            return true;
        }
        obj = proxy(obj).private.get().to_object_or_null();
    }
    false
}

pub(crate) unsafe fn UncheckedUnwrapObject(
    obj: *mut root::JSObject,
    stopAtWindowProxy: bool,
) -> *mut root::JSObject {
    unwrap(obj, stopAtWindowProxy)
}

pub(crate) unsafe fn UnwrapObjectStatic(obj: *mut root::JSObject) -> *mut root::JSObject {
    unwrap(obj, false)
}

pub(crate) unsafe fn CheckedUnwrapStatic(obj: *mut root::JSObject) -> *mut root::JSObject {
    unwrap(obj, false)
}

pub(crate) unsafe fn UnwrapObjectDynamic(
    obj: *mut root::JSObject,
    _: *mut root::JSContext,
    stopAtWindowProxy: bool,
) -> *mut root::JSObject {
    unwrap(obj, stopAtWindowProxy)
}

pub(crate) unsafe fn JS_IsDeadWrapper(_: *mut root::JSObject) -> bool {
    false
}

/// The window proxy of `obj`, if `obj` is a window that has one.
unsafe fn window_proxy(obj: *mut root::JSObject) -> Option<Object> {
    let data = object_data(obj)?;
    if (*data.clasp).flags & root::JSCLASS_IS_GLOBAL == 0 {
        return None;
    }
    *data.realm.context().get().outer_global.get()
}

pub(crate) unsafe fn SetWindowProxy(
    cx: *mut root::JSContext,
    global: root::JS::Handle<*mut root::JSObject>,
    windowProxy: root::JS::Handle<*mut root::JSObject>,
) {
    let a = Cx::from_raw(cx).scope();
    let context = object_realm(*global.ptr).context();
    let proxy = to_object_or_none(*windowProxy.ptr);
    context.get().outer_global.update(a.mc, |_| proxy);
    if let Some(proxy) = proxy {
        context.get().global.define(a.mc, "globalThis", f::Property::hidden(proxy.into()));
    }
}

pub(crate) unsafe fn IsWindowSlow(obj: *mut root::JSObject) -> bool {
    window_proxy(obj).is_some()
}

pub(crate) unsafe fn ToWindowProxyIfWindowSlow(obj: *mut root::JSObject) -> *mut root::JSObject {
    window_proxy(obj).map_or(obj, from_object)
}

pub(crate) unsafe fn ToWindowIfWindowProxy(obj: *mut root::JSObject) -> *mut root::JSObject {
    if IsWindowProxy(obj) { proxy(obj).private.get().to_object_or_null() } else { obj }
}

/// Makes `origobj` be what `target` is: a window proxy goes on to the next window.
pub(crate) unsafe fn JS_TransplantObject(
    cx: *mut root::JSContext,
    origobj: HandleObject,
    target: HandleObject,
) -> *mut root::JSObject {
    let mc = Cx::from_raw(cx).scope().mc;
    let (old, new) = (to_object(*origobj.ptr), to_object(*target.ptr));
    if !f::ScopeLocal::ptr_eq(old, new) {
        debug_assert!(!old.is_hosting() && !new.is_hosting(), "its data cannot leave it");
        std::mem::swap(&mut old.get().borrow_mut(mc).kind, &mut new.get().borrow_mut(mc).kind);
        // It is of the next window's realm, on which the checks of its origin depend.
        old.swap_owner(new.get());
    }
    *origobj.ptr
}

pub(crate) unsafe fn SetPropertyIgnoringNamedGetter(
    cx: *mut root::JSContext,
    obj: HandleObject,
    id: HandleId,
    v: HandleValue,
    receiver: HandleValue,
    ownDesc: *const root::JS::Handle<root::JS::PropertyDescriptor>,
    result: *mut root::JS::ObjectOpResult,
) -> bool {
    let engine = Cx::from_raw(cx);
    let own = ownDesc.as_ref().map(|d| to_descriptor(&*d.ptr).complete());
    let key = to_key(engine.scope(), *id.ptr);
    let (v, receiver) = (to_value(*v.ptr), to_value(*receiver.ptr));
    let r = set_with(engine, to_object(*obj.ptr), key, v, receiver, own);
    let Some(refused) = engine.checked(r) else { return false };
    (*result).code_ = refused.map_or(0, |r| r as usize);
    true
}

/// ECMAScript's OrdinarySetWithOwnDescriptor. `None` is success, else why it was refused.
fn set_with(
    cx: &Cx,
    obj: Object,
    key: PropertyKey,
    v: Value,
    receiver: Value,
    own: Option<f::Property<'static>>,
) -> Result<Option<root::JSErrNum>, f::Error> {
    use root::JSErrNum as E;
    let a = cx.scope();
    let refused = |done: bool, why: E| if done { None } else { Some(why) };
    let own = match own {
        Some(p) => p,
        None => {
            if let Some(proto) = a.get_prototype_of(obj)? {
                let done = a.set_key(proto.into(), key.key(), v, receiver)?;
                return Ok(refused(done, E::JSMSG_READ_ONLY));
            }
            f::Property::data(Value::Undefined)
        }
    };
    match own.slot {
        f::Slot::Accessor { set: Some(set), .. } => {
            a.call(set.into(), receiver, &[v])?;
            Ok(None)
        }
        f::Slot::Accessor { set: None, .. } => Ok(Some(E::JSMSG_GETTER_ONLY)),
        f::Slot::Data(_) if !own.writable => Ok(Some(E::JSMSG_READ_ONLY)),
        f::Slot::Data(_) => {
            let Some(to) = receiver.as_object() else {
                return Ok(Some(E::JSMSG_SET_NON_OBJECT_RECEIVER));
            };
            match a.get_own_property(to, key.key())? {
                Some(f::Property { slot: f::Slot::Accessor { .. }, .. }) => {
                    Ok(Some(E::JSMSG_OVERWRITING_ACCESSOR))
                }
                Some(p) if !p.writable => Ok(Some(E::JSMSG_READ_ONLY)),
                Some(_) => {
                    let done = a.define_own_property(to, key.key(), f::Descriptor::value(v))?;
                    Ok(refused(done, E::JSMSG_CANT_REDEFINE_PROP))
                }
                None => {
                    let done = a.create_data_property(to, key.key(), v)?;
                    Ok(refused(done, E::JSMSG_CANT_DEFINE_PROP_OBJECT_NOT_EXTENSIBLE))
                }
            }
        }
    }
}

/// The internal methods of proxies, as far as they are the embedder's.
struct RustProxy;

/// A call of a trap: the runtime, the proxy and its handler.
struct Trap<'a> {
    cx: &'a Cx,
    raw: *mut root::JSContext,
    proxy: *mut root::JSObject,
    handler: &'a ProxyHandler,
    _held: j8::executor::RawFrame<'a>,
}

impl Trap<'_> {
    fn new(proxy: Object) -> Self {
        let cx = current();
        let proxy = from_object(proxy);
        Trap { cx, raw: cx.as_raw(), proxy, handler: unsafe { proxy_handler(proxy) }, _held: cx.raw() }
    }

    /// The object behind a proxy whose handler forwards what it does not define.
    fn target(&self) -> Option<Object> {
        if self.handler.kind == Kind::Base {
            return None;
        }
        to_object_or_none(unsafe { proxy(self.proxy) }.private.get().to_object_or_null())
    }

    fn done<T>(&self, ok: bool, v: T) -> Result<T, f::Error> {
        if ok { Ok(v) } else { Err(self.cx.failure()) }
    }

    fn id(&self, key: f::Key<'_, 'static>) -> root::jsid {
        match key {
            f::Key::Sym(s) => crate::sys::jsid::SymbolId(from_symbol(s)),
            f::Key::Str(s) => id_of(self.cx, s),
        }
    }

    fn missing(&self, trap: &str) -> f::Error {
        let message = &format!("proxy handler without {trap}");
        self.cx.scope().throw(f::ErrorKind::Type, message)
    }

    fn get_prototype_of(&self) -> Result<Option<Object>, f::Error> {
        let mut proto = ptr::null_mut();
        if let Some(trap) = self.handler.traps.getPrototype {
            let ok = unsafe { trap(self.raw, handle(&self.proxy), handle_mut(&mut proto)) };
            return self.done(ok, to_object_or_none(proto));
        }
        if let Some(trap) = self.handler.traps.getPrototypeIfOrdinary {
            let mut ordinary = false;
            let out = handle_mut(&mut proto);
            let ok = unsafe { trap(self.raw, handle(&self.proxy), &mut ordinary, out) };
            if !ok || ordinary {
                return self.done(ok, to_object_or_none(proto));
            }
        }
        match self.target() {
            Some(target) => self.cx.scope().get_prototype_of(target),
            None => Ok(to_object(self.proxy).get().proto()),
        }
    }

    fn get_own_property(
        &self,
        key: f::Key<'_, 'static>,
    ) -> Result<Option<f::Property<'static>>, f::Error> {
        let Some(trap) = self.handler.traps.getOwnPropertyDescriptor else {
            let target = self.target().ok_or_else(|| self.missing("getOwnPropertyDescriptor"))?;
            return self.cx.scope().get_own_property(target, key);
        };
        let id = self.id(key);
        let mut desc = root::JS::PropertyDescriptor::default();
        let mut none = true;
        let out = handle_mut(&mut desc);
        let ok = unsafe { trap(self.raw, handle(&self.proxy), handle(&id), out, &mut none) };
        self.done(ok, ())?;
        Ok((!none).then(|| unsafe { to_descriptor(&desc) }.complete()))
    }

    fn define_own_property(
        &self,
        key: f::Key<'_, 'static>,
        d: f::Descriptor<'static>,
    ) -> Result<bool, f::Error> {
        let Some(trap) = self.handler.traps.defineProperty else {
            let target = self.target().ok_or_else(|| self.missing("defineProperty"))?;
            return self.cx.scope().define_own_property(target, key, d);
        };
        let id = self.id(key);
        let mut desc = root::JS::PropertyDescriptor::default();
        set_descriptor(&mut desc, d);
        self.outcome(|result| unsafe {
            trap(self.raw, handle(&self.proxy), handle(&id), handle(&desc), result)
        })
    }

    fn outcome(
        &self,
        f: impl FnOnce(*mut root::JS::ObjectOpResult) -> bool,
    ) -> Result<bool, f::Error> {
        let mut result = root::JS::ObjectOpResult { code_: 0 };
        let ok = f(&mut result);
        self.done(ok, result.code_ == 0)
    }

    fn has(&self, key: f::Key<'_, 'static>) -> Result<bool, f::Error> {
        let mut found = false;
        if let Some(trap) = self.handler.traps.has {
            let id = self.id(key);
            let ok = unsafe { trap(self.raw, handle(&self.proxy), handle(&id), &mut found) };
            return self.done(ok, found);
        }
        if let Some(target) = self.target() {
            return self.cx.scope().has_key(target, key);
        }
        found = match self.handler.traps.hasOwn {
            Some(trap) => self.has_own(trap, self.id(key))?,
            None => self.get_own_property(key)?.is_some(),
        };
        if found { Ok(true) } else { self.prototype_has(key) }
    }

    fn has_own(&self, trap: HasOwn, id: root::jsid) -> Result<bool, f::Error> {
        let mut found = false;
        let ok = unsafe { trap(self.raw, handle(&self.proxy), handle(&id), &mut found) };
        self.done(ok, found)
    }

    fn prototype_has(&self, key: f::Key<'_, 'static>) -> Result<bool, f::Error> {
        match self.get_prototype_of()? {
            Some(proto) => self.cx.scope().has_key(proto, key),
            None => Ok(false),
        }
    }

    fn get(&self, key: f::Key<'_, 'static>, receiver: Value) -> Result<Value, f::Error> {
        if let Some(trap) = self.handler.traps.get {
            let id = self.id(key);
            let receiver = from_value(receiver);
            let mut v = UndefinedValue();
            let out = handle_mut(&mut v);
            let ok = unsafe { trap(self.raw, handle(&self.proxy), handle(&receiver), handle(&id), out) };
            return self.done(ok, to_value(v));
        }
        let a = self.cx.scope();
        if let Some(target) = self.target() {
            return a.get_key(target.into(), key, receiver);
        }
        match self.get_own_property(key)?.map(|p| p.slot) {
            Some(f::Slot::Data(v)) => Ok(v),
            Some(f::Slot::Accessor { get: Some(get), .. }) => a.call(get.into(), receiver, &[]),
            Some(f::Slot::Accessor { get: None, .. }) => Ok(Value::Undefined),
            None => match self.get_prototype_of()? {
                Some(proto) => a.get_key(proto.into(), key, receiver),
                None => Ok(Value::Undefined),
            },
        }
    }

    fn set(
        &self,
        key: f::Key<'_, 'static>,
        v: Value,
        receiver: Value,
    ) -> Result<bool, f::Error> {
        if let Some(trap) = self.handler.traps.set {
            let id = self.id(key);
            let (v, receiver) = (from_value(v), from_value(receiver));
            return self.outcome(|result| unsafe {
                trap(self.raw, handle(&self.proxy), handle(&id), handle(&v), handle(&receiver), result)
            });
        }
        if let Some(target) = self.target() {
            return self.cx.scope().set_key(target.into(), key, v, receiver);
        }
        let own = self.get_own_property(key)?;
        let key = to_key(self.cx.scope(), self.id(key));
        set_with(self.cx, to_object(self.proxy), key, v, receiver, own).map(|refused| refused.is_none())
    }

    fn own_keys(&self) -> Result<Vec<PropertyKey>, f::Error> {
        let Some(trap) = self.handler.traps.ownPropertyKeys else {
            let target = self.target().ok_or_else(|| self.missing("ownPropertyKeys"))?;
            return self.cx.scope().own_property_keys(target);
        };
        let mut ids: Vec<root::jsid> = Vec::new();
        let props = id_vector_handle(&mut ids);
        let ok = unsafe { trap(self.raw, handle(&self.proxy), props) };
        self.done(ok, ())?;
        Ok(ids.into_iter().map(|id| to_key(self.cx.scope(), id)).collect())
    }
}

/// The runtime's scope stays open for as long as the runtime lives, and the engine calls these in
/// no other, so its lifetimes can stand for each other.
pub(crate) fn key<'k>(key: f::Key<'k, '_>) -> f::Key<'k, 'static> {
    unsafe { std::mem::transmute(key) }
}

pub(crate) fn object(o: f::JsObject<'_>) -> Object {
    unsafe { f::gc_from_raw(o.as_ptr().cast()) }
}

pub(crate) fn value(v: f::Value<'_>) -> Value {
    unsafe { std::mem::transmute(v) }
}

impl f::Exotic for RustProxy {
    fn get_prototype_of<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
    ) -> Result<Option<f::JsObject<'scope>>, f::Error> {
        let r = Trap::new(object(o)).get_prototype_of()?;
        Ok(r.map(|p| unsafe { f::gc_from_raw(p.as_ptr().cast()) }))
    }

    fn set_prototype_of<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        proto: Option<f::JsObject<'scope>>,
    ) -> Result<bool, f::Error> {
        let t = Trap::new(object(o));
        let proto = proto.map(object);
        if let Some(trap) = t.handler.traps.setPrototype {
            let proto = from_object_or_none(proto);
            return t.outcome(|result| unsafe {
                trap(t.raw, handle(&t.proxy), handle(&proto), result)
            });
        }
        if let Some(target) = t.target() {
            return t.cx.scope().set_prototype_of(target, proto);
        }
        to_object(t.proxy).get().set_proto(t.cx.scope().mc, proto);
        Ok(true)
    }

    fn is_extensible<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
    ) -> Result<bool, f::Error> {
        let t = Trap::new(object(o));
        if let Some(trap) = t.handler.traps.isExtensible {
            let mut extensible = false;
            let ok = unsafe { trap(t.raw, handle(&t.proxy), &mut extensible) };
            return t.done(ok, extensible);
        }
        t.target().map_or(Ok(true), |target| t.cx.scope().is_extensible(target))
    }

    fn prevent_extensions<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
    ) -> Result<bool, f::Error> {
        let t = Trap::new(object(o));
        if let Some(trap) = t.handler.traps.preventExtensions {
            return t.outcome(|result| unsafe { trap(t.raw, handle(&t.proxy), result) });
        }
        t.target().map_or(Ok(false), |target| t.cx.scope().prevent_extensions(target))
    }

    /// The handlers of the DOM that have `get` look into the object with what scripts added first, then at the
    /// prototype, and only then for something with that name. Those that may be of another origin have `getPrototype`.
    fn front<'scope>(
        &self,
        o: f::JsObject<'scope>,
    ) -> Option<(f::JsObject<'scope>, Option<f::JsObject<'scope>>)> {
        let part = unsafe { proxy(from_object(object(o))) };
        let handler = unsafe { &*part.handler };
        let as_the_dom = handler.kind == Kind::Base
            && handler.traps.get.is_some()
            && handler.traps.getPrototype.is_none()
            && handler.traps.getPrototypeIfOrdinary.is_some();
        let private = part.private.get();
        // It lives as long as the proxy.
        let added = private.is_object().then(|| unsafe {
            f::gc_from_raw::<f::Object<'scope>>(to_object(private.to_object()).as_ptr().cast())
        });
        let known = as_the_dom && (added.is_some() || private.is_undefined());
        known.then(|| o.get().proto())?.map(|proto| (proto, added))
    }

    fn get_index<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        i: u32,
    ) -> Option<Result<f::Value<'scope>, f::Error>> {
        let (i, t) = (i32::try_from(i).ok()?, Trap::new(object(o)));
        let trap = t.handler.traps.get?;
        let (id, receiver) = (crate::sys::jsid::IntId(i), from_value(value(o.into())));
        let mut v = UndefinedValue();
        let ok = unsafe {
            trap(t.raw, handle(&t.proxy), handle(&receiver), handle(&id), handle_mut(&mut v))
        };
        let v = unsafe { std::mem::transmute::<Value, f::Value<'scope>>(to_value(v)) };
        Some(t.done(ok, v))
    }

    fn has_index<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        i: u32,
    ) -> Option<Result<bool, f::Error>> {
        let (i, t) = (i32::try_from(i).ok()?, Trap::new(object(o)));
        if t.handler.traps.has.is_some() || t.target().is_some() {
            return None;
        }
        let trap = t.handler.traps.hasOwn?;
        Some(match t.has_own(trap, crate::sys::jsid::IntId(i)) {
            Ok(false) => t.prototype_has(f::Key::Str(&i.to_string())),
            own => own,
        })
    }

    fn get_own_property<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        k: f::Key<'_, 'scope>,
    ) -> Result<Option<f::Property<'scope>>, f::Error> {
        let r = Trap::new(object(o)).get_own_property(key(k))?;
        Ok(unsafe { std::mem::transmute::<Option<f::Property<'static>>, Option<f::Property<'scope>>>(r) })
    }

    fn define_own_property<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        k: f::Key<'_, 'scope>,
        desc: f::Descriptor<'scope>,
    ) -> Result<bool, f::Error> {
        let desc = unsafe { std::mem::transmute::<f::Descriptor<'scope>, f::Descriptor<'static>>(desc) };
        Trap::new(object(o)).define_own_property(key(k), desc)
    }

    fn has<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        k: f::Key<'_, 'scope>,
    ) -> Result<bool, f::Error> {
        Trap::new(object(o)).has(key(k))
    }

    fn get<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        k: f::Key<'_, 'scope>,
        receiver: f::Value<'scope>,
    ) -> Result<f::Value<'scope>, f::Error> {
        let r = Trap::new(object(o)).get(key(k), value(receiver))?;
        Ok(unsafe { std::mem::transmute::<Value, f::Value<'scope>>(r) })
    }

    fn set<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        k: f::Key<'_, 'scope>,
        v: f::Value<'scope>,
        receiver: f::Value<'scope>,
    ) -> Result<bool, f::Error> {
        Trap::new(object(o)).set(key(k), value(v), value(receiver))
    }

    fn delete<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        k: f::Key<'_, 'scope>,
    ) -> Result<bool, f::Error> {
        let t = Trap::new(object(o));
        let Some(trap) = t.handler.traps.delete_ else {
            let target = t.target().ok_or_else(|| t.missing("delete"))?;
            return t.cx.scope().delete_property(target, key(k));
        };
        let id = t.id(key(k));
        t.outcome(|result| unsafe { trap(t.raw, handle(&t.proxy), handle(&id), result) })
    }

    fn own_keys<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
    ) -> Result<Vec<f::PropertyKey<'scope>>, f::Error> {
        let r = Trap::new(object(o)).own_keys()?;
        Ok(unsafe { std::mem::transmute::<Vec<PropertyKey>, Vec<f::PropertyKey<'scope>>>(r) })
    }
}

/// Objects whose class has hooks that define properties on demand.
pub(crate) struct ClassHooks;

impl f::Resolver for ClassHooks {
    fn resolve<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        k: f::Key<'_, 'scope>,
    ) -> Result<(), f::Error> {
        let cx = current();
        let _held = cx.raw();
        let obj = from_object(object(o));
        let Some(data) = (unsafe { object_data(obj) }) else { return Ok(()) };
        let Some(resolve) = (unsafe { data.ops() }).and_then(|ops| ops.resolve) else { return Ok(()) };
        let id = match key(k) {
            f::Key::Sym(s) => crate::sys::jsid::SymbolId(from_symbol(s)),
            f::Key::Str(s) => id_of(cx, s),
        };
        // The hook looks the property up itself when it defines it.
        let name = to_key(cx.scope(), id);
        if cx.resolving.borrow().iter().any(|(at, key)| ptr::eq(*at, data) && same_key(key, &name)) {
            return Ok(());
        }
        cx.resolving.borrow_mut().push((data, name));
        let other = !std::rc::Rc::ptr_eq(&cx.realm(), &data.realm);
        if other {
            cx.enter(data.realm.clone());
        }
        let mut resolved = false;
        let ok = unsafe { resolve(cx.as_raw(), handle(&obj), handle(&id), &mut resolved) };
        if other {
            cx.leave();
        }
        cx.resolving.borrow_mut().pop();
        if ok { Ok(()) } else { Err(cx.failure()) }
    }

    fn resolve_all<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
    ) -> Result<(), f::Error> {
        let cx = current();
        let _held = cx.raw();
        let object = object(o);
        let obj = from_object(object);
        let Some(ops) = (unsafe { object_data(obj).and_then(|d| d.ops()) }) else { return Ok(()) };
        if let Some(enumerate) = ops.newEnumerate {
            let mut ids: Vec<root::jsid> = Vec::new();
            let props = id_vector_handle(&mut ids);
            if !unsafe { enumerate(cx.as_raw(), handle(&obj), props, false) } {
                return Err(cx.failure());
            }
            for id in ids {
                let key = to_key(cx.scope(), id);
                cx.scope().get_own_property(object, key.key())?;
            }
        }
        if let Some(enumerate) = ops.enumerate {
            if !unsafe { enumerate(cx.as_raw(), handle(&obj)) } {
                return Err(cx.failure());
            }
        }
        Ok(())
    }
}

fn same_key(a: &PropertyKey, b: &PropertyKey) -> bool {
    match (a, b) {
        (PropertyKey::String(a), PropertyKey::String(b)) => **a == **b,
        (PropertyKey::Symbol(a), PropertyKey::Symbol(b)) => f::ScopeLocal::ptr_eq(*a, *b),
        _ => false,
    }
}
