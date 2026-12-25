/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Walls between compartments, and the wrappers that reach across them.
//!
//! A realm that the embedder asks for in a new compartment of an existing zone has walls: its
//! objects only reach other realms in wrappers, and the other way round. All other realms are in
//! one compartment. The engine marks each object with the realm it was made in, so which side of
//! a wall an object is on never depends on what scripts did to it.
//!
//! A transparent wrapper does everything in the realm of the object behind it, and wraps what goes
//! in and what comes out. An opaque one shows an empty object that ignores all changes.

use super::*;
use crate::sys::jsval::ObjectValue;

/// Whether the current realm and `obj` are on different sides of a wall.
#[inline]
pub(crate) fn is_foreign(cx: &Cx, obj: Object) -> bool {
    let owner = obj.get().owner();
    owner != cx.scope().mc.owner() && compartment(owner) != cx.compartment()
}

fn wrap_value(cx: &Cx, v: Value) -> Result<Value, f::Error> {
    v.as_object().map_or(Ok(v), |o| wrap_object(cx, o).map(Value::Object))
}

/// What the current realm uses for `obj`.
fn wrap_object(cx: &Cx, obj: Object) -> Result<Object, f::Error> {
    let raw = unsafe { ToWindowProxyIfWindowSlow(from_object(obj)) };
    if !is_foreign(cx, to_object(raw)) {
        return Ok(to_object(raw));
    }
    let _held = cx.raw();
    let mut found = unsafe { UncheckedUnwrapObject(raw, true) };
    let global = from_object(cx.realm().global());
    let hooks = unsafe { cx.options.wrap.get().as_ref() };
    if is_foreign(cx, to_object(found)) {
        if let Some(prepare) = hooks.and_then(|h| h.preWrap) {
            let (from, none) = (found, ptr::null_mut());
            let (scope, from) = (handle(&global), handle(&from));
            let out = handle_mut(&mut found);
            unsafe { prepare(cx.as_raw(), scope, handle(&none), from, handle(&raw), out) };
            if found.is_null() {
                return Err(cx.failure());
            }
        }
    }
    if !is_foreign(cx, to_object(found)) {
        return Ok(to_object(found));
    }

    // A wrapper lasts as long as what it is for, so that it stays the same object.
    let known = cx.realm().heap();
    if known.wrappers.get().is_null() {
        known.wrappers.set(unsafe { NewWeakMapObject(cx.as_raw()) });
    }
    let map = to_object(known.wrappers.get()).into();
    let key = to_object(found).into();
    let before = cx.call_builtin(Builtin::WeakMapGet, map, &[key]).ok_or_else(|| cx.failure())?;
    if let Some(wrapper) = before.as_object() {
        return Ok(wrapper);
    }
    let wrapper = match hooks.and_then(|h| h.wrap) {
        Some(wrap) => unsafe { wrap(cx.as_raw(), handle(&ptr::null_mut()), handle(&found)) },
        None => from_object(transparent(cx, to_object(found))),
    };
    let wrapper = to_object_or_none(wrapper).ok_or_else(|| cx.failure())?;
    let kept = cx.call_builtin(Builtin::WeakMapSet, map, &[key, wrapper.into()]);
    kept.map(|_| wrapper).ok_or_else(|| cx.failure())
}

pub(crate) unsafe fn JS_WrapObject(
    cx: *mut root::JSContext,
    objp: root::JS::MutableHandleObject,
) -> bool {
    let Some(obj) = to_object_or_none(*objp.ptr) else { return true };
    let cx = Cx::from_raw(cx);
    let r = wrap_object(cx, obj);
    cx.checked(r).map(|o| *objp.ptr = from_object(o)).is_some()
}

pub(crate) unsafe fn JS_WrapValue(
    cx: *mut root::JSContext,
    vp: root::JS::MutableHandle<JSVal>,
) -> bool {
    if !(*vp.ptr).is_object() {
        return true;
    }
    let cx = Cx::from_raw(cx);
    let r = wrap_object(cx, to_object((*vp.ptr).to_object()));
    cx.checked(r).map(|o| *vp.ptr = ObjectValue(from_object(o))).is_some()
}

pub(crate) unsafe fn JS_SetWrapObjectCallbacks(
    cx: *mut root::JSContext,
    callbacks: *const root::JSWrapObjectCallbacks,
) {
    Cx::from_raw(cx).options.wrap.set(callbacks);
}

/// Does `f` in the realm of `obj`. What it returns still belongs there; what it throws does not.
pub(crate) fn in_realm_of<T>(
    cx: &Cx,
    obj: Object,
    f: impl FnOnce(&Cx) -> Result<T, f::Error>,
) -> Result<T, f::Error> {
    cx.enter(unsafe { object_realm(from_object(obj)) });
    let r = f(cx);
    // Exceptions the engine has yet to make are made here, where they belong.
    let r = cx.checked(r);
    cx.leave();
    r.ok_or_else(|| {
        let mc = cx.scope().mc;
        let rethrown = mc.rethrown();
        let Some(exception) = mc.take_exception() else { return cx.failure() };
        match wrap_value(cx, exception) {
            Ok(v) if rethrown => mc.rethrow(v),
            Ok(v) => mc.raise(v),
            Err(e) => e,
        }
    })
}

/// A transparent wrapper in the current realm, whatever the embedder makes of such objects.
pub(crate) fn transparent(cx: &Cx, target: Object) -> Object {
    let a = cx.scope();
    let by = if !target.is_callable() {
        &Transparent { calls: f::Calls::No }
    } else if a.is_constructor(target.into()) {
        &Transparent { calls: f::Calls::Construct }
    } else {
        &Transparent { calls: f::Calls::Call }
    };
    unsafe { new_wrapper(cx, target, &TRANSPARENT, by) }
}

/// A wrapper for one of the handlers that are the engine's own.
pub(crate) unsafe fn builtin_wrapper(
    cx: &Cx,
    target: Object,
    handler: *const c_void,
) -> Option<Object> {
    if ptr::eq(handler, GetCrossCompartmentWrapper()) {
        Some(transparent(cx, target))
    } else if ptr::eq(handler, (&raw const root::js::OpaqueCrossCompartmentWrapper_singleton).cast()) {
        Some(new_wrapper(cx, target, &OPAQUE, &Opaque))
    } else {
        None
    }
}

static TRANSPARENT: ProxyHandler = ProxyHandler::wrapper();
pub(crate) static OPAQUE: ProxyHandler = ProxyHandler::wrapper();

pub(crate) unsafe fn GetCrossCompartmentWrapper() -> *const c_void {
    (&raw const TRANSPARENT).cast()
}

struct Transparent {
    calls: f::Calls,
}

/// An operation on a wrapper: the runtime and the object behind it.
struct Reach<'a> {
    cx: &'a Cx,
    target: Object,
    _held: j8::executor::RawFrame<'a>,
}

impl Reach<'_> {
    fn new(wrapper: f::JsObject<'_>) -> Self {
        let cx = current();
        Reach { cx, target: unsafe { wrapped(object(wrapper)) }, _held: cx.raw() }
    }

    fn there<T>(&self, f: impl FnOnce(&Cx, Object) -> Result<T, f::Error>) -> Result<T, f::Error> {
        in_realm_of(self.cx, self.target, |cx| f(cx, self.target))
    }

    fn back<'scope>(&self, v: Value) -> Result<f::Value<'scope>, f::Error> {
        wrap_value(self.cx, v).map(from_static)
    }
}

/// See `key`: the lifetimes can stand for each other.
fn from_static<'scope>(v: Value) -> f::Value<'scope> {
    unsafe { std::mem::transmute(v) }
}

fn wrap_all(cx: &Cx, args: &[f::Value<'_>]) -> Result<Vec<Value>, f::Error> {
    args.iter().map(|v| wrap_value(cx, value(*v))).collect()
}

fn wrap_accessor(
    cx: &Cx,
    accessor: Option<Option<Object>>,
) -> Result<Option<Option<Object>>, f::Error> {
    accessor.map(|o| o.map(|o| wrap_object(cx, o)).transpose()).transpose()
}

impl f::Exotic for Transparent {
    fn get_prototype_of<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
    ) -> Result<Option<f::JsObject<'scope>>, f::Error> {
        let r = Reach::new(o);
        let proto = r.there(|cx, target| cx.scope().get_prototype_of(target))?;
        let proto = proto.map(|p| wrap_object(r.cx, p)).transpose()?;
        Ok(proto.map(|p| unsafe { f::gc_from_raw(p.as_ptr().cast()) }))
    }

    fn set_prototype_of<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        proto: Option<f::JsObject<'scope>>,
    ) -> Result<bool, f::Error> {
        Reach::new(o).there(|cx, target| {
            let proto = proto.map(|p| wrap_object(cx, object(p))).transpose()?;
            cx.scope().set_prototype_of(target, proto)
        })
    }

    fn is_extensible<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
    ) -> Result<bool, f::Error> {
        Reach::new(o).there(|cx, target| cx.scope().is_extensible(target))
    }

    fn prevent_extensions<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
    ) -> Result<bool, f::Error> {
        Reach::new(o).there(|cx, target| cx.scope().prevent_extensions(target))
    }

    fn get_own_property<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        k: f::Key<'_, 'scope>,
    ) -> Result<Option<f::Property<'scope>>, f::Error> {
        let r = Reach::new(o);
        let found = r.there(|cx, target| cx.scope().get_own_property(target, key(k)))?;
        let Some(mut p) = found else { return Ok(None) };
        let accessor = |o: Option<Object>| o.map(|o| wrap_object(r.cx, o)).transpose();
        p.slot = match p.slot {
            f::Slot::Data(v) => f::Slot::Data(wrap_value(r.cx, v)?),
            f::Slot::Accessor { get, set } => {
                f::Slot::Accessor { get: accessor(get)?, set: accessor(set)? }
            }
        };
        Ok(Some(unsafe { std::mem::transmute::<f::Property<'static>, f::Property<'scope>>(p) }))
    }

    fn define_own_property<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        k: f::Key<'_, 'scope>,
        desc: f::Descriptor<'scope>,
    ) -> Result<bool, f::Error> {
        let mut desc =
            unsafe { std::mem::transmute::<f::Descriptor<'scope>, f::Descriptor<'static>>(desc) };
        Reach::new(o).there(|cx, target| {
            desc.value = desc.value.map(|v| wrap_value(cx, v)).transpose()?;
            desc.get = wrap_accessor(cx, desc.get)?;
            desc.set = wrap_accessor(cx, desc.set)?;
            cx.scope().define_own_property(target, key(k), desc)
        })
    }

    fn has<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        k: f::Key<'_, 'scope>,
    ) -> Result<bool, f::Error> {
        Reach::new(o).there(|cx, target| cx.scope().has_key(target, key(k)))
    }

    fn get<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        k: f::Key<'_, 'scope>,
        receiver: f::Value<'scope>,
    ) -> Result<f::Value<'scope>, f::Error> {
        let r = Reach::new(o);
        let v = r.there(|cx, target| {
            let receiver = wrap_value(cx, value(receiver))?;
            cx.scope().get_key(target.into(), key(k), receiver)
        })?;
        r.back(v)
    }

    fn set<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        k: f::Key<'_, 'scope>,
        v: f::Value<'scope>,
        receiver: f::Value<'scope>,
    ) -> Result<bool, f::Error> {
        Reach::new(o).there(|cx, target| {
            let (v, receiver) = (wrap_value(cx, value(v))?, wrap_value(cx, value(receiver))?);
            cx.scope().set_key(target.into(), key(k), v, receiver)
        })
    }

    fn delete<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        k: f::Key<'_, 'scope>,
    ) -> Result<bool, f::Error> {
        Reach::new(o).there(|cx, target| cx.scope().delete_property(target, key(k)))
    }

    fn own_keys<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
    ) -> Result<Vec<f::PropertyKey<'scope>>, f::Error> {
        let keys = Reach::new(o).there(|cx, target| cx.scope().own_property_keys(target))?;
        Ok(unsafe { std::mem::transmute::<Vec<PropertyKey>, Vec<f::PropertyKey<'scope>>>(keys) })
    }

    fn calls(&self) -> f::Calls {
        self.calls
    }

    fn call<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        this: f::Value<'scope>,
        args: &[f::Value<'scope>],
    ) -> Result<f::Value<'scope>, f::Error> {
        let r = Reach::new(o);
        let v = r.there(|cx, target| {
            let (this, args) = (wrap_value(cx, value(this))?, wrap_all(cx, args)?);
            cx.scope().call(target.into(), this, &args)
        })?;
        r.back(v)
    }

    fn construct<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        o: f::JsObject<'scope>,
        args: &[f::Value<'scope>],
        new_target: f::Value<'scope>,
    ) -> Result<f::Value<'scope>, f::Error> {
        let r = Reach::new(o);
        let v = r.there(|cx, target| {
            let (args, new_target) = (wrap_all(cx, args)?, wrap_value(cx, value(new_target))?);
            cx.scope().construct(target.into(), &args, new_target)
        })?;
        r.back(v)
    }

    fn is_array(&self, o: f::JsObject<'_>) -> bool {
        let r = Reach::new(o);
        // Only a revoked proxy makes this fail.
        r.cx.scope().is_array(r.target.into()).unwrap_or_else(|_| {
            r.cx.scope().mc.take_exception();
            false
        })
    }
}

struct Opaque;

impl f::Exotic for Opaque {
    fn get_prototype_of<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        _: f::JsObject<'scope>,
    ) -> Result<Option<f::JsObject<'scope>>, f::Error> {
        Ok(None)
    }

    fn set_prototype_of<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        _: f::JsObject<'scope>,
        _: Option<f::JsObject<'scope>>,
    ) -> Result<bool, f::Error> {
        Ok(true)
    }

    fn is_extensible<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        _: f::JsObject<'scope>,
    ) -> Result<bool, f::Error> {
        Ok(true)
    }

    fn prevent_extensions<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        _: f::JsObject<'scope>,
    ) -> Result<bool, f::Error> {
        Ok(false)
    }

    fn get_own_property<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        _: f::JsObject<'scope>,
        _: f::Key<'_, 'scope>,
    ) -> Result<Option<f::Property<'scope>>, f::Error> {
        Ok(None)
    }

    fn define_own_property<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        _: f::JsObject<'scope>,
        _: f::Key<'_, 'scope>,
        _: f::Descriptor<'scope>,
    ) -> Result<bool, f::Error> {
        Ok(true)
    }

    fn has<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        _: f::JsObject<'scope>,
        _: f::Key<'_, 'scope>,
    ) -> Result<bool, f::Error> {
        Ok(false)
    }

    fn get<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        _: f::JsObject<'scope>,
        _: f::Key<'_, 'scope>,
        _: f::Value<'scope>,
    ) -> Result<f::Value<'scope>, f::Error> {
        Ok(f::Value::Undefined)
    }

    fn set<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        _: f::JsObject<'scope>,
        _: f::Key<'_, 'scope>,
        _: f::Value<'scope>,
        _: f::Value<'scope>,
    ) -> Result<bool, f::Error> {
        Ok(true)
    }

    fn delete<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        _: f::JsObject<'scope>,
        _: f::Key<'_, 'scope>,
    ) -> Result<bool, f::Error> {
        Ok(true)
    }

    fn own_keys<'scope>(
        &self,
        _: &mut f::Scope<'scope, '_>,
        _: f::JsObject<'scope>,
    ) -> Result<Vec<f::PropertyKey<'scope>>, f::Error> {
        Ok(Vec::new())
    }
}
