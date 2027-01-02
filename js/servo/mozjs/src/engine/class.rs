/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Objects of SpiderMonkey `JSClass`es: the engine's host objects.

use std::any::TypeId;
use std::ptr::NonNull;
use std::rc::Rc;

use super::*;
use crate::consts::{JSCLASS_IS_DOMJSCLASS, JSCLASS_IS_GLOBAL};
use crate::sys::jsval::{PrivateValue, UNDEFINED_VALUE};

/// What the engine keeps for an object of a `JSClass`, if it has no `Shell`.
pub(crate) struct ClassObject {
    pub clasp: *const root::JSClass,
    pub realm: Rc<RealmData>,
    /// Reserved slots.
    pub slots: Slots,
    pub proxy: Option<ProxyPart>,
}

// The heap is this thread's, and so are the finalizers. The collector's other threads leave these
// objects to this one.
unsafe impl Send for ClassObject {}
unsafe impl Sync for ClassObject {}

/// Lives while a finalizer of the embedder's runs. The engine also collects by itself, in the middle of a script,
/// and an embedder has to know then too that other objects may be gone already.
pub(crate) struct Finalizing {
    outer: bool,
}

thread_local!(static FINALIZING: Cell<bool> = const { Cell::new(false) });

impl Finalizing {
    fn begin() -> Self {
        Self { outer: FINALIZING.replace(true) }
    }

    /// Whether one runs on this thread.
    pub fn is_on() -> bool {
        FINALIZING.get()
    }
}

impl Drop for Finalizing {
    fn drop(&mut self) {
        FINALIZING.set(self.outer);
    }
}

/// Reserved slots, which few objects have many of.
pub(crate) enum Slots {
    Few(u32, [Cell<JSVal>; Slots::FEW]),
    Many(Box<[Cell<JSVal>]>),
}

impl Slots {
    const FEW: usize = 3;

    fn new(count: usize) -> Self {
        match u32::try_from(count) {
            Ok(n) if count <= Self::FEW => Self::Few(n, [const { Cell::new(UNDEFINED_VALUE) }; Self::FEW]),
            _ => Self::Many(vec![Cell::new(UNDEFINED_VALUE); count].into()),
        }
    }
}

impl core::ops::Deref for Slots {
    type Target = [Cell<JSVal>];

    #[inline]
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Few(n, slots) => &slots[..*n as usize],
            Self::Many(slots) => slots,
        }
    }
}

impl ClassObject {
    pub unsafe fn ops<'a>(&self) -> Option<&'a root::JSClassOps> {
        (*self.clasp).cOps.as_ref()
    }

    /// Hooks that get an object from the collector find its data through this address: the
    /// collector does not say where the object is. See `object_data`.
    fn stand_in(&self) -> *mut root::JSObject {
        ptr::from_ref(self).cast_mut().cast::<u8>().wrapping_add(1).cast()
    }

    unsafe fn each(&self, trc: *mut root::JSTracer) {
        self.realm.trace(trc);
        for slot in &*self.slots {
            Tracer::value(trc, slot.as_ptr());
        }
        let trace = match &self.proxy {
            Some(p) => {
                Tracer::value(trc, p.private.as_ptr());
                (*p.handler).traps.trace
            }
            None => self.ops().and_then(|o| o.trace),
        };
        if let Some(trace) = trace {
            trace(trc, self.stand_in());
        }
    }
}

unsafe impl f::HostObject<'static> for ClassObject {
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

    fn find(&self, brand: TypeId) -> Option<NonNull<()>> {
        (brand == TypeId::of::<ClassObject>()).then(|| NonNull::from(self).cast())
    }

    fn find_mut(&mut self, brand: TypeId) -> Option<NonNull<()>> {
        self.find(brand)
    }
}

impl Drop for ClassObject {
    fn drop(&mut self) {
        let finalize = match &self.proxy {
            Some(p) => unsafe { (*p.handler).traps.finalize },
            None => unsafe { self.ops() }.and_then(|o| o.finalize),
        };
        if let Some(finalize) = finalize {
            let _finalizing = Finalizing::begin();
            unsafe { finalize(ptr::null_mut(), self.stand_in()) };
        }
    }
}

/// Stands for an object of a `JSClass` that has few reserved slots and nothing special: for the
/// elements and texts of a page. There are many, and scripts see few of them. The object itself is
/// made when the engine first needs it, by `to_object`; the two then live as long as each other.
///
/// The embedder's pointers to the object may be to its shell all along. The slots are only here.
#[repr(C)]
struct Shell<const SLOTS: usize> {
    /// The class, its low bits `IS_SHELL` and `HAS_OBJECT`, and in the upper 16 bits the owner, as
    /// in `Object::owner`. Objects start with a pointer instead, which never has the low bit set.
    head: Cell<usize>,
    /// The object, or until there is one its prototype, or null.
    object: Cell<*mut root::JSObject>,
    slots: [Cell<JSVal>; SLOTS],
}

const IS_SHELL: usize = 1;
const HAS_OBJECT: usize = 2;
const OWNER_SHIFT: u32 = usize::BITS - 16;

unsafe impl<const SLOTS: usize> Send for Shell<SLOTS> {}
unsafe impl<const SLOTS: usize> Sync for Shell<SLOTS> {}

impl<const SLOTS: usize> Shell<SLOTS> {
    unsafe fn alloc(
        a: &Scope,
        clasp: *const root::JSClass,
        proto: Option<Object>,
    ) -> *mut root::JSObject {
        let clasp = clasp as usize;
        assert!(clasp >> OWNER_SHIFT == 0 && clasp & (IS_SHELL | HAS_OBJECT) == 0, "a class");
        // Filled in where it is. Made elsewhere and copied, its words would be written one by one
        // and read two at once, and for that the processor waits until all that was written
        // before has reached the cache, also the new page object, whose memory is mostly not in it.
        // No collection can come in between: allocating never collects, and with the feature `whole`
        // nothing marks beside the page. Without it, look at this again, as 0 is no class.
        let shell = a.mc.alloc(Self {
            head: Cell::new(0),
            object: Cell::new(ptr::null_mut()),
            slots: [const { Cell::new(UNDEFINED_VALUE) }; SLOTS],
        });
        shell.head.set(clasp | IS_SHELL | usize::from(a.mc.owner()) << OWNER_SHIFT);
        shell.object.set(proto.map_or(ptr::null_mut(), from_object));
        shell.as_ptr().cast_mut().cast()
    }

    fn address(&self) -> *mut root::JSObject {
        ptr::from_ref(self).cast_mut().cast()
    }

    unsafe fn each(&self, trc: *mut root::JSTracer) {
        let shell = AnyShell(self.address());
        if let Some(realm) = owner_realm(shell.owner()) {
            realm.trace(trc);
        }
        Tracer::object(trc, self.object.as_ptr());
        for slot in &self.slots {
            Tracer::value(trc, slot.as_ptr());
        }
        if let Some(trace) = (*shell.class()).cOps.as_ref().and_then(|o| o.trace) {
            trace(trc, self.address());
        }
    }
}

unsafe impl<const SLOTS: usize> f::Trace for Shell<SLOTS> {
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

    /// The first slot of a page's object holds the address of what it stands for, which `finalize`
    /// frees. If it holds something else, this asks for some memory in vain.
    ///
    /// Keep it so that the slot never holds a number that a script chose: it could time then which memory was fetched.
    fn ahead_of_drop(&self) {
        if let Some(slot) = self.slots.first() {
            let native = ptr::with_exposed_provenance::<u8>(slot.get().asBits_ as usize);
            for line in 0..6 {
                f::fetch_ahead(native.wrapping_add(64 * line));
            }
        }
    }
}

impl<const SLOTS: usize> Drop for Shell<SLOTS> {
    fn drop(&mut self) {
        let clasp = AnyShell(self.address()).class();
        if let Some(finalize) = unsafe { (*clasp).cOps.as_ref() }.and_then(|o| o.finalize) {
            let _finalizing = Finalizing::begin();
            unsafe { finalize(ptr::null_mut(), self.address()) };
        }
    }
}

/// A `Shell` with any number of slots.
#[derive(Clone, Copy)]
struct AnyShell(*mut root::JSObject);

impl AnyShell {
    /// The shell that `obj` points to or that its object came out of. Layout asks this from several
    /// threads at once, which is fine: it only reads.
    #[inline]
    unsafe fn of(obj: *mut root::JSObject) -> Option<Self> {
        if obj as usize & 1 != 0 {
            None
        } else if is_shell(obj) {
            Some(Self(obj))
        } else {
            let object: Object = f::gc_from_raw(obj.cast());
            object.get().hosted().map(|p| p.cast::<Inside>().as_ref().0)
        }
    }

    /// The part that does not depend on the number of slots.
    #[inline]
    fn start(self) -> *const Shell<0> {
        self.0.cast_const().cast()
    }

    #[inline]
    fn head(self) -> usize {
        unsafe { (*self.start()).head.get() }
    }

    #[inline]
    fn class(self) -> *const root::JSClass {
        (self.head() & ((1 << OWNER_SHIFT) - 1) & !(IS_SHELL | HAS_OBJECT)) as *const _
    }

    #[inline]
    fn owner(self) -> u16 {
        (self.head() >> OWNER_SHIFT) as u16
    }

    #[inline]
    unsafe fn slots<'a>(self) -> &'a [Cell<JSVal>] {
        std::slice::from_raw_parts(self.start().add(1).cast(), slot_count(self.class()))
    }

    #[cold]
    unsafe fn make_object(self) -> *mut root::JSObject {
        let shell = &*self.start();
        let a = current().scope();
        let proto = to_object_or_none(shell.object.get());
        let object = from_object(f::Object::hosting(a.mc, self.owner(), proto, Inside(self)));
        shell.object.set(object);
        shell.head.set(self.head() | HAS_OBJECT);
        object
    }
}

/// What the page has behind `obj` if it is an object of a shell made in the realm `owner` and has the interface that
/// `info` is of a member of. Null if not, and for windows, which others may see from elsewhere.
#[inline]
pub(super) unsafe fn behind(obj: *mut root::JSObject, owner: u16, info: &root::JSJitInfo) -> *mut c_void {
    let Some(shell) = AnyShell::of(obj).filter(|shell| shell.owner() == owner) else { return ptr::null_mut() };
    let class = shell.class();
    let flags = (*class).flags;
    if flags & JSCLASS_IS_DOMJSCLASS == 0 || flags & JSCLASS_IS_GLOBAL != 0 || !misc::has_interface_of(class, info) {
        return ptr::null_mut();
    }
    let behind = shell.slots()[0].get();
    if behind.is_undefined() { ptr::null_mut() } else { behind.to_private().cast_mut() }
}

/// What the object that came out of a shell keeps: the way back.
#[repr(transparent)]
struct Inside(AnyShell);

unsafe impl Send for Inside {}
unsafe impl Sync for Inside {}

unsafe impl f::InObject for Inside {
    fn trace(&self, _: &f::Object<'_>, t: &mut f::Tracer<'_>) {
        let mut shell = self.0 .0;
        Tracer::with(t, false, |trc| unsafe { Tracer::object(trc, &mut shell) });
    }

    fn relocate(&mut self, _: &f::Object<'_>, t: &mut f::Tracer<'_>) {
        Tracer::with(t, true, |trc| unsafe { Tracer::object(trc, &mut self.0 .0) });
    }

    fn release(&mut self, _: &f::Object<'_>) {}
}

/// Whether `obj` is a shell and not an object of the engine's.
#[inline]
pub(crate) unsafe fn is_shell(obj: *mut root::JSObject) -> bool {
    *obj.cast_const().cast::<usize>() & IS_SHELL != 0
}

/// The object of the engine's for `obj`, which may be a shell.
#[inline]
pub(crate) unsafe fn out_of_shell(obj: *mut root::JSObject) -> *mut root::JSObject {
    if !is_shell(obj) {
        return obj;
    }
    let shell = AnyShell(obj);
    if shell.head() & HAS_OBJECT != 0 { (*shell.start()).object.get() } else { shell.make_object() }
}

/// `Object::owner` of `obj`, which stays in its shell.
#[inline]
pub(crate) unsafe fn object_owner(obj: *mut root::JSObject) -> u16 {
    if is_shell(obj) { AnyShell(obj).owner() } else { to_object(obj).get().owner() }
}

/// Whether objects of class `clasp` make some of their properties when asked for them.
unsafe fn makes_on_demand(clasp: *const root::JSClass) -> bool {
    (*clasp).cOps.as_ref().is_some_and(|o| {
        o.resolve.is_some() || o.newEnumerate.is_some() || o.enumerate.is_some()
    })
}

/// The number of reserved slots of an object of class `clasp`.
unsafe fn slot_count(clasp: *const root::JSClass) -> usize {
    let flags = (*clasp).flags;
    let count = (flags >> root::JSCLASS_RESERVED_SLOTS_SHIFT) & root::JSCLASS_RESERVED_SLOTS_MASK;
    let globals = if flags & root::JSCLASS_IS_GLOBAL != 0 { root::JSCLASS_GLOBAL_SLOT_COUNT } else { 0 };
    (count + globals) as usize
}

pub(crate) unsafe fn class_data(
    clasp: *const root::JSClass,
    realm: Rc<RealmData>,
    proxy: Option<ProxyPart>,
) -> f::Host<'static> {
    let slots = Slots::new(slot_count(clasp));
    f::Host::new(ClassObject { clasp, realm, slots, proxy })
}

/// The kind of an object of class `clasp` in the engine.
pub(crate) unsafe fn class_kind(
    clasp: *const root::JSClass,
    realm: Rc<RealmData>,
) -> f::ObjectKind<'static> {
    let data = class_data(clasp, realm, None);
    if makes_on_demand(clasp) {
        f::ObjectKind::Resolving { data, by: &ClassHooks }
    } else {
        f::ObjectKind::Embedded(data)
    }
}

/// The class of `obj`, if it is an object of a `JSClass`.
#[inline]
unsafe fn known_class(obj: *mut root::JSObject) -> Option<*const root::JSClass> {
    match AnyShell::of(obj) {
        Some(shell) => Some(shell.class()),
        None => object_data(obj).map(|d| d.clasp),
    }
}

/// The reserved slots of `obj`, if it is an object of a `JSClass`.
#[inline]
unsafe fn reserved<'a>(obj: *mut root::JSObject) -> Option<&'a [Cell<JSVal>]> {
    match AnyShell::of(obj) {
        Some(shell) => Some(shell.slots()),
        None => object_data(obj).map(|d| &*d.slots),
    }
}

/// The data of `obj`, if it is an object of a `JSClass` but has no `Shell`. The data stays in
/// place while the object lives, also when the object is moved.
#[inline]
pub(crate) unsafe fn object_data<'a>(obj: *mut root::JSObject) -> Option<&'a ClassObject> {
    if obj as usize & 1 != 0 {
        return Some(&*obj.cast::<u8>().wrapping_sub(1).cast());
    }
    if is_shell(obj) {
        return None;
    }
    // Layout asks this from several threads at once, so the object must not count as borrowed.
    // All data of this kind is a `ClassObject`: nothing else here makes such objects.
    Some(&*to_object(obj).get().peek_host()?.address().cast())
}

pub(crate) const fn class(name: &'static CStr, flags: u32) -> root::JSClass {
    root::JSClass {
        name: name.as_ptr(),
        flags,
        cOps: ptr::null(),
        spec: ptr::null(),
        ext: ptr::null(),
        oOps: ptr::null(),
    }
}

/// Classes of the objects the engine makes itself.
static OBJECT: root::JSClass = class(c"Object", 0);
static FUNCTION: root::JSClass = class(c"Function", 0);
static ARRAY: root::JSClass = class(c"Array", 0);

/// `js::GetObjectClass`.
pub(crate) unsafe fn object_class(obj: *mut root::JSObject) -> *const root::JSClass {
    if let Some(clasp) = known_class(obj) {
        return clasp;
    }
    let object = to_object(obj).get();
    if object.is_callable() {
        function_class(obj).unwrap_or(&FUNCTION)
    } else if object.is_array() {
        &ARRAY
    } else {
        &OBJECT
    }
}

unsafe fn new_object(
    cx: *mut root::JSContext,
    clasp: *const root::JSClass,
    proto: Option<Object>,
) -> *mut root::JSObject {
    let cx = Cx::from_raw(cx);
    let a = cx.scope();
    if clasp.is_null() {
        return from_object(f::ObjectData::ordinary(a.mc, proto, 0));
    }
    if let Some(proto) = proto {
        proto.get().settle(a.mc);
    }
    let kind = match callable_kind(a, clasp) {
        Some(kind) => kind,
        None => match slot_count(clasp) {
            1 if !makes_on_demand(clasp) => return Shell::<1>::alloc(a, clasp, proto),
            2 if !makes_on_demand(clasp) => return Shell::<2>::alloc(a, clasp, proto),
            _ => class_kind(clasp, cx.realm()),
        },
    };
    from_object(f::ObjectData { kind, proto, ..Default::default() }.alloc(a.mc))
}

/// An object of the class `clasp` that stands for `native`, whose address is in its first reserved slot: as
/// `JS_NewObjectWithGivenProto` and `JS_SetReservedSlot` in the realm of `global`, for the elements and texts of a
/// page, of which there are very many. Null, and nothing has happened, if another realm is running or if the class
/// needs more than a shell.
pub(crate) unsafe fn new_for_page(
    cx: *mut root::JSContext,
    clasp: *const root::JSClass,
    global: *mut root::JSObject,
    proto: *mut root::JSObject,
    native: *const c_void,
) -> *mut root::JSObject {
    let cx = Cx::from_raw(cx);
    let a = cx.scope();
    if !cx.runs_in_realm_of(global) {
        return ptr::null_mut();
    }
    if (*clasp).cOps.as_ref().is_some_and(|ops| ops.call.is_some() || ops.construct.is_some())
        || makes_on_demand(clasp)
    {
        return ptr::null_mut();
    }
    let proto = to_object(proto);
    let shell = match slot_count(clasp) {
        1 => {
            proto.get().settle(a.mc);
            Shell::<1>::alloc(a, clasp, Some(proto))
        },
        2 => {
            proto.get().settle(a.mc);
            Shell::<2>::alloc(a, clasp, Some(proto))
        },
        _ => return ptr::null_mut(),
    };
    AnyShell(shell).slots()[0].set(PrivateValue(native));
    shell
}

/// An object of a class of the shim's own, with as many slots as given and no prototype.
pub(crate) unsafe fn new_record(
    cx: &Cx,
    clasp: &'static root::JSClass,
    slots: Vec<JSVal>,
) -> *mut root::JSObject {
    let a = cx.scope();
    let slots = Slots::Many(slots.into_iter().map(Cell::new).collect());
    let data = ClassObject { clasp, realm: cx.realm(), slots, proxy: None };
    let kind = f::ObjectKind::Embedded(f::Host::new(data));
    from_object(f::ObjectData { kind, ..Default::default() }.alloc(a.mc))
}

pub(crate) unsafe fn JS_NewObject(
    cx: *mut root::JSContext,
    clasp: *const root::JSClass,
) -> *mut root::JSObject {
    let proto = Cx::from_raw(cx).scope().context.object_proto;
    new_object(cx, clasp, Some(proto))
}

pub(crate) unsafe fn JS_NewPlainObject(cx: *mut root::JSContext) -> *mut root::JSObject {
    JS_NewObject(cx, ptr::null())
}

pub(crate) unsafe fn JS_NewObjectWithGivenProto(
    cx: *mut root::JSContext,
    clasp: *const root::JSClass,
    proto: root::JS::Handle<*mut root::JSObject>,
) -> *mut root::JSObject {
    new_object(cx, clasp, to_object_or_none(*proto.ptr))
}

pub(crate) unsafe fn JS_NewObjectWithoutMetadata(
    cx: *mut root::JSContext,
    clasp: *const root::JSClass,
    proto: root::JS::Handle<*mut root::JSObject>,
) -> *mut root::JSObject {
    new_object(cx, clasp, to_object_or_none(*proto.ptr))
}

pub(crate) unsafe fn JS_GetReservedSlot(obj: *mut root::JSObject, index: u32, dest: *mut JSVal) {
    *dest = reserved(obj)
        .and_then(|slots| slots.get(index as usize))
        .map_or(UNDEFINED_VALUE, Cell::get);
}

pub(crate) unsafe fn JS_SetReservedSlot(obj: *mut root::JSObject, index: u32, v: *const JSVal) {
    let slots = reserved(obj).expect("reserved slot of an object without a class");
    slots[index as usize].set(*v);
}
