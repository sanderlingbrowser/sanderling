/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::UnsafeCell;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::rc::Rc;
use std::{fmt, mem, ptr};

use js::context::NoGC;
use js::gc::{Handle, Traceable as JSTraceable};
use js::jsapi::{Heap, JSObject, JSTracer};
use js::rust::GCMethods;
use malloc_size_of::{MallocSizeOf, MallocSizeOfOps};

use crate::assert::assert_in_script;
use crate::conversions::DerivedFrom;
use crate::dom::UnrootedDom;
use crate::inheritance::Castable;
use crate::reflector::{DomObject, HasPrototype, MutDomObject, PrototypeInitializer};
use crate::trace::trace_reflector;

/// A rooted value.
#[cfg_attr(crown, crown::unrooted_must_root_lint::allow_unrooted_interior)]
pub struct Root<T: StableTraceObject> {
    /// The value to root.
    value: T,
    /// List that ensures correct dynamic root ordering
    root_list: *const RootCollection,
    /// Sanderling: O(1) slot index inside `RootCollection::slots`.
    slot: u32,
}

/// Sanderling: hoisted out of generic `Root<T>::new` so it does not monomorphize per DOM type.
#[inline]
unsafe fn add_to_root_list(object: *const dyn JSTraceable) -> (*const RootCollection, u32) {
    assert_in_script();
    STACK_ROOTS.with(|root_list| {
        let slot = unsafe { root_list.root(object) };
        (root_list as *const _, slot)
    })
}

impl<T> Root<T>
where
    T: StableTraceObject + 'static,
{
    /// Create a new stack-bounded root for the provided value.
    /// It gives out references which cannot outlive this new `Root`.
    ///
    /// # Safety
    /// It must not outlive its associated `RootCollection`.
    #[inline]
    pub unsafe fn new(value: T) -> Self {
        let (root_list, slot) = unsafe { add_to_root_list(value.stable_trace_object()) };
        Root {
            value,
            root_list,
            slot,
        }
    }
}

/// `StableTraceObject` represents values that can be rooted through a stable address that will
/// not change for their whole lifetime.
/// It is an unsafe trait that requires implementors to ensure certain safety guarantees.
///
/// # Safety
///
/// Implementors of this trait must ensure that the `trace` method correctly accounts for all
/// owned and referenced objects, so that the garbage collector can accurately determine which
/// objects are still in use. Failing to adhere to this contract may result in undefined behavior,
/// such as use-after-free errors.
pub unsafe trait StableTraceObject {
    /// Returns a stable trace object which address won't change for the whole
    /// lifetime of the value.
    fn stable_trace_object(&self) -> *const dyn JSTraceable;
}

unsafe impl<T> StableTraceObject for Dom<T>
where
    T: DomObject,
{
    #[inline]
    fn stable_trace_object(&self) -> *const dyn JSTraceable {
        self.reflector()
    }
}

unsafe impl<T> StableTraceObject for MaybeUnreflectedDom<T>
where
    T: DomObject,
{
    fn stable_trace_object(&self) -> *const dyn JSTraceable {
        // The trace hook for MaybeUnreflectedDom can be called before the
        // reflector has been initialized in the contained object. Since we still
        // want to treat the fields of the object as reachable, we explicitly trace
        // the object's fields in that case. Otherwise, we only need to trace the
        // reflector so the object's trace hook will be invoked automatically.
        #[repr(transparent)]
        struct MaybeUnreflectedStackRoot<T>(T);
        unsafe impl<T> JSTraceable for MaybeUnreflectedStackRoot<T>
        where
            T: DomObject,
        {
            unsafe fn trace(&self, tracer: *mut JSTracer) {
                if self.0.reflector().get_jsobject().is_null() {
                    unsafe { self.0.trace(tracer) };
                } else {
                    unsafe { self.0.reflector().trace(tracer) }
                }
            }
        }
        unsafe { &*(self.ptr.as_ptr() as *const T as *const MaybeUnreflectedStackRoot<T>) }
    }
}

impl<T> Deref for Root<T>
where
    T: Deref + StableTraceObject,
{
    type Target = <T as Deref>::Target;

    #[inline]
    fn deref(&self) -> &Self::Target {
        assert_in_script();
        &self.value
    }
}

impl<T> Drop for Root<T>
where
    T: StableTraceObject,
{
    #[inline]
    fn drop(&mut self) {
        unsafe {
            (*self.root_list).unroot(self.slot, self.value.stable_trace_object());
        }
    }
}

impl<T: fmt::Debug + StableTraceObject> fmt::Debug for Root<T> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.value.fmt(f)
    }
}

impl<T: fmt::Debug + DomObject> fmt::Debug for Dom<T> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        (**self).fmt(f)
    }
}

/// A traced reference to a DOM object
///
/// This type is critical to making garbage collection work with the DOM,
/// but it is very dangerous; if garbage collection happens with a `Dom<T>`
/// on the stack, the `Dom<T>` can point to freed memory.
///
/// This should only be used as a field in other DOM objects.
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
#[repr(transparent)]
pub struct Dom<T> {
    ptr: ptr::NonNull<T>,
}

// Dom<T> is similar to Rc<T>, in that it's not always clear how to avoid double-counting.
// For now, we choose not to follow any such pointers.
impl<T> MallocSizeOf for Dom<T> {
    fn size_of(&self, _ops: &mut MallocSizeOfOps) -> usize {
        0
    }
}

/// Compare by pointer address
impl<T> PartialEq for Dom<T> {
    fn eq(&self, other: &Dom<T>) -> bool {
        self.ptr.as_ptr() == other.ptr.as_ptr()
    }
}

/// Compare by pointer address
impl<'a, T: DomObject> PartialEq<&'a T> for Dom<T> {
    fn eq(&self, other: &&'a T) -> bool {
        *self == Dom::from_ref(*other)
    }
}

impl<T> Eq for Dom<T> {}

/// Hashes the pointer address
impl<T> Hash for Dom<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.ptr.as_ptr().hash(state)
    }
}

impl<T> Clone for Dom<T> {
    #[inline]
    fn clone(&self) -> Self {
        assert_in_script();
        Dom { ptr: self.ptr }
    }
}

impl<T: DomObject> Dom<T> {
    /// Create a `Dom<T>` from a `&T`
    pub fn from_ref(obj: &T) -> Dom<T> {
        assert_in_script();
        Dom {
            ptr: ptr::NonNull::from(obj),
        }
    }

    /// Return a rooted version of this DOM object ([`DomRoot<T>`]) suitable for use on the stack.
    pub fn as_rooted(&self) -> DomRoot<T> {
        DomRoot::from_ref(self)
    }

    /// Return an unrooted version of this DOM object ([`UnrootedDom<T>`]) suitable for use on the
    /// stack which has the lifetime of the provided [`NoGC`] token.
    pub fn as_unrooted<'no_gc>(&self, no_gc: &'no_gc NoGC) -> UnrootedDom<'no_gc, T> {
        UnrootedDom::from_dom(self.clone(), no_gc)
    }

    pub fn as_ptr(&self) -> *const T {
        self.ptr.as_ptr()
    }
}

impl<T: DomObject> Deref for Dom<T> {
    type Target = T;

    fn deref(&self) -> &T {
        assert_in_script();
        // We can only have &Dom<T> from a rooted thing, so it's safe to deref
        // it to &T.
        unsafe { &*self.ptr.as_ptr() }
    }
}

unsafe impl<T: DomObject> JSTraceable for Dom<T> {
    unsafe fn trace(&self, tracer: *mut JSTracer) {
        let trace_info = if cfg!(debug_assertions) {
            std::any::type_name::<T>()
        } else {
            "DOM object on heap"
        };
        unsafe {
            trace_reflector(tracer, trace_info, (*self.ptr.as_ptr()).reflector());
        }
    }
}

/// A traced reference to a DOM object that may not be reflected yet.
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub struct MaybeUnreflectedDom<T> {
    ptr: ptr::NonNull<T>,
}

impl<T> MaybeUnreflectedDom<T>
where
    T: DomObject + PrototypeInitializer + HasPrototype,
{
    /// Create a new MaybeUnreflectedDom value from the given boxed DOM object.
    pub fn from_box(mut value: Box<T>) -> Self {
        value.set_proto_id(T::PROTOTYPE_ID);
        Self {
            ptr: Box::leak(value).into(),
        }
    }

    /// Create a new MaybeUnreflectedDom value from the given RCed DOM object.
    pub fn from_rc(mut value: Rc<T>) -> Self {
        Rc::get_mut(&mut value)
            .expect("Could not set reflector")
            .set_proto_id(T::PROTOTYPE_ID);
        Self {
            ptr: ptr::NonNull::new(Rc::into_raw(value) as *mut T).unwrap(),
        }
    }
}

impl<T> Root<MaybeUnreflectedDom<T>>
where
    T: DomObject,
{
    pub fn as_ptr(&self) -> *const T {
        self.value.ptr.as_ptr()
    }
}

impl<T> Root<MaybeUnreflectedDom<T>>
where
    T: MutDomObject,
{
    /// Treat the given JS object as the reflector of this unreflected object.
    ///
    /// # Safety
    /// obj must point to a valid, non-null JS object.
    #[inline]
    pub unsafe fn reflect_with(self, obj: *mut JSObject) -> DomRoot<T> {
        let ptr = self.as_ptr();
        let root_list = self.root_list;
        let slot = self.slot;
        let old_trace = self.value.stable_trace_object();
        // SAFETY: `self` remains rooted while initializing the reflector.
        unsafe { (&*ptr).init_reflector::<T>(obj) };
        let new_trace: *const dyn JSTraceable = unsafe { (&*ptr).reflector() };
        // Sanderling: replace the `MaybeUnreflectedDom` stack-root entry in-place in O(1)
        // using its recorded slot index instead of popping and re-pushing via TLS.
        unsafe { (*root_list).replace_root(slot, old_trace, new_trace) };
        mem::forget(self);
        Root {
            value: Dom::from_ref(unsafe { &*ptr }),
            root_list,
            slot,
        }
    }
}

/// A rooted reference to a DOM object.
pub type DomRoot<T> = Root<Dom<T>>;

impl<T: Castable> DomRoot<T> {
    /// Cast a DOM object root upwards to one of the interfaces it derives from.
    #[inline]
    pub fn upcast<U>(root: DomRoot<T>) -> DomRoot<U>
    where
        U: Castable,
        T: DerivedFrom<U>,
    {
        let root = mem::ManuallyDrop::new(root);
        Root {
            value: Dom {
                ptr: root.value.ptr.cast::<U>(),
            },
            root_list: root.root_list,
            slot: root.slot,
        }
    }

    /// Cast a DOM object root downwards to one of the interfaces it might implement.
    #[inline]
    pub fn downcast<U>(root: DomRoot<T>) -> Option<DomRoot<U>>
    where
        U: DerivedFrom<T>,
    {
        if root.is::<U>() {
            let root = mem::ManuallyDrop::new(root);
            Some(Root {
                value: Dom {
                    ptr: root.value.ptr.cast::<U>(),
                },
                root_list: root.root_list,
                slot: root.slot,
            })
        } else {
            None
        }
    }
}

impl<T: DomObject> DomRoot<T> {
    /// Generate a new root from a reference
    #[inline]
    pub fn from_ref(unrooted: &T) -> DomRoot<T> {
        unsafe { DomRoot::new(Dom::from_ref(unrooted)) }
    }

    /// Create a traced version of this rooted object.
    ///
    /// # Safety
    ///
    /// This should never be used to create on-stack values. Instead these values should always
    /// end up as members of other DOM objects.
    pub fn as_traced(&self) -> Dom<T> {
        Dom::from_ref(self)
    }

    /// Return an unrooted version of this DOM object ([`UnrootedDom<T>`]) suitable for use on the
    /// stack which has the lifetime of the provided [`NoGC`] token.
    pub fn as_unrooted<'no_gc>(&self, no_gc: &'no_gc NoGC) -> UnrootedDom<'no_gc, T> {
        self.value.as_unrooted(no_gc)
    }
}

impl<T> MallocSizeOf for DomRoot<T>
where
    T: DomObject + MallocSizeOf,
{
    fn size_of(&self, _ops: &mut MallocSizeOfOps) -> usize {
        0
    }
}

impl<T> PartialEq for DomRoot<T>
where
    T: DomObject,
{
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl<T: DomObject> Eq for DomRoot<T> {}

impl<T: DomObject> Hash for DomRoot<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.value.hash(state);
    }
}

impl<T> Clone for DomRoot<T>
where
    T: DomObject,
{
    fn clone(&self) -> DomRoot<T> {
        DomRoot::from_ref(self)
    }
}

unsafe impl<T> JSTraceable for DomRoot<T>
where
    T: DomObject,
{
    unsafe fn trace(&self, _: *mut JSTracer) {
        // Already traced.
    }
}

/// Sanderling: O(1) indexed slot storage with LIFO fast path and freelist for non-LIFO drops
/// (such as FIFO `Vec<DomRoot<T>>` drops). `Option<NonNull<dyn JSTraceable>>` uses niche
/// optimization and stays 16 bytes, matching `*const dyn JSTraceable`.
struct RootSlots {
    slots: Vec<Option<ptr::NonNull<dyn JSTraceable>>>,
    free: Vec<u32>,
}

/// A rooting mechanism for reflectors on the stack.
/// LIFO is not required.
///
/// See also [*Exact Stack Rooting - Storing a GCPointer on the CStack*][cstack].
///
/// [cstack]: https://developer.mozilla.org/en-US/docs/Mozilla/Projects/SpiderMonkey/Internals/GC/Exact_Stack_Rooting
pub struct RootCollection {
    roots: UnsafeCell<RootSlots>,
}

impl RootCollection {
    /// Create an empty collection of roots
    #[expect(clippy::new_without_default)]
    pub fn new() -> RootCollection {
        const {
            assert!(
                mem::size_of::<Option<ptr::NonNull<dyn JSTraceable>>>()
                    == mem::size_of::<*const dyn JSTraceable>()
            );
        }
        RootCollection {
            roots: UnsafeCell::new(RootSlots {
                slots: Vec::with_capacity(256),
                free: Vec::new(),
            }),
        }
    }

    /// Starts tracking a trace object and returns its O(1) slot index.
    #[inline]
    unsafe fn root(&self, object: *const dyn JSTraceable) -> u32 {
        assert_in_script();
        debug_assert!(!(object as *const ()).is_null());
        // SAFETY: `StableTraceObject` implementations always return non-null pointers.
        let ptr = unsafe { ptr::NonNull::new_unchecked(object.cast_mut()) };
        let inner = unsafe { &mut *self.roots.get() };
        // Sanderling: O(1) LIFO fast path when no freelist holes exist and capacity is available;
        // reuses freelist slots inline in O(1), keeping `Vec` growth cold.
        if inner.free.is_empty() {
            let len = inner.slots.len();
            if len < inner.slots.capacity() {
                debug_assert!(len <= u32::MAX as usize);
                // SAFETY: `len < inner.slots.capacity()`, so `as_mut_ptr().add(len)` is valid
                // for writes and `len + 1 <= inner.slots.capacity()`.
                unsafe {
                    inner.slots.as_mut_ptr().add(len).write(Some(ptr));
                    inner.slots.set_len(len + 1);
                }
                return len as u32;
            }
            return Self::root_grow(inner, ptr);
        }
        // SAFETY: `inner.free` is non-empty, and every freelist index is in bounds of `slots`.
        let idx = unsafe { inner.free.pop().unwrap_unchecked() };
        debug_assert!(inner.slots[idx as usize].is_none());
        unsafe { *inner.slots.get_unchecked_mut(idx as usize) = Some(ptr) };
        idx
    }

    #[cold]
    #[inline(never)]
    fn root_grow(inner: &mut RootSlots, ptr: ptr::NonNull<dyn JSTraceable>) -> u32 {
        let idx = inner.slots.len();
        assert!(
            idx <= u32::MAX as usize,
            "RootCollection exceeded u32::MAX slots"
        );
        inner.slots.push(Some(ptr));
        idx as u32
    }

    /// Sanderling: replaces an existing tracked trace object in-place in O(1) by slot index.
    #[inline]
    unsafe fn replace_root(
        &self,
        slot: u32,
        _old_object: *const dyn JSTraceable,
        new_object: *const dyn JSTraceable,
    ) {
        assert_in_script();
        debug_assert!(!(new_object as *const ()).is_null());
        let inner = unsafe { &mut *self.roots.get() };
        let idx = slot as usize;
        debug_assert!(idx < inner.slots.len(), "Root slot out of bounds");
        debug_assert!(
            inner.slots[idx].is_some_and(|p| ptr::addr_eq(
                p.as_ptr() as *const (),
                _old_object as *const ()
            )),
            "Can't replace a root that was never rooted!"
        );
        // SAFETY: `new_object` is non-null and `idx` is this live root's valid slot.
        let ptr = unsafe { ptr::NonNull::new_unchecked(new_object.cast_mut()) };
        unsafe { *inner.slots.get_unchecked_mut(idx) = Some(ptr) };
    }

    /// Stops tracking a trace object at its O(1) slot index.
    #[inline]
    unsafe fn unroot(&self, slot: u32, _object: *const dyn JSTraceable) {
        assert_in_script();
        let inner = unsafe { &mut *self.roots.get() };
        let idx = slot as usize;
        let len = inner.slots.len();
        debug_assert!(idx < len, "Root slot out of bounds");
        debug_assert!(
            inner.slots[idx].is_some_and(|p| ptr::addr_eq(
                p.as_ptr() as *const (),
                _object as *const ()
            )),
            "Can't remove a root that was never rooted!"
        );
        // Sanderling: LIFO fast path pops the top slot without touching the freelist.
        if idx + 1 == len {
            // SAFETY: `idx < len`, so `idx == len - 1` is a valid new length.
            unsafe { inner.slots.set_len(idx) };
            if !inner.free.is_empty() && inner.free.len() == idx {
                Self::clear_empty(inner);
            }
            return;
        }
        Self::unroot_non_lifo(inner, slot);
    }

    #[inline(never)]
    fn unroot_non_lifo(inner: &mut RootSlots, slot: u32) {
        let idx = slot as usize;
        // SAFETY: caller verified `idx < inner.slots.len()` and `idx + 1 != inner.slots.len()`.
        unsafe { *inner.slots.get_unchecked_mut(idx) = None };
        let free_len = inner.free.len();
        // Sanderling: if clearing this slot leaves zero live roots, reset both vectors so
        // holes never accumulate across turns.
        if free_len + 1 == inner.slots.len() {
            Self::clear_empty_non_lifo(inner);
            return;
        }
        if free_len < inner.free.capacity() {
            // SAFETY: `free_len < inner.free.capacity()`.
            unsafe {
                inner.free.as_mut_ptr().add(free_len).write(slot);
                inner.free.set_len(free_len + 1);
            }
        } else {
            Self::push_free_slow(&mut inner.free, slot);
        }
    }

    #[cold]
    #[inline(never)]
    fn clear_empty(inner: &mut RootSlots) {
        debug_assert_eq!(inner.free.len(), inner.slots.len());
        inner.slots.clear();
        inner.free.clear();
    }

    #[cold]
    #[inline(never)]
    fn clear_empty_non_lifo(inner: &mut RootSlots) {
        debug_assert_eq!(inner.free.len() + 1, inner.slots.len());
        inner.slots.clear();
        inner.free.clear();
    }

    #[cold]
    #[inline(never)]
    fn push_free_slow(free: &mut Vec<u32>, slot: u32) {
        free.push(slot);
    }

    /// Traces all live stack roots in this collection.
    ///
    /// # Safety
    /// `tracer` must point to a valid, non-null JS tracer object.
    unsafe fn trace(&self, tracer: *mut JSTracer) {
        let inner = unsafe { &*self.roots.get() };
        for slot in &inner.slots {
            if let Some(root) = *slot {
                unsafe {
                    (*root.as_ptr()).trace(tracer);
                }
            }
        }
    }
}

thread_local!(static STACK_ROOTS: RootCollection =  RootCollection::new());

/// SM Callback that traces the rooted reflectors
///
/// # Safety
/// tracer must point to a valid, non-null JS tracer object.
pub unsafe fn trace_roots(tracer: *mut JSTracer) {
    trace!("tracing stack roots");
    STACK_ROOTS.with(|collection| {
        unsafe { collection.trace(tracer) };
    });
}

/// Get a slice of references to DOM objects.
pub trait DomSlice<T>
where
    T: JSTraceable + DomObject,
{
    /// Returns the slice of `T` references.
    fn as_ref_slice(&self) -> &[&T];
}

impl<T> DomSlice<T> for [Dom<T>]
where
    T: JSTraceable + DomObject,
{
    #[inline]
    fn as_ref_slice(&self) -> &[&T] {
        let _ = mem::transmute::<Dom<T>, &T>;
        unsafe { &*(self as *const [Dom<T>] as *const [&T]) }
    }
}

/// Returns a handle to a Heap member of a reflected DOM object.
/// The provided callback acts as a projection of the rooted-ness of
/// the provided DOM object; it must return a reference to a Heap
/// member of the DOM object.
pub fn rooted_heap_handle<'a, T: DomObject, U: GCMethods + Copy>(
    object: &'a T,
    f: impl Fn(&'a T) -> &'a Heap<U>,
) -> Handle<'a, U> {
    // SAFETY: Heap::handle is safe to call when the Heap is a member
    //   of a rooted object. Our safety invariants for DOM objects
    //   ensure that a &T is obtained via a root of T.
    unsafe { Handle::from_raw(f(object).handle()) }
}
