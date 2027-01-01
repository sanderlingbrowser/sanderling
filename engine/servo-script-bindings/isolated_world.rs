/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Isolated worlds: separate JavaScript globals that share a page's DOM.
//!
//! This file is a Sanderling addition and is not part of upstream Servo.
//!
//! An isolated world is a second global for a `Window`. It has its own compartment, so page
//! scripts and world scripts cannot reach each other's objects, but it lives in the page's zone,
//! so the two are always garbage collected together.
//!
//! DOM objects keep their one reflector, which belongs to the page. When one of them is passed
//! into a world, the world gets a *view*: a second JavaScript object with the world's own
//! untouched prototype, pointing at the same native object. Views are made on first use and
//! remembered in a weak map, so a world costs nothing for the DOM objects it never touches.
//!
//! - A view keeps the page's reflector alive through a reserved slot. It does not own the native
//!   object, so it has no finalizer.
//! - A view passed back to the page turns into the page's reflector.
//! - Anything else from a world reaches the page as an opaque wrapper, which the page cannot read,
//!   change or call.
//! - Plain page objects reach a world as transparent wrappers. Promises are mirrored, so that a
//!   world never calls a `then` the page has replaced, and what they resolve to is copied if it is
//!   plain data.

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::CStr;
use std::ptr::{self, NonNull};
use std::sync::{LazyLock, Mutex};

use js::context::JSContext;
use js::gc::{HandleObject, MutableHandleObject};
use js::glue::{
    GetCrossCompartmentWrapper, GetProxyPrivate, GetProxyReservedSlot, IsWrapper,
    JS_GetReservedSlot, SetProxyReservedSlot, UncheckedUnwrapObject,
};
use js::jsapi::{
    GCContext, GetFunctionNativeReserved, GetNonCCWObjectGlobal, GetScriptedCallerGlobal,
    HandleObject as RawHandleObject, JS_SetReservedSlot, JSCLASS_FOREGROUND_FINALIZE,
    JSCLASS_RESERVED_SLOTS_SHIFT, JSClass, JSClassOps, JSContext as RawJSContext, JSITER_HIDDEN,
    JSITER_OWNONLY, JSITER_SYMBOLS, JSJitInfo, JSObject, JSTracer, JSWrapObjectCallbacks,
    MutableHandleObject as RawMutableHandleObject, OpaqueCrossCompartmentWrapper_singleton,
    PropertyDescriptor, SetFunctionNativeReserved,
};
use js::jsval::{JSVal, ObjectValue, PrivateValue, UndefinedValue};
use js::realm::AutoRealm;
use js::rust::wrappers2::{
    AddPromiseReactions, CallJitMethodOp, GetWeakMapEntry, IsPromiseObject,
    JS_ClearPendingException, JS_DefinePropertyById1,
    JS_InitializePropertiesFromCompatibleNativeObject, JS_SetWrapObjectCallbacks,
    JS_StructuredClone, JS_WrapObject, JS_WrapValue, NewFunctionWithReserved, NewPromiseObject,
    NewProxyObject, NewWeakMapObject, RejectPromise, ResolvePromise, SetWeakMapEntry, WrapperNew,
};
use js::rust::{Handle, IdVector, MutableHandleValue, get_object_class};
use js::{JSCLASS_IS_PROXY, JSCLASS_RESERVED_SLOTS_MASK};

use crate::conversions::{DOM_OBJECT_SLOT, get_dom_class, is_dom_proxy, private_from_object};
use crate::finalize::do_finalize_global;
use crate::js::{
    GetPropertyKeys, JS_GetOwnPropertyDescriptorById, JS_GetProperty, JS_GetPrototype,
    JS_NewObjectWithGivenProto,
};
use crate::proxyhandler::ensure_expando_object;
use crate::utils::{DOM_PROTO_UNFORGEABLE_HOLDER_SLOT, DOMClass, DOMJSClass, trace_global};

/// What a DOM class needs to have views. Generated for each class.
#[derive(Clone, Copy)]
pub struct ViewInfo {
    /// The class's name, which tells it apart from others. Its address does not, because views
    /// have copies of it.
    pub name: &'static str,
    /// Gets the class's prototype object in a given global.
    pub(crate) proto_object_fn: fn(&mut JSContext, HandleObject, MutableHandleObject),
    /// For classes that are proxies, makes a proxy handler that owns nothing.
    pub(crate) proxy_handler_fn: Option<unsafe fn() -> *const libc::c_void>,
    pub(crate) is_maybe_cross_origin_object: bool,
    pub(crate) has_legacy_unforgeable_members: bool,
}

/// The proxy slot for the page's reflector. Slot 0 has the native object.
const PROXY_ORIGINAL_SLOT: u32 = 1;

/// Classes and proxy handlers for views, by the address of what they were made from. They are
/// never freed. There is at most one for each DOM class.
static VIEW_CLASSES: LazyLock<Mutex<HashMap<usize, usize>>> = LazyLock::new(Default::default);
static VIEW_PROXY_HANDLERS: LazyLock<Mutex<HashMap<usize, usize>>> =
    LazyLock::new(Default::default);

thread_local! {
    /// Set while this module needs an ordinary wrapper, not a view.
    static PLAIN_WRAPPERS: Cell<bool> = const { Cell::new(false) };
    static CALLBACKS_INSTALLED: Cell<bool> = const { Cell::new(false) };
}

static WRAP_CALLBACKS: JSWrapObjectCallbacks = JSWrapObjectCallbacks {
    wrap: Some(wrap),
    preWrap: Some(pre_wrap),
};

/// Makes sure that objects are given views when they enter a world on this thread.
pub(crate) fn install_wrap_callbacks(cx: &JSContext) {
    if !CALLBACKS_INSTALLED.replace(true) {
        unsafe { JS_SetWrapObjectCallbacks(cx, &WRAP_CALLBACKS) };
    }
}

fn reserved_slots(class: &JSClass) -> u32 {
    (class.flags >> JSCLASS_RESERVED_SLOTS_SHIFT) & JSCLASS_RESERVED_SLOTS_MASK
}

/// The class of a world's global: the class of the page's global, with two more slots and
/// without ownership of the `Window`.
pub(crate) fn world_global_class(page_class: &'static DOMJSClass) -> &'static DOMJSClass {
    borrowing_class(page_class, 2, Some(finalize_world_global))
}

pub(crate) unsafe extern "C" fn trace_world_global(tracer: *mut JSTracer, global: *mut JSObject) {
    // The page's reflector, which this global keeps alive, traces the `Window`.
    unsafe { trace_global(tracer, global) };
}

unsafe extern "C" fn finalize_world_global(_: *mut GCContext, global: *mut JSObject) {
    unsafe { do_finalize_global(global) };
}

/// A copy of `class` for objects that do not own their native object, with `extra` more slots.
fn borrowing_class(
    class: &'static DOMJSClass,
    extra: u32,
    finalize: Option<unsafe extern "C" fn(*mut GCContext, *mut JSObject)>,
) -> &'static DOMJSClass {
    let mut classes = VIEW_CLASSES.lock().unwrap();
    let address = *classes
        .entry(class as *const DOMJSClass as usize)
        .or_insert_with(|| {
            let ops = unsafe { &*class.base.cOps };
            let is_global = finalize.is_some();
            let ops: &'static JSClassOps = Box::leak(Box::new(JSClassOps {
                finalize,
                // A view has nothing to trace: the page's reflector traces the native object.
                trace: if is_global { ops.trace } else { None },
                ..*ops
            }));
            let slots = reserved_slots(&class.base) + extra;
            assert!(slots <= JSCLASS_RESERVED_SLOTS_MASK);
            let mut flags =
                class.base.flags & !(JSCLASS_RESERVED_SLOTS_MASK << JSCLASS_RESERVED_SLOTS_SHIFT);
            flags |= slots << JSCLASS_RESERVED_SLOTS_SHIFT;
            if !is_global {
                flags &= !JSCLASS_FOREGROUND_FINALIZE;
            }
            let mut copy = *class;
            copy.base.cOps = ops;
            copy.base.flags = flags;
            Box::leak(Box::new(copy)) as *const DOMJSClass as usize
        });
    unsafe { &*(address as *const DOMJSClass) }
}

fn view_proxy_handler(dom_class: &DOMClass) -> *const libc::c_void {
    let make = dom_class.view.proxy_handler_fn.expect("not a proxy class");
    let mut handlers = VIEW_PROXY_HANDLERS.lock().unwrap();
    *handlers
        .entry(dom_class as *const DOMClass as usize)
        .or_insert_with(|| unsafe { make() } as usize) as *const libc::c_void
}

unsafe fn slot(object: *mut JSObject, index: u32) -> JSVal {
    let mut value = UndefinedValue();
    unsafe { JS_GetReservedSlot(object, index, &mut value) };
    value
}

/// The last two slots of a world's global: its views, then the page's global.
fn world_slots(global: *mut JSObject) -> (u32, u32) {
    let slots = reserved_slots(unsafe { &*get_object_class(global) });
    (slots - 2, slots - 1)
}

/// Sanderling: whether wrap callbacks (at least one isolated world) are installed on this thread.
#[inline]
pub fn callbacks_installed() -> bool {
    CALLBACKS_INSTALLED.get()
}

/// Sanderling: inner check for `is_world_global` when `CALLBACKS_INSTALLED` is already verified.
#[inline]
fn is_world_global_unchecked(global: *mut JSObject) -> bool {
    if global.is_null() {
        return false;
    }
    let class = unsafe { get_object_class(global) };
    unsafe { (*class).cOps.as_ref() }.is_some_and(|ops| {
        ops.finalize
            .is_some_and(|f| f as usize == finalize_world_global as *const () as usize)
    })
}

/// Whether `global` is the global of an isolated world.
#[inline]
pub fn is_world_global(global: *mut JSObject) -> bool {
    if !CALLBACKS_INSTALLED.get() {
        return false;
    }
    is_world_global_unchecked(global)
}

/// Whether `cx` is running code of an isolated world.
#[inline]
pub fn in_world(cx: &JSContext) -> bool {
    CALLBACKS_INSTALLED.get() &&
        is_world_global_unchecked(unsafe { js::rust::wrappers2::CurrentGlobalOrNull(cx) })
}

/// The isolated world whose script made the current call, if the call left that world. Windows
/// have no views, so a function of another window, such as `postMessage`, runs in the realm of
/// that window, where the script's objects cannot be read.
#[inline]
pub(crate) fn world_left_by_call(cx: &JSContext) -> Option<NonNull<JSObject>> {
    if !CALLBACKS_INSTALLED.get() {
        return None;
    }
    // Sanderling: when `caller == current`, either both are the page global (no world left) or
    // both are the same world global (already in world), skipping `get_object_class` on 99.9%+
    // of main-world DOM calls even when extensions are installed.
    let caller = unsafe { GetScriptedCallerGlobal(cx.raw_cx_no_gc()) };
    if caller.is_null() {
        return None;
    }
    let current = unsafe { js::rust::wrappers2::CurrentGlobalOrNull(cx) };
    if caller == current {
        return None;
    }
    if is_world_global_unchecked(caller) && !is_world_global_unchecked(current) {
        NonNull::new(caller)
    } else {
        None
    }
}

/// The object in `value` if it belongs to another isolated world than the one `cx` runs in, and is
/// not a DOM object. Such an object is opaque here.
pub fn object_closed_to(cx: &JSContext, value: &JSVal) -> Option<*mut JSObject> {
    if !CALLBACKS_INSTALLED.get() || !value.is_object() {
        return None;
    }
    unsafe {
        let object = UncheckedUnwrapObject(value.to_object(), true);
        let global = GetNonCCWObjectGlobal(object);
        let is_closed = is_world_global_unchecked(global) &&
            global != js::rust::wrappers2::CurrentGlobalOrNull(cx) &&
            original_of(object).is_null();
        is_closed.then_some(object)
    }
}

/// `CallJitMethodOp`, except that a method an isolated world calls always runs in that world.
///
/// # Safety
/// The same as for `CallJitMethodOp`.
pub(crate) unsafe fn call_method(
    info: *const JSJitInfo,
    cx: &mut JSContext,
    object: HandleObject,
    this: *mut libc::c_void,
    argc: u32,
    vp: *mut JSVal,
) -> bool {
    let Some(world) = world_left_by_call(cx) else {
        return unsafe { CallJitMethodOp(info, cx, object, this, argc, vp) };
    };
    // The function, which its result replaces, then `this` and the arguments.
    let values = unsafe { std::slice::from_raw_parts(vp, argc as usize + 2) };
    rooted!(&in(cx) let world = world.as_ptr());
    rooted!(&in(cx) let mut values = values.to_vec());
    {
        let mut realm = AutoRealm::new_from_handle(cx, world.handle());
        for index in 0..values.len() {
            if !unsafe { JS_WrapValue(&mut realm, values.handle_mut_at(index)) } {
                return false;
            }
        }
        let vp = unsafe { (*values.as_ptr()).as_mut_ptr() };
        if !unsafe { CallJitMethodOp(info, &mut realm, object, this, argc, vp) } {
            return false;
        }
    }
    unsafe {
        *vp = values[0];
        JS_WrapValue(cx, MutableHandleValue::from_marked_location(vp))
    }
}

/// Whether `object` is a second JavaScript object for a native object. It is not its owner.
///
/// # Safety
/// `object` must point to a valid, non-null DOM object.
#[inline]
pub unsafe fn is_view(object: *mut JSObject) -> bool {
    CALLBACKS_INSTALLED.get() && is_world_global_unchecked(unsafe { GetNonCCWObjectGlobal(object) })
}

/// The `ObservableArray` of a view, which `make` makes the first time. Kept in the same map as the
/// views, by the view itself.
///
/// # Safety
/// `view` must be a view, and `cx` must be in its world.
pub(crate) unsafe fn array_of_view(
    cx: &mut JSContext,
    view: HandleObject,
    mut array: MutableHandleObject,
    make: impl FnOnce(&mut JSContext) -> *mut JSObject,
) -> bool {
    unsafe {
        let world = GetNonCCWObjectGlobal(view.get());
        rooted!(&in(cx) let views = slot(world, world_slots(world).0).to_object());
        rooted!(&in(cx) let key = ObjectValue(view.get()));
        rooted!(&in(cx) let mut value = UndefinedValue());
        if !GetWeakMapEntry(cx, views.handle(), key.handle(), value.handle_mut()) {
            return false;
        }
        if value.is_object() {
            array.set(value.to_object());
            return true;
        }
        array.set(make(cx));
        if array.is_null() {
            return false;
        }
        value.set(ObjectValue(array.get()));
        SetWeakMapEntry(cx, views.handle(), key.handle(), value.handle())
    }
}

/// Fills in the slots of a new world's global. `cx` must be in the new world.
pub(crate) fn init_world_global(cx: &mut JSContext, global: HandleObject, page: HandleObject) {
    let (views_slot, page_slot) = world_slots(global.get());
    unsafe {
        JS_SetReservedSlot(global.get(), page_slot, &ObjectValue(page.get()));
        let views = NewWeakMapObject(cx);
        assert!(!views.is_null());
        JS_SetReservedSlot(global.get(), views_slot, &ObjectValue(views));
    }
}

/// The page's object for a view or a world's global, or null for any other object.
unsafe fn original_of(object: *mut JSObject) -> *mut JSObject {
    unsafe {
        if is_world_global(object) {
            return slot(object, world_slots(object).1).to_object();
        }
        if get_dom_class(object).is_err() {
            return ptr::null_mut();
        }
        let value = if is_dom_proxy(object) {
            let mut value = UndefinedValue();
            GetProxyReservedSlot(object, PROXY_ORIGINAL_SLOT, &mut value);
            value
        } else {
            slot(object, reserved_slots(&*get_object_class(object)) - 1)
        };
        if value.is_object() {
            value.to_object()
        } else {
            ptr::null_mut()
        }
    }
}

/// Called when `object` is about to enter the compartment of `scope`, after any wrappers around
/// it are removed. Chooses the object to use there.
unsafe extern "C" fn pre_wrap(
    cx: *mut RawJSContext,
    scope: RawHandleObject,
    transplanted: RawHandleObject,
    object: RawHandleObject,
    _: RawHandleObject,
    result: RawMutableHandleObject,
) {
    let mut result = unsafe { MutableHandleObject::from_raw(result) };
    let object = unsafe { Handle::from_raw(object) };
    result.set(object.get());
    if PLAIN_WRAPPERS.get() || !transplanted.get().is_null() {
        return;
    }
    // SAFETY: The engine calls this hook with a valid context.
    let mut cx = unsafe { JSContext::from_ptr(NonNull::new(cx).unwrap()) };
    let cx = &mut cx;
    let scope = unsafe { Handle::from_raw(scope) };

    let source = unsafe { GetNonCCWObjectGlobal(object.get()) };
    if is_world_global(source) {
        let original = unsafe { original_of(object.get()) };
        if !original.is_null() {
            // Back to the page, or on to another world, where this makes a view.
            result.set(original);
            if !unsafe { JS_WrapObject(cx, result.reborrow()) } {
                result.set(ptr::null_mut());
            }
        }
        return;
    }
    if !is_world_global(scope.get()) {
        return;
    }
    if unsafe { is_window_proxy_of_world(object.get(), scope.get()) } {
        result.set(scope.get());
        return;
    }
    let has_view = unsafe { get_dom_class(object.get()) }
        .is_ok_and(|class| class.global.is_empty()) ||
        unsafe { IsPromiseObject(object) };
    if has_view {
        view(cx, scope, object, result);
    }
}

unsafe extern "C" fn wrap(
    cx: *mut RawJSContext,
    _: RawHandleObject,
    object: RawHandleObject,
) -> *mut JSObject {
    // SAFETY: The engine calls this hook with a valid context.
    let mut cx = unsafe { JSContext::from_ptr(NonNull::new(cx).unwrap()) };
    unsafe {
        let from_world = is_world_global(GetNonCCWObjectGlobal(object.get()));
        let handler = if from_world {
            &raw const OpaqueCrossCompartmentWrapper_singleton as *const libc::c_void
        } else {
            GetCrossCompartmentWrapper()
        };
        WrapperNew(&mut cx, Handle::from_raw(object), handler, ptr::null())
    }
}

/// Whether `object` is the `WindowProxy` of the page that the world belongs to.
unsafe fn is_window_proxy_of_world(object: *mut JSObject, world: *mut JSObject) -> bool {
    unsafe {
        let page = slot(world, world_slots(world).1).to_object();
        if object == page {
            return true;
        }
        if (*get_object_class(object)).flags & JSCLASS_IS_PROXY == 0 || is_dom_proxy(object) {
            return false;
        }
        let mut target = UndefinedValue();
        GetProxyPrivate(object, &mut target);
        target.is_object() && target.to_object() == page
    }
}

/// Finds or makes the world's object for `object`. Sets `result` to null, with an exception
/// pending, if that fails.
fn view(
    cx: &mut JSContext,
    world: HandleObject,
    object: HandleObject,
    mut result: MutableHandleObject,
) {
    rooted!(&in(cx) let views = unsafe { slot(world.get(), world_slots(world.get()).0) }.to_object());
    rooted!(&in(cx) let key = ObjectValue(object.get()));
    rooted!(&in(cx) let mut value = UndefinedValue());
    unsafe {
        if !GetWeakMapEntry(cx, views.handle(), key.handle(), value.handle_mut()) {
            result.set(ptr::null_mut());
            return;
        }
        if value.is_object() {
            result.set(value.to_object());
            return;
        }

        if IsPromiseObject(object) {
            mirror_promise(cx, object, result.reborrow());
        } else {
            new_view(cx, world, object, result.reborrow());
        }
        if result.is_null() {
            return;
        }
        value.set(ObjectValue(result.get()));
        if !SetWeakMapEntry(cx, views.handle(), key.handle(), value.handle()) {
            result.set(ptr::null_mut());
        }
    }
}

/// An HTML page's document only differs from others by its prototype, which its view gets too.
/// Leaves `proto` alone if the page or the world has changed something about that.
unsafe fn html_document_proto(
    cx: &mut JSContext,
    world: HandleObject,
    object: HandleObject,
    mut proto: MutableHandleObject,
) {
    rooted!(&in(cx) let mut original = ptr::null_mut::<JSObject>());
    {
        let mut realm = AutoRealm::new_from_handle(cx, object);
        if !JS_GetPrototype(&mut realm, object, original.handle_mut()) || original.is_null() {
            return;
        }
    }
    let name = unsafe { CStr::from_ptr((*get_object_class(original.get())).name) };
    if name != c"HTMLDocumentPrototype" {
        return;
    }
    rooted!(&in(cx) let mut constructor = UndefinedValue());
    rooted!(&in(cx) let mut value = UndefinedValue());
    if !JS_GetProperty(cx, world, c"HTMLDocument", constructor.handle_mut()) {
        unsafe { JS_ClearPendingException(cx) };
        return;
    }
    if !constructor.is_object() {
        return;
    }
    rooted!(&in(cx) let constructor = constructor.to_object());
    if !JS_GetProperty(cx, constructor.handle(), c"prototype", value.handle_mut()) {
        unsafe { JS_ClearPendingException(cx) };
        return;
    }
    if value.is_object() {
        let class = unsafe { get_object_class(value.to_object()) };
        // Not a wrapper around something else.
        if unsafe { CStr::from_ptr((*class).name) } == c"HTMLDocumentPrototype" {
            proto.set(value.to_object());
        }
    }
}

unsafe fn new_view(
    cx: &mut JSContext,
    world: HandleObject,
    object: HandleObject,
    mut result: MutableHandleObject,
) {
    unsafe {
        let Ok(dom_class) = get_dom_class(object.get()) else {
            unreachable!("checked by pre_wrap")
        };
        let info = dom_class.view;
        let native = PrivateValue(private_from_object(object.get()));
        let original = ObjectValue(object.get());

        rooted!(&in(cx) let mut proto = ptr::null_mut::<JSObject>());
        (info.proto_object_fn)(cx, world, proto.handle_mut());
        assert!(!proto.is_null());
        rooted!(&in(cx) let canonical_proto = proto.get());
        if info.name == "Document" {
            html_document_proto(cx, world, object, proto.handle_mut());
        }

        let is_proxy = info.proxy_handler_fn.is_some();
        if is_proxy {
            let handler = view_proxy_handler(dom_class);
            let lazy_proto = info.is_maybe_cross_origin_object;
            let static_proto = if lazy_proto {
                ptr::null_mut()
            } else {
                proto.get()
            };
            result.set(NewProxyObject(
                cx,
                handler,
                Handle::undefined(),
                static_proto,
                ptr::null(),
                lazy_proto,
            ));
            if result.is_null() {
                return;
            }
            SetProxyReservedSlot(result.get(), 0, &native);
            SetProxyReservedSlot(result.get(), PROXY_ORIGINAL_SLOT, &original);
        } else {
            // DOM objects that are not proxies always have a `DOMJSClass`.
            let page_class = &*(get_object_class(object.get()) as *const DOMJSClass);
            let class = borrowing_class(page_class, 1, None);
            result.set(JS_NewObjectWithGivenProto(
                cx,
                Some(&class.base),
                proto.handle(),
            ));
            if result.is_null() {
                return;
            }
            JS_SetReservedSlot(result.get(), DOM_OBJECT_SLOT, &native);
            JS_SetReservedSlot(result.get(), reserved_slots(&class.base) - 1, &original);
        }

        if info.has_legacy_unforgeable_members {
            rooted!(&in(cx) let mut target = result.get());
            if is_proxy {
                ensure_expando_object(cx, result.handle(), target.handle_mut());
            }
            rooted!(&in(cx) let mut holder =
                slot(canonical_proto.get(), DOM_PROTO_UNFORGEABLE_HOLDER_SLOT).to_object());
            // An object that copies from a holder also gets the holder's class. The world's holder
            // starts with the class that owns its native object, so replace it the first time.
            let class = get_object_class(target.get());
            if get_object_class(holder.get()) != class {
                let copy = copy_holder(cx, &*class, holder.handle(), canonical_proto.handle());
                holder.set(copy);
                JS_SetReservedSlot(
                    canonical_proto.get(),
                    DOM_PROTO_UNFORGEABLE_HOLDER_SLOT,
                    &ObjectValue(copy),
                );
            }
            assert!(JS_InitializePropertiesFromCompatibleNativeObject(
                cx,
                target.handle(),
                holder.handle(),
            ));
        }
    }
}

/// An object with this class and the properties of `holder`.
unsafe fn copy_holder(
    cx: &mut JSContext,
    class: &'static JSClass,
    holder: HandleObject,
    proto: HandleObject,
) -> *mut JSObject {
    unsafe {
        rooted!(&in(cx) let copy = JS_NewObjectWithGivenProto(cx, Some(class), proto));
        assert!(!copy.is_null());
        let mut keys = IdVector::new(cx);
        let flags = JSITER_OWNONLY | JSITER_HIDDEN | JSITER_SYMBOLS;
        assert!(GetPropertyKeys(cx, holder, flags, keys.handle_mut()));
        for key in keys.iter() {
            rooted!(&in(cx) let key = *key);
            rooted!(&in(cx) let mut descriptor = PropertyDescriptor::default());
            let mut is_none = false;
            assert!(JS_GetOwnPropertyDescriptorById(
                cx,
                holder,
                key.handle(),
                descriptor.handle_mut(),
                &mut is_none,
            ));
            assert!(!is_none);
            assert!(JS_DefinePropertyById1(
                cx,
                copy.handle(),
                key.handle(),
                descriptor.handle()
            ));
        }
        copy.get()
    }
}

/// Makes a promise of the world that settles as the page's promise does.
unsafe fn mirror_promise(
    cx: &mut JSContext,
    promise: HandleObject,
    mut result: MutableHandleObject,
) {
    unsafe {
        rooted!(&in(cx) let mut wrapper = promise.get());
        PLAIN_WRAPPERS.set(true);
        let wrapped = JS_WrapObject(cx, wrapper.handle_mut());
        PLAIN_WRAPPERS.set(false);
        result.set(ptr::null_mut());
        if !wrapped {
            return;
        }

        rooted!(&in(cx) let mirror = NewPromiseObject(cx, HandleObject::null()));
        if mirror.is_null() {
            return;
        }
        rooted!(&in(cx) let fulfilled = settle_function(cx, resolve_mirror, mirror.get()));
        rooted!(&in(cx) let rejected = settle_function(cx, reject_mirror, mirror.get()));
        if fulfilled.is_null() || rejected.is_null() {
            return;
        }
        if AddPromiseReactions(cx, wrapper.handle(), fulfilled.handle(), rejected.handle()) {
            result.set(mirror.get());
        }
    }
}

type Native = unsafe extern "C" fn(*mut RawJSContext, libc::c_uint, *mut JSVal) -> bool;

unsafe fn settle_function(
    cx: &mut JSContext,
    native: Native,
    mirror: *mut JSObject,
) -> *mut JSObject {
    unsafe {
        rooted!(&in(cx) let mirror = mirror);
        let function = NewFunctionWithReserved(cx, Some(native), 1, 0, ptr::null());
        if function.is_null() {
            return ptr::null_mut();
        }
        let function = js::jsapi::JS_GetFunctionObject(function);
        SetFunctionNativeReserved(function, 0, &ObjectValue(mirror.get()));
        function
    }
}

unsafe extern "C" fn resolve_mirror(
    cx: *mut RawJSContext,
    argc: libc::c_uint,
    vp: *mut JSVal,
) -> bool {
    unsafe { settle_mirror(cx, argc, vp, true) }
}

unsafe extern "C" fn reject_mirror(
    cx: *mut RawJSContext,
    argc: libc::c_uint,
    vp: *mut JSVal,
) -> bool {
    unsafe { settle_mirror(cx, argc, vp, false) }
}

unsafe fn settle_mirror(
    cx: *mut RawJSContext,
    argc: libc::c_uint,
    vp: *mut JSVal,
    resolve: bool,
) -> bool {
    unsafe {
        // SAFETY: The engine calls this native function with a valid context.
        let mut cx = JSContext::from_ptr(NonNull::new(cx).unwrap());
        let cx = &mut cx;
        let args = js::jsapi::CallArgs::from_vp(vp, argc);
        let callee = args.callee();
        rooted!(&in(cx) let mirror = (*GetFunctionNativeReserved(callee, 0)).to_object());
        rooted!(&in(cx) let mut value = args.get(0).get());
        // Give the world its own copy of plain data, such as what `response.json()` finds. A
        // wrapper would have the page's prototypes, which the page can change, and some built-in
        // functions do not take one. What cannot be copied stays a wrapper.
        if value.is_object() && IsWrapper(value.to_object()) {
            rooted!(&in(cx) let mut copy = UndefinedValue());
            if JS_StructuredClone(
                cx,
                value.handle(),
                copy.handle_mut(),
                ptr::null(),
                ptr::null_mut(),
            ) {
                value.set(copy.get());
            } else {
                JS_ClearPendingException(cx);
            }
        }
        let settled = if resolve {
            ResolvePromise(cx, mirror.handle(), value.handle())
        } else {
            RejectPromise(cx, mirror.handle(), value.handle())
        };
        if !settled {
            JS_ClearPendingException(cx);
        }
        args.rval().set(UndefinedValue());
        true
    }
}
