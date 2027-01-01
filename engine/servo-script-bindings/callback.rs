/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Base classes to work with IDL callbacks.

use std::default::Default;
use std::ffi::CStr;
use std::rc::Rc;

use js::context::JSContext;
use js::jsapi::{GetNonCCWObjectGlobal, Heap, IsCallable, JSObject};
use js::jsval::{JSVal, NullValue, ObjectValue, UndefinedValue};
use js::rust::wrappers2::{EnterRealm, JS_WrapObject, LeaveRealm};
use js::rust::{HandleObject, MutableHandleValue, is_current_global, is_same_realm_non_global};

use crate::codegen::GenericBindings::WindowBinding::Window_Binding::WindowMethods;
use crate::error::{Error, Fallible};
use crate::interfaces::{DocumentHelpers, DomHelpers, GlobalScopeHelpers};
use crate::js::{JS_GetProperty, JS_IsExceptionPending};
use crate::permanent_root::PermanentRoot;
use crate::realms::enter_auto_realm;
use crate::reflector::DomObject;
use crate::root::Dom;
use crate::settings_stack::run_a_script_and_callback;
use crate::{DomTypes, cformat};

pub trait ThisReflector {
    fn jsobject(&self) -> *mut JSObject;
}

/// Try to obtain a Window object from a callback target.
/// This Window may be different than the callback's associated global if the
/// owner has been adopted into a different realm than it was created in.
/// As such, the default implementation should be used for any callback target
/// that cannot be adopted (i.e. is not a descendant of Node).
pub trait OwnerWindow<D: DomTypes> {
    fn owner_window(&self) -> Option<crate::root::DomRoot<D::Window>> {
        None
    }
}

impl<T: DomObject> ThisReflector for T {
    fn jsobject(&self) -> *mut JSObject {
        self.reflector().get_jsobject().get()
    }
}

impl ThisReflector for HandleObject<'_> {
    fn jsobject(&self) -> *mut JSObject {
        self.get()
    }
}

impl<D: DomTypes> OwnerWindow<D> for HandleObject<'_> {}

/// The exception handling used for a call.
#[derive(Clone, Copy, PartialEq)]
pub enum ExceptionHandling {
    /// Report any exception and don't throw it to the caller code.
    Report,
    /// Throw any exception to the caller code.
    Rethrow,
}

/// A WebIDL callback that is treated as a GC root.
pub struct RootedCallback<T>(Rc<(T, PermanentRoot)>);

impl<D: DomTypes, T: HasCallbackHolder<D = D>> RootedCallback<T> {
    /// Create a new [TracedCallback] value from this rooted callback.
    pub fn to_traced(&self) -> TracedCallback<T>
    where
        T: for<'a> From<&'a CallbackObject<D>>,
    {
        let mut duplicate = Rc::new(T::from(self.callback_holder()));
        // Note: callback cannot be moved after calling init.
        match Rc::get_mut(&mut duplicate) {
            Some(ref mut callback) => unsafe {
                callback
                    .callback_holder_mut()
                    .init_callback(self.callback())
            },
            None => unreachable!(),
        };
        TracedCallback(duplicate)
    }
}

impl<T> Clone for RootedCallback<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> std::ops::Deref for RootedCallback<T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        &self.0.0
    }
}

impl<T: js::conversions::ToJSValConvertible> js::conversions::ToJSValConvertible
    for RootedCallback<T>
{
    fn to_jsval(&self, cx: &mut JSContext, rval: MutableHandleValue<'_>) {
        self.0.0.to_jsval(cx, rval)
    }
}

#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
#[derive(JSTraceable, MallocSizeOf, PartialEq)]
/// A WebIDL callback value that can only be stored in locations that are
/// traced by the GC.
pub struct TracedCallback<T>(#[conditional_malloc_size_of] Rc<T>);

impl<T: crate::JSTraceable> js::gc::Rootable for TracedCallback<T> {}

impl<T> Clone for TracedCallback<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> std::ops::Deref for TracedCallback<T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[expect(unsafe_code)]
pub(crate) unsafe fn create_callback_rooted<D: DomTypes, T: HasCallbackHolder<D = D>>(
    cx: &JSContext,
    obj: T,
    callback: *mut JSObject,
) -> RootedCallback<T> {
    let mut ret = Rc::new((obj, PermanentRoot::default()));
    let (callback2, permanent_root) = Rc::get_mut(&mut ret).unwrap();
    unsafe {
        callback2.callback_holder_mut().init_callback(callback);
        permanent_root.init(cx, callback2.callback(), c"Callback::root");
    };
    RootedCallback(ret)
}

impl<T: CallbackContainer + HasCallbackHolder> TracedCallback<T> {
    pub fn root(&self, cx: &JSContext) -> RootedCallback<T> {
        // Safety: the callback pointer is valid at this point.
        unsafe { T::new(cx, self.callback()) }
    }
}

/// A common base class for representing IDL callback function and
/// callback interface types.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub struct CallbackObject<D: DomTypes> {
    /// The underlying `JSObject`.
    #[ignore_malloc_size_of = "measured by mozjs"]
    callback: Heap<*mut JSObject>,
    /// The ["callback context"], that is, the global to use as incumbent
    /// global when calling the callback.
    ///
    /// Looking at the WebIDL standard, it appears as though there would always
    /// be a value here, but [sometimes] callback functions are created by
    /// hand-waving without defining the value of the callback context, and
    /// without any JavaScript code on the stack to grab an incumbent global
    /// from.
    ///
    /// ["callback context"]: https://heycam.github.io/webidl/#dfn-callback-context
    /// [sometimes]: https://github.com/whatwg/html/issues/2248
    incumbent: Option<Dom<D::GlobalScope>>,
}

impl<D: DomTypes> CallbackObject<D> {
    fn new_from_existing(other: &CallbackObject<D>) -> Self {
        Self {
            callback: Heap::default(),
            incumbent: other.incumbent.clone(),
        }
    }

    fn new_with_exterior_root() -> Self {
        Self {
            callback: Heap::default(),
            incumbent: D::GlobalScope::incumbent().map(|i| Dom::from_ref(&*i)),
        }
    }

    pub fn get(&self) -> *mut JSObject {
        self.callback.get()
    }

    /// Sanderling: returns the stored incumbent global when it is guaranteed to match
    /// `GlobalScope::from_object(self.callback)`, letting event dispatch skip TLS realm
    /// lookups and per-listener `DomRoot` push/pop on the same-realm fast path.
    #[inline]
    pub fn same_realm_global<'a>(&'a self, cx: &JSContext) -> Option<&'a D::GlobalScope> {
        let incumbent = self.incumbent.as_deref()?;
        let callback_obj = self.callback.get();
        if callback_obj.is_null() {
            return None;
        }
        let incumbent_js = incumbent.reflector().get_jsobject().get();
        // Fast path: `cx` is already entered in `incumbent`'s realm (never an isolated world,
        // because `incumbent_js` is a `GlobalScope` reflector) and `callback_obj` lives in that
        // exact realm.
        if unsafe {
            is_current_global(cx, incumbent_js) && is_same_realm_non_global(cx, callback_obj)
        } {
            return Some(incumbent);
        }
        // Secondary fast path when `cx` is not yet entered in `incumbent`'s realm (e.g. events
        // fired from Rust tasks): compare `callback_obj`'s global directly against `incumbent_js`
        // so we still skip `get_object_class`, `root_from_object_static`, and `DomRoot` churn.
        if unsafe { GetNonCCWObjectGlobal(callback_obj) } == incumbent_js {
            return Some(incumbent);
        }
        None
    }

    #[expect(unsafe_code)]
    unsafe fn init_callback(&mut self, callback: *mut JSObject) {
        self.callback.set(callback);
    }
}

impl<D: DomTypes> PartialEq for CallbackObject<D> {
    fn eq(&self, other: &CallbackObject<D>) -> bool {
        self.callback.get() == other.callback.get()
    }
}

/// A type which can obtain a reference to a CallbackObject member.
pub trait HasCallbackHolder {
    type D: DomTypes;

    /// Returns the underlying `CallbackObject`.
    fn callback_holder(&self) -> &CallbackObject<Self::D>;
    /// Returns the underlying `CallbackObject`.
    fn callback_holder_mut(&mut self) -> &mut CallbackObject<Self::D>;

    /// Returns the underlying `JSObject`.
    fn callback(&self) -> *mut JSObject {
        self.callback_holder().get()
    }
}

/// A trait to be implemented by concrete IDL callback function and
/// callback interface types.
pub trait CallbackContainer {
    /// Create a new rooted CallbackContainer object for the given `JSObject`.
    ///
    /// # Safety
    /// `callback` must point to a valid, non-null JSObject.
    unsafe fn new(cx: &JSContext, callback: *mut JSObject) -> RootedCallback<Self>
    where
        Self: Sized;
}

/// A common base class for representing IDL callback function types.
#[derive(JSTraceable, MallocSizeOf, PartialEq)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub struct CallbackFunction<D: DomTypes> {
    object: CallbackObject<D>,
}

impl<'a, D: DomTypes> From<&'a CallbackObject<D>> for CallbackFunction<D> {
    fn from(object: &'a CallbackObject<D>) -> Self {
        Self {
            object: CallbackObject::new_from_existing(object),
        }
    }
}

impl<D: DomTypes> CallbackFunction<D> {
    /// Create a new `CallbackFunction` for this object, with rooting provided
    /// by the caller.
    pub(crate) fn new_with_exterior_root() -> Self {
        Self {
            object: CallbackObject::new_with_exterior_root(),
        }
    }
}

impl<D: DomTypes> HasCallbackHolder for CallbackFunction<D> {
    type D = D;
    /// Returns the underlying `CallbackObject`.
    fn callback_holder(&self) -> &CallbackObject<D> {
        &self.object
    }

    fn callback_holder_mut(&mut self) -> &mut CallbackObject<D> {
        &mut self.object
    }
}

/// A common base class for representing IDL callback interface types.
#[derive(JSTraceable, MallocSizeOf, PartialEq)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub struct CallbackInterface<D: DomTypes> {
    object: CallbackObject<D>,
}

impl<'a, D: DomTypes> From<&'a CallbackObject<D>> for CallbackInterface<D> {
    fn from(object: &'a CallbackObject<D>) -> Self {
        Self {
            object: CallbackObject::new_from_existing(object),
        }
    }
}

impl<D: DomTypes> HasCallbackHolder for CallbackInterface<D> {
    type D = D;
    /// Returns the underlying `CallbackObject`.
    fn callback_holder(&self) -> &CallbackObject<D> {
        &self.object
    }

    fn callback_holder_mut(&mut self) -> &mut CallbackObject<D> {
        &mut self.object
    }
}

impl<D: DomTypes> CallbackInterface<D> {
    /// Create a new CallbackInterface object with rooting provided by the caller.
    pub(crate) fn new_with_exterior_root() -> Self {
        Self {
            object: CallbackObject::new_with_exterior_root(),
        }
    }

    /// Returns the property with the given `name`, if it is a callable object,
    /// or an error otherwise.
    pub fn get_callable_property(&self, cx: &mut JSContext, name: &CStr) -> Fallible<JSVal> {
        rooted!(&in(cx) let mut callable = UndefinedValue());
        rooted!(&in(cx) let obj = self.callback_holder().get());
        unsafe {
            if !JS_GetProperty(cx, obj.handle(), name, callable.handle_mut()) {
                return Err(Error::JSFailed);
            }

            if !callable.is_object() || !IsCallable(callable.to_object()) {
                return Err(Error::Type(cformat!(
                    "The value of the {} property is not callable",
                    name.to_string_lossy()
                )));
            }
        }
        Ok(callable.get())
    }
}

/// Wraps the reflector for `p` into the realm of `cx`.
pub(crate) fn wrap_call_this_value<T: ThisReflector>(
    cx: &mut JSContext,
    p: &T,
    mut rval: MutableHandleValue,
) -> bool {
    let raw = p.jsobject();

    if raw.is_null() {
        rval.set(NullValue());
        return true;
    }

    // Sanderling: fast path when `cx` is not in an isolated world and `p` is already a
    // non-global object in `cx`'s current realm, avoiding rooting and `JS_WrapObject` even when
    // extensions have installed wrap callbacks on `cx`.
    if !crate::isolated_world::in_world(cx) && unsafe { is_same_realm_non_global(cx, raw) } {
        rval.set(ObjectValue(raw));
        return true;
    }

    rooted!(&in(cx) let mut obj = raw);

    unsafe {
        if !JS_WrapObject(cx, obj.handle_mut()) {
            return false;
        }
    }

    rval.set(ObjectValue(*obj));
    true
}

#[cold]
#[inline(never)]
fn report_pending_exception_cold<D: DomTypes>(cx: &mut JSContext, global: &D::GlobalScope) {
    let mut realm = enter_auto_realm::<D>(cx, global);
    let cx = &mut realm.current_realm();
    <D as DomHelpers<D>>::report_pending_exception(cx);
}

/// A function wrapper that performs whatever setup we need to safely make a call.
///
/// <https://webidl.spec.whatwg.org/#es-invoking-callback-functions>
pub(crate) fn call_setup<D: DomTypes, T: HasCallbackHolder<D = D>, R>(
    cx: &mut JSContext,
    callback: &T,
    owner_window: Option<&D::Window>,
    handling: ExceptionHandling,
    f: impl FnOnce(&mut JSContext) -> R,
) -> R {
    if let Some(window) = owner_window {
        window.Document().ensure_safe_to_run_script_or_layout();
    }

    let callback_obj = callback.callback();
    let incumbent = callback.callback_holder().incumbent.as_deref();

    // Sanderling: fast path when `cx` is already entered in the callback's and incumbent's
    // shared realm (99%+ of DOM callbacks). Skips `GlobalScope::from_object` (TLS realm lookup
    // + `DomRoot` GC rooting), `EnterRealm`/`LeaveRealm`, and `enter_auto_realm` when no
    // exception is pending.
    if let Some(incumbent_global) = incumbent &&
        unsafe {
            is_current_global(cx, incumbent_global.reflector().get_jsobject().get()) &&
                is_same_realm_non_global(cx, callback_obj)
        }
    {
        return run_a_script_and_callback::<D, R>(
            cx,
            incumbent_global,
            Some(incumbent_global),
            move |cx| {
                let result = f(cx);
                if handling == ExceptionHandling::Report && JS_IsExceptionPending(cx) {
                    report_pending_exception_cold::<D>(cx, incumbent_global);
                }
                result
            },
        );
    }

    // The global for reporting exceptions. This is the global object of the
    // (possibly wrapped) callback object.
    let global = unsafe { D::GlobalScope::from_object(callback_obj) };
    let global = &*global;

    // Step 8-9: Prepare to run script with relevant settings (and optional stored callback settings).
    run_a_script_and_callback::<D, R>(cx, global, incumbent, move |cx| {
        // Sanderling: check `callback_obj`'s own realm, not `global`'s reflector — an isolated
        // world callback shares the page's `GlobalScope` but lives in a separate realm.
        let same_realm = unsafe { is_same_realm_non_global(cx, callback_obj) };
        let old_realm = if same_realm {
            None
        } else {
            Some(unsafe { EnterRealm(cx, callback_obj) })
        };
        let result = f(cx);
        let has_pending_exception =
            handling == ExceptionHandling::Report && JS_IsExceptionPending(cx);
        if let Some(old_realm) = old_realm {
            unsafe {
                LeaveRealm(cx, old_realm);
            }
        }
        if has_pending_exception {
            report_pending_exception_cold::<D>(cx, global);
        }
        result
    }) // Step 14.2: Clean up after running script with relevant settings.
}
