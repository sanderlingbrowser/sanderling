/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::{ffi, ptr, slice};

use js::JS_CALLEE;
use js::context::{JSContext, RawJSContext};
use js::conversions::{
    ConversionResult, FromJSValConvertible, ToJSValConvertible, jsstr_to_string,
};
use js::error::throw_type_error;
use js::glue::{GetProxyReservedSlot, IsProxyHandlerFamily, IsWrapper};
use js::jsapi::{
    GetNonCCWObjectGlobal, Heap, IsWindowProxy, JS_DeprecatedStringHasLatin1Chars, JSObject,
};
use js::jsval::{JSVal, ObjectValue, StringValue, UndefinedValue};
use js::realm::AutoRealm;
use js::rust::wrappers2::{
    IsArrayObject, JS_GetLatin1StringCharsAndLength, JS_GetTwoByteStringCharsAndLength,
    JS_NewStringCopyN, JS_WrapValue, UnwrapObjectDynamic,
};
use js::rust::{
    DomObjectKind, HandleId, HandleObject, HandleValue, MutableHandleValue, ToString,
    get_dom_object_kind, get_object_class, maybe_wrap_object_value,
};
use keyboard_types::Modifiers;
use num_traits::Float;

use crate::JSTraceable;
use crate::codegen::GenericBindings::EventModifierInitBinding::EventModifierInit;
use crate::codegen::PrototypeList;
use crate::dom::UnrootedDom;
use crate::error::{Error, Fallible, throw_invalid_this};
use crate::inheritance::Castable;
use crate::js::JS_GetProperty;
use crate::num::Finite;
use crate::reflector::{DomObject, Reflector};
use crate::root::{Dom, DomRoot};
use crate::str::{ByteString, DOMString, USVString};
use crate::trace::RootedTraceableBox;
use crate::utils::{DOMClass, DOMJSClass};

/// A trait to check whether a given `JSObject` implements an IDL interface.
pub trait IDLInterface {
    /// Returns whether the given DOM class derives that interface.
    fn derives(_: &'static DOMClass) -> bool;

    /// The concrete type represented by this interface instance.
    const PROTO_ID: PrototypeList::ID;

    /// First prototype ID in the DFS-ordered range for this interface and its descendants.
    const PROTO_FIRST: u16 = 0;
    /// Last prototype ID in the DFS-ordered range for this interface and its descendants.
    const PROTO_LAST: u16 = u16::MAX;
}

/// A trait to mark an IDL interface as deriving from another one.
pub trait DerivedFrom<T: Castable>: Castable {}

// http://heycam.github.io/webidl/#es-USVString
impl ToJSValConvertible for USVString {
    fn to_jsval(&self, cx: &mut JSContext, rval: MutableHandleValue) {
        self.0.to_jsval(cx, rval);
    }
}

/// Behavior for stringification of `JSVal`s.
#[derive(Clone, PartialEq)]
pub enum StringificationBehavior {
    /// Convert `null` to the string `"null"`.
    Default,
    /// Convert `null` to the empty string.
    Empty,
}

// https://heycam.github.io/webidl/#es-DOMString
impl FromJSValConvertible for DOMString {
    type Config = StringificationBehavior;

    #[inline]
    fn from_jsval(
        cx: &mut JSContext,
        value: HandleValue,
        null_behavior: StringificationBehavior,
    ) -> Result<ConversionResult<DOMString>, ()> {
        // Sanderling: fast path when `value` is already a JS string (99.9% of calls),
        // skipping `null_behavior` / `is_null()` check, `rooted!`, and `ToString`.
        let raw = value.get();
        if raw.is_string() {
            return match unsafe { DOMString::from_raw_js_string(cx, raw.to_string()) } {
                Ok(domstring) => Ok(ConversionResult::Success(domstring)),
                Err(_) => Err(()),
            };
        }
        if null_behavior == StringificationBehavior::Empty && raw.is_null() {
            Ok(ConversionResult::Success(DOMString::new()))
        } else {
            match DOMString::from_js_string(cx, value) {
                Ok(domstring) => Ok(ConversionResult::Success(domstring)),
                Err(_) => Err(()),
            }
        }
    }
}

// http://heycam.github.io/webidl/#es-USVString
impl FromJSValConvertible for USVString {
    type Config = ();

    #[inline]
    fn from_jsval(
        cx: &mut JSContext,
        value: HandleValue,
        _: (),
    ) -> Result<ConversionResult<USVString>, ()> {
        let raw = value.get();
        let jsstr = if raw.is_string() {
            ptr::NonNull::new(raw.to_string())
        } else {
            ptr::NonNull::new(unsafe { ToString(cx, value) })
        };
        let Some(jsstr) = jsstr else {
            debug!("ToString failed");
            return Err(());
        };

        // FIXME(ajeffrey): Convert directly from DOMString to USVString
        Ok(ConversionResult::Success(USVString(unsafe {
            jsstr_to_string(cx, jsstr)
        })))
    }
}

// http://heycam.github.io/webidl/#es-ByteString
impl ToJSValConvertible for ByteString {
    fn to_jsval(&self, cx: &mut JSContext, mut rval: MutableHandleValue) {
        let jsstr = unsafe {
            JS_NewStringCopyN(
                cx,
                self.as_ptr() as *const libc::c_char,
                self.len() as libc::size_t,
            )
        };
        if jsstr.is_null() {
            panic!("JS_NewStringCopyN failed");
        }
        unsafe { rval.set(StringValue(&*jsstr)) };
    }
}

// http://heycam.github.io/webidl/#es-ByteString
impl FromJSValConvertible for ByteString {
    type Config = ();

    fn from_jsval(
        cx: &mut JSContext,
        value: HandleValue,
        _option: (),
    ) -> Result<ConversionResult<ByteString>, ()> {
        unsafe {
            let string = ToString(cx, value);
            if string.is_null() {
                debug!("ToString failed");
                return Err(());
            }

            let latin1 = JS_DeprecatedStringHasLatin1Chars(string);
            if latin1 {
                let mut length = 0;
                let chars = JS_GetLatin1StringCharsAndLength(cx, string, &mut length);
                assert!(!chars.is_null());

                let char_slice = slice::from_raw_parts(chars as *mut u8, length);
                return Ok(ConversionResult::Success(ByteString::new(
                    char_slice.to_vec(),
                )));
            }

            let mut length = 0;
            let chars = JS_GetTwoByteStringCharsAndLength(cx, string, &mut length);
            let char_vec = slice::from_raw_parts(chars, length);

            if char_vec.iter().any(|&c| c > 0xFF) {
                throw_type_error(cx, c"Invalid ByteString");
                Err(())
            } else {
                Ok(ConversionResult::Success(ByteString::new(
                    char_vec.iter().map(|&c| c as u8).collect(),
                )))
            }
        }
    }
}

impl<T> ToJSValConvertible for Reflector<T> {
    #[inline]
    fn to_jsval(&self, cx: &mut JSContext, mut rval: MutableHandleValue) {
        let obj = self.get_jsobject().get();
        assert!(!obj.is_null());
        rval.set(ObjectValue(obj));
        // Sanderling: `rval` is known to be an object; call `maybe_wrap_object_value` directly.
        unsafe { maybe_wrap_object_value(cx, rval) };
    }
}

impl<T: DomObject + IDLInterface> FromJSValConvertible for DomRoot<T> {
    type Config = ();

    #[inline]
    fn from_jsval(
        cx: &mut JSContext,
        value: HandleValue,
        _config: Self::Config,
    ) -> Result<ConversionResult<DomRoot<T>>, ()> {
        Ok(match root_from_handlevalue(cx, value) {
            Ok(result) => ConversionResult::Success(result),
            Err(()) => ConversionResult::Failure(c"value is not an object".into()),
        })
    }
}

impl<T: DomObject> ToJSValConvertible for DomRoot<T> {
    #[inline]
    fn to_jsval(&self, cx: &mut JSContext, rval: MutableHandleValue) {
        self.reflector().to_jsval(cx, rval);
    }
}

impl<T: DomObject> ToJSValConvertible for Dom<T> {
    #[inline]
    fn to_jsval(&self, cx: &mut JSContext, rval: MutableHandleValue) {
        // Sanderling: `Reflector::to_jsval` writes `ObjectValue(obj)` into the already-rooted
        // `rval` before calling `maybe_wrap_object_value`, keeping the DOM object rooted
        // without pushing/popping a temporary `DomRoot` on `STACK_ROOTS`.
        self.reflector().to_jsval(cx, rval);
    }
}

impl<T: DomObject> ToJSValConvertible for UnrootedDom<'_, T> {
    #[inline]
    fn to_jsval(&self, cx: &mut JSContext, rval: MutableHandleValue) {
        self.reflector().to_jsval(cx, rval);
    }
}

/// Sanderling: fused lookup of a DOM object's `DOMClass` and private pointer in a single
/// engine `AnyShell` / `ClassObject` query.
///
/// # Safety
/// `obj` must point to a valid, non-null JS object.
#[inline]
#[allow(clippy::result_unit_err)]
pub unsafe fn get_dom_class_and_private(
    obj: *mut JSObject,
) -> Result<(&'static DOMClass, *const libc::c_void), ()> {
    unsafe {
        match get_dom_object_kind(obj) {
            DomObjectKind::Plain { clasp, private } => {
                trace!("plain old dom object");
                let domjsclass = clasp as *const DOMJSClass;
                Ok((&(*domjsclass).dom_class, private))
            },
            DomObjectKind::Proxy { extra, private } => {
                trace!("proxy dom object");
                if extra.is_null() {
                    return Err(());
                }
                Ok((&*(extra as *const DOMClass), private))
            },
            DomObjectKind::Wrapper | DomObjectKind::Other => {
                trace!("not a dom object");
                Err(())
            },
        }
    }
}

/// Get the `DOMClass` from `obj`, or `Err(())` if `obj` is not a DOM object.
///
/// # Safety
/// obj must point to a valid, non-null JS object.
#[inline]
#[allow(clippy::result_unit_err)]
pub unsafe fn get_dom_class(obj: *mut JSObject) -> Result<&'static DOMClass, ()> {
    unsafe { get_dom_class_and_private(obj).map(|(dom_class, _)| dom_class) }
}

/// Returns whether `obj` is a DOM object implemented as a proxy.
///
/// # Safety
/// obj must point to a valid, non-null JS object.
pub unsafe fn is_dom_proxy(obj: *mut JSObject) -> bool {
    unsafe {
        let clasp = get_object_class(obj);
        ((*clasp).flags & js::JSCLASS_IS_PROXY) != 0 && IsProxyHandlerFamily(obj)
    }
}

/// The index of the slot wherein a pointer to the reflected DOM object is
/// stored for non-proxy bindings.
// We use slot 0 for holding the raw object.  This is safe for both
// globals and non-globals.
pub const DOM_OBJECT_SLOT: u32 = 0;

/// Get the private pointer of a DOM object from a given reflector.
///
/// # Safety
/// obj must point to a valid non-null JS object.
#[inline]
pub unsafe fn private_from_object(obj: *mut JSObject) -> *const libc::c_void {
    unsafe {
        match get_dom_object_kind(obj) {
            DomObjectKind::Plain { private, .. } | DomObjectKind::Proxy { private, .. } => private,
            DomObjectKind::Wrapper | DomObjectKind::Other => {
                debug_assert!(is_dom_proxy(obj));
                ptr::null()
            },
        }
    }
}

pub enum PrototypeCheck {
    Derive(fn(&'static DOMClass) -> bool),
    Depth { depth: usize, proto_id: u16 },
}

#[cold]
#[inline(never)]
unsafe fn unwrap_wrapper_dom_class_and_private(
    cx: &mut JSContext,
    obj: *mut JSObject,
) -> Result<(&'static DOMClass, *const libc::c_void), ()> {
    unsafe {
        trace!("found wrapper");
        let unwrapped = UnwrapObjectDynamic(obj, cx, /* stopAtWindowProxy = */ false);
        if unwrapped.is_null() {
            trace!("unwrapping security wrapper failed");
            Err(())
        } else {
            assert!(!IsWrapper(unwrapped));
            trace!("unwrapped successfully");
            get_dom_class_and_private(unwrapped)
        }
    }
}

/// Get a `*const libc::c_void` for the given DOM object, unwrapping any
/// wrapper around it first, and checking if the object is of the correct type.
///
/// Returns Err(()) if `obj` is an opaque security wrapper or if the object is
/// not an object for a DOM object of the given type (as defined by the
/// proto_id and proto_depth).
///
/// # Safety
/// obj must point to a valid, non-null JS object.
/// cx must point to a valid, non-null JS context.
#[inline]
#[allow(clippy::result_unit_err)]
pub unsafe fn private_from_proto_check(
    cx: &mut JSContext,
    obj: *mut JSObject,
    proto_check: PrototypeCheck,
) -> Result<*const libc::c_void, ()> {
    // Sanderling: fused single engine query fetches DOMClass, private pointer, and wrapper status.
    let (dom_class, private) = unsafe {
        match get_dom_object_kind(obj) {
            DomObjectKind::Plain { clasp, private } => {
                (&(*(clasp as *const DOMJSClass)).dom_class, private)
            },
            DomObjectKind::Proxy { extra, private } => {
                if extra.is_null() {
                    return Err(());
                }
                (&*(extra as *const DOMClass), private)
            },
            DomObjectKind::Wrapper => unwrap_wrapper_dom_class_and_private(cx, obj)?,
            DomObjectKind::Other => {
                trace!("not a dom wrapper");
                return Err(());
            },
        }
    };

    let prototype_matches = match proto_check {
        PrototypeCheck::Derive(f) => (f)(dom_class),
        PrototypeCheck::Depth { depth, proto_id } => {
            dom_class.interface_chain[depth] as u16 == proto_id
        },
    };

    if prototype_matches {
        trace!("good prototype");
        Ok(private)
    } else {
        trace!("bad prototype");
        Err(())
    }
}

#[cold]
#[inline(never)]
fn throw_invalid_this_cold(cx: &mut JSContext, proto_id: u16) {
    throw_invalid_this(cx, proto_id);
}

#[cold]
#[inline(never)]
unsafe fn fast_this_from_vp_or_throw_slow<T>(
    cx: &mut JSContext,
    vp: *mut JSVal,
    thisv: JSVal,
    depth: usize,
    proto_id: u16,
) -> Option<*const T> {
    if !thisv.is_null_or_undefined() {
        throw_invalid_this(cx, proto_id);
        return None;
    }
    let obj = unsafe {
        GetNonCCWObjectGlobal(JS_CALLEE(cx.raw_cx_no_gc(), vp).to_object_or_null())
    };
    if obj.is_null() {
        throw_invalid_this(cx, proto_id);
        return None;
    }
    match unsafe { private_from_proto_check(cx, obj, PrototypeCheck::Depth { depth, proto_id }) } {
        Ok(ptr) => Some(ptr as *const T),
        Err(()) => {
            throw_invalid_this(cx, proto_id);
            None
        },
    }
}

/// Sanderling: fast-path `this` unwrapping for normal (non-cross-origin, non-lenient-this)
/// DOM getters, setters, and methods whose `this` is already rooted in `vp[1]` via `cx.frames`.
///
/// # Safety
/// `vp` must point to a valid call frame `[callee, this, ...]` rooted in `cx.frames`.
#[inline]
pub unsafe fn fast_this_from_vp_or_throw<T>(
    cx: &mut JSContext,
    vp: *mut JSVal,
    depth: usize,
    proto_id: u16,
) -> Option<*const T> {
    let thisv = unsafe { *vp.add(1) };
    if thisv.is_object() {
        if let Ok(ptr) = unsafe {
            private_from_proto_check(
                cx,
                thisv.to_object(),
                PrototypeCheck::Depth { depth, proto_id },
            )
        } {
            return Some(ptr as *const T);
        }
        throw_invalid_this_cold(cx, proto_id);
        return None;
    }
    unsafe { fast_this_from_vp_or_throw_slow(cx, vp, thisv, depth, proto_id) }
}

/// Sanderling: isolated-world realm-restoration check for direct-native DOM methods.
/// Mirrors `crate::isolated_world::call_method` when wrap callbacks are installed on `cx`.
///
/// # Safety
/// `vp` must point to a valid call frame `[callee, this, arg0..arg_{argc-1}]`.
#[inline]
pub unsafe fn maybe_call_method_in_world(
    cx: &mut JSContext,
    argc: libc::c_uint,
    vp: *mut JSVal,
    method: unsafe extern "C" fn(*mut RawJSContext, libc::c_uint, *mut JSVal) -> bool,
) -> Option<bool> {
    if !crate::isolated_world::callbacks_installed() {
        return None;
    }
    let world = crate::isolated_world::world_left_by_call(cx)?;
    Some(unsafe { call_method_in_world_slow(cx, world.as_ptr(), argc, vp, method) })
}

#[cold]
#[inline(never)]
unsafe fn call_method_in_world_slow(
    cx: &mut JSContext,
    global: *mut JSObject,
    argc: libc::c_uint,
    vp: *mut JSVal,
    method: unsafe extern "C" fn(*mut RawJSContext, libc::c_uint, *mut JSVal) -> bool,
) -> bool {
    let values = unsafe { slice::from_raw_parts(vp, argc as usize + 2) };
    rooted!(&in(cx) let world = global);
    rooted!(&in(cx) let mut values = values.to_vec());
    {
        let mut realm = AutoRealm::new_from_handle(cx, world.handle());
        for index in 0..values.len() {
            if !unsafe { JS_WrapValue(&mut realm, values.handle_mut_at(index)) } {
                return false;
            }
        }
        let inner_vp = unsafe { (*values.as_ptr()).as_mut_ptr() };
        if !unsafe { method(realm.raw_cx(), argc, inner_vp) } {
            return false;
        }
    }
    unsafe {
        *vp = values[0];
        JS_WrapValue(cx, MutableHandleValue::from_marked_location(vp))
    }
}

/// Get a `*const T` for a DOM object accessible from a `JSObject`.
///
/// # Safety
/// obj must point to a valid, non-null JS object.
/// cx must point to a valid, non-null JS context.
#[inline]
#[allow(clippy::result_unit_err)]
pub unsafe fn native_from_object<T>(cx: &mut JSContext, obj: *mut JSObject) -> Result<*const T, ()>
where
    T: DomObject + IDLInterface,
{
    unsafe {
        private_from_proto_check(cx, obj, PrototypeCheck::Derive(T::derives))
            .map(|ptr| ptr as *const T)
    }
}

/// Get a `DomRoot<T>` for the given DOM object, unwrapping any wrapper
/// around it first, and checking if the object is of the correct type.
///
/// Returns Err(()) if `obj` is an opaque security wrapper or if the object is
/// not a reflector for a DOM object of the given type (as defined by the
/// proto_id and proto_depth).
///
/// # Safety
/// obj must point to a valid, non-null JS object.
/// cx must point to a valid, non-null JS context.
#[inline]
#[allow(clippy::result_unit_err)]
pub unsafe fn root_from_object<T>(cx: &mut JSContext, obj: *mut JSObject) -> Result<DomRoot<T>, ()>
where
    T: DomObject + IDLInterface,
{
    unsafe { native_from_object(cx, obj).map(|ptr| DomRoot::from_ref(&*ptr)) }
}

/// Get a `DomRoot<T>` for a DOM object accessible from a `HandleValue`.
/// Caller is responsible for throwing a JS exception if needed in case of error.
///
/// # Safety
/// cx must point to a valid, non-null JS context.
#[inline]
#[allow(clippy::result_unit_err)]
pub fn root_from_handlevalue<T>(cx: &mut JSContext, v: HandleValue) -> Result<DomRoot<T>, ()>
where
    T: DomObject + IDLInterface,
{
    if !v.get().is_object() {
        return Err(());
    }
    #[expect(unsafe_code)]
    unsafe {
        root_from_object(cx, v.get().to_object())
    }
}

/// Convert `id` to a `DOMString`. Returns `None` if `id` is not a string or
/// integer.
///
/// Handling of invalid UTF-16 in strings depends on the relevant option.
pub fn jsid_to_string(cx: &js::context::JSContext, id: HandleId) -> Option<DOMString> {
    let id_raw = *id;
    if id_raw.is_string() {
        let jsstr = id_raw.to_string();
        return Some(unsafe {
            // Safe as `to_string` should always point to a valid JSString.
            DOMString::from_raw_js_string(cx, jsstr).expect(
                "Should always be able to convert a property id that is a string to a DOMString",
            )
        });
    }

    if id_raw.is_int() {
        return Some(id_raw.to_int().to_string().into());
    }

    None
}

impl<T: Float + ToJSValConvertible> ToJSValConvertible for Finite<T> {
    #[inline]
    fn to_jsval(&self, cx: &mut JSContext, rval: MutableHandleValue) {
        let value = **self;
        value.to_jsval(cx, rval);
    }
}

impl<T: Float + FromJSValConvertible<Config = ()>> FromJSValConvertible for Finite<T> {
    type Config = ();

    fn from_jsval(
        cx: &mut JSContext,
        value: HandleValue,
        option: (),
    ) -> Result<ConversionResult<Finite<T>>, ()> {
        let result = match FromJSValConvertible::from_jsval(cx, value, option)? {
            ConversionResult::Success(v) => v,
            ConversionResult::Failure(error) => {
                // FIXME(emilio): Why throwing instead of propagating the error?
                throw_type_error(cx, &error);
                return Err(());
            },
        };
        match Finite::new(result) {
            Some(v) => Ok(ConversionResult::Success(v)),
            None => {
                throw_type_error(cx, c"this argument is not a finite floating-point value");
                Err(())
            },
        }
    }
}

/// Get a `*const libc::c_void` for the given DOM object, unless it is a DOM
/// wrapper, and checking if the object is of the correct type.
///
/// Returns Err(()) if `obj` is a wrapper or if the object is not an object
/// for a DOM object of the given type (as defined by the proto_id and proto_depth).
#[inline]
#[allow(clippy::result_unit_err)]
unsafe fn private_from_proto_check_static(
    obj: *mut JSObject,
    proto_check: fn(&'static DOMClass) -> bool,
) -> Result<*const libc::c_void, ()> {
    unsafe {
        let (dom_class, private) = get_dom_class_and_private(obj)?;
        if proto_check(dom_class) {
            trace!("good prototype");
            Ok(private)
        } else {
            trace!("bad prototype");
            Err(())
        }
    }
}

/// Get a `*const T` for a DOM object accessible from a `JSObject`, where the DOM object
/// is guaranteed not to be a wrapper.
///
/// # Safety
/// `obj` must point to a valid, non-null JSObject.
#[inline]
#[allow(clippy::result_unit_err)]
pub unsafe fn native_from_object_static<T>(obj: *mut JSObject) -> Result<*const T, ()>
where
    T: DomObject + IDLInterface,
{
    unsafe { private_from_proto_check_static(obj, T::derives).map(|ptr| ptr as *const T) }
}

/// Get a `*const T` for a DOM object accessible from a `HandleValue`.
/// Caller is responsible for throwing a JS exception if needed in case of error.
///
/// # Safety
/// `cx` must point to a valid, non-null JSContext.
#[inline]
#[allow(clippy::result_unit_err)]
pub fn native_from_handlevalue<T>(cx: &mut JSContext, v: HandleValue) -> Result<*const T, ()>
where
    T: DomObject + IDLInterface,
{
    if !v.get().is_object() {
        return Err(());
    }

    #[expect(unsafe_code)]
    unsafe {
        native_from_object(cx, v.get().to_object())
    }
}

impl<T: ToJSValConvertible + JSTraceable> ToJSValConvertible for RootedTraceableBox<T> {
    #[inline]
    fn to_jsval(&self, cx: &mut JSContext, rval: MutableHandleValue) {
        let value = &**self;
        value.to_jsval(cx, rval);
    }
}

impl<T> FromJSValConvertible for RootedTraceableBox<Heap<T>>
where
    T: FromJSValConvertible + js::rust::GCMethods + Copy,
    Heap<T>: JSTraceable + Default,
{
    type Config = T::Config;

    fn from_jsval(
        cx: &mut JSContext,
        value: HandleValue,
        config: Self::Config,
    ) -> Result<ConversionResult<Self>, ()> {
        T::from_jsval(cx, value, config).map(|result| match result {
            ConversionResult::Success(inner) => {
                ConversionResult::Success(RootedTraceableBox::from_box(Heap::boxed(inner)))
            },
            ConversionResult::Failure(msg) => ConversionResult::Failure(msg),
        })
    }
}

/// Returns whether `value` is an array-like object (Array, FileList,
/// HTMLCollection, HTMLFormControlsCollection, HTMLOptionsCollection,
/// NodeList, DOMTokenList).
pub fn is_array_like<D: crate::DomTypes>(cx: &mut JSContext, value: HandleValue) -> bool {
    let mut is_array = false;
    assert!(unsafe { IsArrayObject(cx, value, &mut is_array) });
    if is_array {
        return true;
    }

    let object: *mut JSObject = match FromJSValConvertible::from_jsval(cx, value, ()).unwrap() {
        ConversionResult::Success(object) => object,
        _ => return false,
    };

    // Sanderling: resolve `DOMClass` once without creating 6 temporary `DomRoot`s.
    let dom_class = unsafe {
        match get_dom_object_kind(object) {
            DomObjectKind::Plain { clasp, .. } => &(*(clasp as *const DOMJSClass)).dom_class,
            DomObjectKind::Proxy { extra, .. } if !extra.is_null() => &*(extra as *const DOMClass),
            DomObjectKind::Wrapper => match unwrap_wrapper_dom_class_and_private(cx, object) {
                Ok((dom_class, _)) => dom_class,
                Err(()) => return false,
            },
            _ => return false,
        }
    };

    // TODO: HTMLAllCollection
    <D::DOMTokenList as IDLInterface>::derives(dom_class) ||
        <D::FileList as IDLInterface>::derives(dom_class) ||
        <D::HTMLCollection as IDLInterface>::derives(dom_class) ||
        <D::HTMLFormControlsCollection as IDLInterface>::derives(dom_class) ||
        <D::HTMLOptionsCollection as IDLInterface>::derives(dom_class) ||
        <D::NodeList as IDLInterface>::derives(dom_class)
}

/// Get a `DomRoot<T>` for a WindowProxy accessible from a `HandleValue`.
/// Caller is responsible for throwing a JS exception if needed in case of error.
pub(crate) unsafe fn windowproxy_from_handlevalue<D: crate::DomTypes>(
    v: HandleValue,
) -> Result<DomRoot<D::WindowProxy>, ()> {
    if !v.get().is_object() {
        return Err(());
    }
    let object = v.get().to_object();
    unsafe {
        if !IsWindowProxy(object) {
            return Err(());
        }
        let mut value = UndefinedValue();
        GetProxyReservedSlot(object, 0, &mut value);
        let ptr = value.to_private() as *const D::WindowProxy;
        Ok(DomRoot::from_ref(&*ptr))
    }
}

#[allow(deprecated)]
impl<D: crate::DomTypes> EventModifierInit<D> {
    pub fn modifiers(&self) -> Modifiers {
        let mut modifiers = Modifiers::empty();
        if self.altKey {
            modifiers.insert(Modifiers::ALT);
        }
        if self.ctrlKey {
            modifiers.insert(Modifiers::CONTROL);
        }
        if self.shiftKey {
            modifiers.insert(Modifiers::SHIFT);
        }
        if self.metaKey {
            modifiers.insert(Modifiers::META);
        }
        if self.keyModifierStateAltGraph {
            modifiers.insert(Modifiers::ALT_GRAPH);
        }
        if self.keyModifierStateCapsLock {
            modifiers.insert(Modifiers::CAPS_LOCK);
        }
        if self.keyModifierStateFn {
            modifiers.insert(Modifiers::FN);
        }
        if self.keyModifierStateFnLock {
            modifiers.insert(Modifiers::FN_LOCK);
        }
        if self.keyModifierStateHyper {
            modifiers.insert(Modifiers::HYPER);
        }
        if self.keyModifierStateNumLock {
            modifiers.insert(Modifiers::NUM_LOCK);
        }
        if self.keyModifierStateScrollLock {
            modifiers.insert(Modifiers::SCROLL_LOCK);
        }
        if self.keyModifierStateSuper {
            modifiers.insert(Modifiers::SUPER);
        }
        if self.keyModifierStateSymbol {
            modifiers.insert(Modifiers::SYMBOL);
        }
        if self.keyModifierStateSymbolLock {
            modifiers.insert(Modifiers::SYMBOL_LOCK);
        }
        modifiers
    }
}

/// Get a property from a JS object.
pub fn get_property_jsval(
    cx: &mut JSContext,
    object: HandleObject,
    name: &ffi::CStr,
    rval: MutableHandleValue,
) -> Fallible<()> {
    if !JS_GetProperty(cx, object, name, rval) {
        return Err(Error::JSFailed);
    }

    Ok(())
}

/// Get a property from a JS object, and convert it to a Rust value.
pub fn get_property<T>(
    cx: &mut JSContext,
    object: HandleObject,
    name: &ffi::CStr,
    option: T::Config,
) -> Fallible<Option<T>>
where
    T: FromJSValConvertible,
{
    rooted!(&in(cx) let mut result = UndefinedValue());
    get_property_jsval(cx, object, name, result.handle_mut())?;

    if result.is_undefined() {
        return Ok(None);
    }

    let value = T::from_jsval(cx, result.handle(), option);
    match value {
        Ok(ConversionResult::Success(value)) => Ok(Some(value)),
        Ok(ConversionResult::Failure(error)) => Err(Error::Type(error.into_owned())),
        Err(()) => Err(Error::JSFailed),
    }
}
