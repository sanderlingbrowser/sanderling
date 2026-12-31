/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Realms. Each has its own context in the engine; its global is that context's global object,
//! turned into an object of the embedder's class.

use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

/// What a SpiderMonkey `JS::Realm*` (and `JS::Compartment*`) points to: the embedder is told that
/// each realm has a compartment of its own. Its objects keep it alive.
pub(crate) struct RealmData {
    /// Traced from the objects that hold the realm, and from the stack of entered realms.
    context: Cell<f::ScopeLocal<'static, f::Context<'static>>>,
    /// The global once more, at a place that Rust can point to.
    global: Cell<*mut root::JSObject>,
    heap: Cell<f::ScopeLocal<'static, RealmHeap>>,
    /// Which objects are this realm's: `Object::owner` says so.
    owner: u16,
    pub principals: Cell<*mut root::JSPrincipals>,
    pub private: Cell<Data>,
    pub creation: root::JS::RealmCreationOptions,
    pub behaviors: root::JS::RealmBehaviors,
}

thread_local! {
    static REALMS: RefCell<Realms> =
        const { RefCell::new(Realms { known: Vec::new(), live: Vec::new(), last: 0 }) };
}

/// The realms of this thread, by the number that marks their objects.
struct Realms {
    known: Vec<Known>,
    /// Sanderling: dense list of currently live realms so `ClearKeptObjects` and `all_realms`
    /// never scan dead iframe slots.
    live: Vec<*mut RealmData>,
    last: usize,
}

struct Known {
    /// Null once the realm is gone, which some of its objects may outlive.
    realm: *const RealmData,
    /// Sanderling: index into `Realms::live` while alive (`u32::MAX` when dead); fits in tail
    /// padding so `size_of::<Known>()` remains 16 bytes.
    live_index: u32,
    walls: bool,
    /// There was another realm with the number before.
    again: bool,
}

impl Realms {
    /// A number for a new realm. One is only used again when there are no new ones, and then the
    /// one unused for longest, so that no object is left from its last use.
    fn claim(&mut self, walls: bool) -> u16 {
        let known = Known { realm: ptr::null(), live_index: u32::MAX, walls, again: false };
        let n = self.known.len();
        if u16::try_from(n).is_ok() {
            self.known.push(known);
            self.last = n;
        } else {
            let free = |i: &usize| self.known[*i].realm.is_null();
            let next = (self.last + 1..n).chain(0..self.last).find(free);
            self.last = next.expect("fewer than 65,536 realms");
            self.known[self.last] = Known { again: true, ..known };
        }
        self.last as u16
    }
}

/// The compartment of the objects marked `owner`: that of a realm without walls is 0.
#[inline]
pub(crate) fn compartment(owner: u16) -> u16 {
    if REALMS.with(|r| r.borrow().known[usize::from(owner)].walls) { owner } else { 0 }
}

/// What a realm keeps that is traced once, not from each object that holds the realm.
pub(crate) struct RealmHeap {
    /// See `Builtin::list`.
    pub builtins: Cell<*mut root::JSObject>,
    /// The wrappers this realm has for objects behind walls, by the object: a `WeakMap`, or null.
    pub wrappers: Cell<*mut root::JSObject>,
    /// By the number of the script's first function.
    pub scripts: RefCell<std::collections::HashMap<u32, Box<Script>>>,
}

unsafe impl Send for RealmHeap {}
unsafe impl Sync for RealmHeap {}

impl RealmHeap {
    unsafe fn each(&self, trc: *mut root::JSTracer) {
        Tracer::object(trc, self.builtins.as_ptr());
        if !self.wrappers.get().is_null() {
            Tracer::object(trc, self.wrappers.as_ptr());
        }
        for script in self.scripts.borrow().values() {
            Tracer::value(trc, script.private.as_ptr());
            Tracer::object(trc, script.module.as_ptr());
        }
    }
}

unsafe impl f::Trace for RealmHeap {
    fn trace(&self, t: &mut f::Tracer<'_>) {
        if !t.leave_to_caller() {
            Tracer::with(t, false, |trc| unsafe { self.each(trc) });
        }
    }

    fn relocate(&mut self, t: &mut f::Tracer<'_>) {
        if !t.leave_to_caller() {
            Tracer::with(t, true, |trc| unsafe { self.each(trc) });
        }
    }
}

impl RealmData {
    pub fn heap(&self) -> &'static RealmHeap {
        self.heap.get().get()
    }

    /// Makes a realm with the context that `make` gives, all of whose objects are the realm's.
    pub fn new(
        a: &Scope,
        make: impl FnOnce() -> f::ScopeLocal<'static, f::Context<'static>>,
        options: Option<&root::JS::RealmOptions>,
    ) -> Rc<Self> {
        let place = options.map(|o| o.creationOptions_.compSpec_);
        let walls = place == Some(root::JS::CompartmentSpecifier::NewCompartmentInExistingZone);
        let owner = REALMS.with(|r| r.borrow_mut().claim(walls));
        let outer = a.mc.owner();
        a.mc.set_owner(owner);
        let context = make();
        let realm = Rc::new(unsafe {
            Self {
                context: Cell::new(context),
                global: Cell::new(from_object(context.get().global)),
                heap: Cell::new(a.mc.alloc(RealmHeap {
                    builtins: Cell::new(from_object(Builtin::list(a, context.get()))),
                    wrappers: Cell::new(ptr::null_mut()),
                    scripts: Default::default(),
                })),
                owner,
                principals: Cell::new(ptr::null_mut()),
                private: Cell::new(ptr::null_mut()),
                creation: options.map_or(std::mem::zeroed(), |o| ptr::read(&o.creationOptions_)),
                behaviors: options.map_or(std::mem::zeroed(), |o| ptr::read(&o.behaviors_)),
            }
        });
        a.mc.set_owner(outer);
        REALMS.with(|r| {
            let mut r = r.borrow_mut();
            let ptr = Rc::as_ptr(&realm);
            let live_index = r.live.len() as u32;
            r.live.push(ptr.cast_mut());
            let entry = &mut r.known[usize::from(owner)];
            entry.realm = ptr;
            entry.live_index = live_index;
        });
        realm
    }

    #[inline]
    pub fn context(&self) -> f::ScopeLocal<'static, f::Context<'static>> {
        self.context.get()
    }

    #[inline]
    pub fn global(&self) -> Object {
        self.context().get().global
    }

    pub fn global_place(&self) -> *const *mut root::JSObject {
        self.global.as_ptr()
    }

    pub unsafe fn trace(&self, trc: *mut root::JSTracer) {
        Tracer::trace(trc, self.context.as_ptr());
        Tracer::object(trc, self.global.as_ptr());
        Tracer::trace(trc, self.heap.as_ptr());
    }

    /// A pointer that `held` can turn into a reference again.
    pub fn as_raw(self: &Rc<Self>) -> *mut root::JS::Realm {
        Rc::as_ptr(self).cast_mut().cast()
    }

    pub unsafe fn from_raw<'a>(realm: *mut root::JS::Realm) -> &'a Self {
        &*realm.cast()
    }

    pub unsafe fn held(realm: *const Self) -> Rc<Self> {
        Rc::increment_strong_count(realm);
        Rc::from_raw(realm)
    }
}

/// Every realm that is alive.
pub(crate) fn all_realms() -> Vec<*mut RealmData> {
    // Sanderling: clone only the dense `live` list instead of scanning dead slots in `known`.
    REALMS.with(|r| r.borrow().live.clone())
}

/// Sanderling: visits every live realm without allocating a `Vec`. The callback must not
/// create or drop realms (which would borrow `REALMS` mutably).
#[inline]
pub(crate) fn for_each_realm(mut f: impl FnMut(*mut RealmData)) {
    REALMS.with(|r| {
        let r = r.borrow();
        for &realm in &r.live {
            f(realm);
        }
    });
}

impl Drop for RealmData {
    fn drop(&mut self) {
        let _ = REALMS.try_with(|r| {
            let mut r = r.borrow_mut();
            let entry = &mut r.known[usize::from(self.owner)];
            entry.realm = ptr::null();
            let idx = entry.live_index as usize;
            entry.live_index = u32::MAX;
            if idx < r.live.len() {
                r.live.swap_remove(idx);
                if let Some(&moved) = r.live.get(idx) {
                    let moved_owner = unsafe { (*moved).owner };
                    r.known[usize::from(moved_owner)].live_index = idx as u32;
                }
            }
        });
        let principals = self.principals.get();
        if !principals.is_null() {
            unsafe { JS_DropPrincipals(ptr::null_mut(), principals) };
        }
    }
}

impl Cx {
    /// The current realm.
    #[inline]
    pub fn realm(&self) -> Rc<RealmData> {
        self.realms.borrow().last().expect("the first realm is never left").clone()
    }

    #[inline]
    fn switch(&self, realm: &RealmData) {
        let a = self.scope();
        a.context = realm.context();
        a.mc.set_owner(realm.owner);
    }

    pub fn enter(&self, realm: Rc<RealmData>) {
        self.switch(&realm);
        let raw = realm.as_raw();
        let mut realms = self.realms.borrow_mut();
        realms.push(realm);
        let new_depth = self.realms.entered_depth.get() + 1;
        self.realms.entered_depth.set(new_depth);
        self.realms.current_entered.set(raw);
        debug_assert_eq!(realms.len(), new_depth as usize + 1);
    }

    pub fn leave(&self) {
        // Sanderling: drop the popped `Rc<RealmData>` outside the `RefCell` borrow guard.
        let popped = {
            let mut realms = self.realms.borrow_mut();
            let popped = realms.pop();
            let new_depth = self
                .realms
                .entered_depth
                .get()
                .checked_sub(1)
                .expect("the first realm is never left");
            self.realms.entered_depth.set(new_depth);
            let top = realms.last().expect("the first realm is never left");
            self.realms
                .current_entered
                .set(if new_depth == 0 { ptr::null_mut() } else { top.as_raw() });
            debug_assert_eq!(realms.len(), new_depth as usize + 1);
            self.switch(top);
            popped
        };
        drop(popped);
    }

    /// The compartment of the current realm.
    #[inline]
    pub fn compartment(&self) -> u16 {
        compartment(self.scope().mc.owner())
    }

    /// Whether the embedder made the current realm.
    #[inline]
    pub fn is_entered(&self) -> bool {
        // Sanderling: O(1) `Cell<u32>` load avoids `RefCell::borrow()` on every WebIDL call.
        self.realms.entered_depth.get() > 0
    }

    /// The current realm, if the embedder made it.
    #[inline]
    pub(crate) fn entered(&self) -> *mut root::JS::Realm {
        // Sanderling: cached top entered realm pointer avoids `RefCell::borrow()`.
        self.realms.current_entered.get()
    }
}

/// The realm of `obj`, or the current one if that is gone.
pub(crate) unsafe fn object_realm(obj: *mut root::JSObject) -> Rc<RealmData> {
    // Sanderling: fast path via owner table when `obj` is not a tagged finalizing pointer and
    // its owner id was never reused — avoids host-data deref and native_global borrow.
    if (obj as usize & 1) == 0 {
        let owner = usize::from(object_owner(obj));
        let realm = REALMS.with(|r| {
            let known = &r.borrow().known[owner];
            if !known.realm.is_null() && !known.again { known.realm } else { ptr::null() }
        });
        if !realm.is_null() {
            return RealmData::held(realm);
        }
    }
    if let Some(data) = object_data(obj) {
        return data.realm.clone();
    }
    if !is_shell(obj) {
        if let Some(global) = native_global(obj) {
            return object_realm(global);
        }
    }
    owner_realm(object_owner(obj)).unwrap_or_else(|| current().realm())
}

/// The realm that marks its objects `owner`, unless it is gone.
pub(crate) unsafe fn owner_realm(owner: u16) -> Option<Rc<RealmData>> {
    let realm = REALMS.with(|r| r.borrow().known[usize::from(owner)].realm);
    (!realm.is_null()).then(|| RealmData::held(realm))
}

/// Whether a function of the realm with the number `owner` that the current one calls runs there. Not across a wall, which functions only pass in
/// wrappers, and not if the number was that of another realm before, whose objects are not to get into this one.
pub(crate) fn can_enter(owner: u16) -> bool {
    let current_owner = current().scope().mc.owner();
    // Sanderling: single REALMS TLS borrow computes both liveness and compartment equality.
    REALMS.with(|r| {
        let known = &r.borrow().known;
        let target = &known[usize::from(owner)];
        if target.realm.is_null() || target.again {
            return false;
        }
        if owner == current_owner {
            return true;
        }
        let target_comp = if target.walls { owner } else { 0 };
        let current_comp = if known[usize::from(current_owner)].walls { current_owner } else { 0 };
        target_comp == current_comp
    })
}

pub(crate) unsafe fn JS_NewRealmOptions() -> *mut root::JS::RealmOptions {
    Box::into_raw(Box::new(std::mem::zeroed()))
}

pub(crate) unsafe fn DeleteRealmOptions(options: *mut root::JS::RealmOptions) {
    drop(Box::from_raw(options));
}

/// The names that the language itself defines on a global.
const STANDARD: [&str; 68] = [
    "AggregateError", "Array", "ArrayBuffer", "AsyncDisposableStack", "AsyncIterator", "Atomics", "BigInt",
    "BigInt64Array", "BigUint64Array", "Boolean", "DataView", "Date", "DisposableStack", "Error",
    "EvalError", "FinalizationRegistry", "Float16Array", "Float32Array", "Float64Array", "Function",
    "Infinity", "Int16Array", "Int32Array", "Int8Array", "Intl", "Iterator", "JSON", "Map", "Math", "NaN",
    "Number", "Object", "Promise", "Proxy", "RangeError", "ReferenceError", "Reflect", "RegExp", "Set",
    "SharedArrayBuffer", "String", "SuppressedError", "Symbol", "SyntaxError", "Temporal", "TypeError",
    "URIError", "Uint16Array", "Uint32Array", "Uint8Array", "Uint8ClampedArray", "WeakMap", "WeakRef",
    "WeakSet", "WebAssembly", "decodeURI", "decodeURIComponent", "encodeURI", "encodeURIComponent",
    "escape", "eval", "globalThis", "isFinite", "isNaN", "parseFloat", "parseInt", "undefined",
    "unescape",
];

pub(crate) unsafe fn JS_NewGlobalObject(
    cx: *mut root::JSContext,
    clasp: *const root::JSClass,
    principals: *mut root::JSPrincipals,
    _hookOption: root::JS::OnNewGlobalHookOption,
    options: *const root::JS::RealmOptions,
) -> *mut root::JSObject {
    let a = Cx::from_raw(cx).scope();
    let make = || f::Context::create_beside(a.mc, a.context.get(), &intrinsics());
    let realm = RealmData::new(a, make, options.as_ref());
    if !principals.is_null() {
        JS_HoldPrincipals(principals);
        realm.principals.set(principals);
    }
    let global = realm.global();
    // Sanderling: binary-search sorted STANDARD directly on `as_str()` without allocating a
    // `String` + `Vec<String>` for all ~70 standard global properties.
    debug_assert!(STANDARD.windows(2).all(|w| w[0] < w[1]));
    // The engine brings some of what embedders define: `console`, timers and the like.
    for key in a.own_property_keys(global).unwrap_or_default() {
        if let PropertyKey::String(name) = key {
            let s = name.get().as_str();
            if STANDARD.binary_search(&s).is_err() {
                global.remove(a.mc, s);
            }
        }
    }
    if !(*ContextOptionsRef(cx)).wasm_() {
        global.remove(a.mc, "WebAssembly");
    }
    let shared = &realm.creation;
    // `Atomics` works on memory that is not shared too, and is in every page of the other browsers. Programs made for threads ask it for
    // things without them.
    if !shared.sharedMemoryAndAtomics_ || !shared.defineSharedArrayBufferConstructor_ {
        global.remove(a.mc, "SharedArrayBuffer");
    }
    if !shared.sharedMemoryAndAtomics_ {
        // `WebAssembly.Memory` must not give it either.
        realm.context().keep_memory();
    }
    let kind = class_kind(clasp, realm);
    global.borrow_mut(a.mc).kind = kind;
    from_object(global)
}

pub(crate) unsafe fn JS_FireOnNewGlobalObject(
    _: *mut root::JSContext,
    _: root::JS::HandleObject,
) {
}

pub(crate) unsafe fn EnterRealm(
    cx: *mut root::JSContext,
    target: *mut root::JSObject,
) -> *mut root::JS::Realm {
    let cx = Cx::from_raw(cx);
    let old = cx.entered();
    // Sanderling: fast path when `target` is already in the current entered realm — avoids
    // `object_realm` lookup, `Rc::clone`, `Vec::push`, and redundant `switch`.
    if !old.is_null() {
        let a = cx.scope();
        if target == from_object(a.context.global) ||
            ((target as usize & 1) == 0 && object_owner(target) == a.mc.owner())
        {
            debug_assert_eq!(old, object_realm(target).as_raw());
            return old;
        }
    }
    let realm = object_realm(target);
    if old != realm.as_raw() {
        cx.enter(realm);
    }
    old
}

pub(crate) unsafe fn LeaveRealm(cx: *mut root::JSContext, oldRealm: *mut root::JS::Realm) {
    let cx = Cx::from_raw(cx);
    if cx.entered() != oldRealm {
        cx.leave();
    }
    debug_assert_eq!(cx.entered(), oldRealm);
}

pub(crate) unsafe fn GetCurrentRealmOrNull(cx: *mut root::JSContext) -> *mut root::JS::Realm {
    Cx::from_raw(cx).entered()
}

pub(crate) unsafe fn CurrentGlobalOrNull(cx: *mut root::JSContext) -> *mut root::JSObject {
    GetRealmGlobalOrNull(Cx::from_raw(cx).entered())
}

pub(crate) unsafe fn GetRealmGlobalOrNull(realm: *mut root::JS::Realm) -> *mut root::JSObject {
    if realm.is_null() {
        return ptr::null_mut();
    }
    from_object(RealmData::from_raw(realm).global())
}

pub(crate) unsafe fn GetObjectRealmOrNull(obj: *mut root::JSObject) -> *mut root::JS::Realm {
    // Not from the object's data, which is seldom in the processor's cache.
    if obj as usize & 1 == 0 {
        let owner = usize::from(object_owner(obj));
        let realm = REALMS.with(|r| r.borrow().known[owner].realm);
        if !realm.is_null() {
            debug_assert!(std::ptr::eq(realm, Rc::as_ptr(&object_realm(obj))));
            return realm.cast_mut().cast();
        }
    }
    // The object keeps it alive.
    object_realm(obj).as_raw()
}

/// Whether `obj` is the global object of `realm`. Every global object is that of its own realm.
/// Unlike a look at the class, this does not need the object's data.
#[inline]
pub(crate) unsafe fn is_global_of(realm: *mut root::JS::Realm, obj: *mut root::JSObject) -> bool {
    !realm.is_null() && from_object(RealmData::from_raw(realm).global()) == obj
}

/// All realms of a thread share its heap, so this only has to say which realm to be next to.
pub(crate) unsafe fn GetObjectZone(obj: *mut root::JSObject) -> *mut root::JS::Zone {
    GetObjectRealmOrNull(obj).cast()
}

pub(crate) unsafe fn GetNonCCWObjectGlobal(obj: *mut root::JSObject) -> *mut root::JSObject {
    from_object(RealmData::from_raw(GetObjectRealmOrNull(obj)).global())
}

pub(crate) unsafe fn JS_IsGlobalObject(obj: *mut root::JSObject) -> bool {
    (*object_class(obj)).flags & root::JSCLASS_IS_GLOBAL != 0
}

pub(crate) unsafe fn JS_GlobalObjectTraceHook(
    trc: *mut root::JSTracer,
    global: *mut root::JSObject,
) {
    if let Some(data) = object_data(global) {
        if let Some(trace) = data.realm.creation.traceGlobal_ {
            trace(trc, global);
        }
    }
}

/// The engine makes the standard classes with the realm, so there is nothing left to resolve.
pub(crate) unsafe fn JS_ResolveStandardClass(
    _: *mut root::JSContext,
    _: root::JS::HandleObject,
    _: root::JS::HandleId,
    resolved: *mut bool,
) -> bool {
    *resolved = false;
    true
}

pub(crate) unsafe fn JS_MayResolveStandardClass(
    _: *const root::JSAtomState,
    _: root::jsid,
    _: *mut root::JSObject,
) -> bool {
    false
}

pub(crate) unsafe fn JS_EnumerateStandardClasses(
    _: *mut root::JSContext,
    _: root::JS::HandleObject,
) -> bool {
    true
}

pub(crate) unsafe fn GetRealmObjectPrototype(cx: *mut root::JSContext) -> *mut root::JSObject {
    from_object(Cx::from_raw(cx).scope().context.object_proto)
}

pub(crate) unsafe fn GetRealmFunctionPrototype(cx: *mut root::JSContext) -> *mut root::JSObject {
    from_object(Cx::from_raw(cx).scope().context.function_proto)
}

pub(crate) unsafe fn GetRealmErrorPrototype(cx: *mut root::JSContext) -> *mut root::JSObject {
    from_object(Cx::from_raw(cx).scope().context.error_proto(f::ErrorKind::Error))
}

pub(crate) unsafe fn GetRealmIteratorPrototype(cx: *mut root::JSContext) -> *mut root::JSObject {
    from_object(Cx::from_raw(cx).scope().context.iterator_proto)
}

pub(crate) unsafe fn GetRealmPrincipals(realm: *mut root::JS::Realm) -> *mut root::JSPrincipals {
    RealmData::from_raw(realm).principals.get()
}

pub(crate) unsafe fn SetRealmPrincipals(
    realm: *mut root::JS::Realm,
    principals: *mut root::JSPrincipals,
) {
    if !principals.is_null() {
        JS_HoldPrincipals(principals);
    }
    let old = RealmData::from_raw(realm).principals.replace(principals);
    if !old.is_null() {
        JS_DropPrincipals(ptr::null_mut(), old);
    }
}

unsafe fn principals_count<'a>(principals: *mut root::JSPrincipals) -> &'a AtomicU32 {
    AtomicU32::from_ptr(&raw mut (*principals).refcount)
}

pub(crate) unsafe fn JS_HoldPrincipals(principals: *mut root::JSPrincipals) {
    principals_count(principals).fetch_add(1, Ordering::Relaxed);
}

pub(crate) unsafe fn JS_DropPrincipals(
    _: *mut root::JSContext,
    principals: *mut root::JSPrincipals,
) {
    if principals_count(principals).fetch_sub(1, Ordering::AcqRel) == 1 {
        if let Some(destroy) = try_current().and_then(|cx| cx.destroy_principals.get()) {
            destroy(principals);
        }
    }
}

pub(crate) unsafe fn JS_InitDestroyPrincipalsCallback(
    cx: *mut root::JSContext,
    destroyPrincipals: root::JSDestroyPrincipalsOp,
) {
    Cx::from_raw(cx).destroy_principals.set(destroyPrincipals);
}
