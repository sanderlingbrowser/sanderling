use core::cell::UnsafeCell;
use core::fmt;
use core::mem::ManuallyDrop;
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;

pub use j8macros::Collect;
pub use paragc::{Brand, Heap, Tlab, Trace, Tracer};

use crate::Value;

pub type ScopeLocal<'scope, T> = paragc::ScopeLocal<'scope, 'scope, T>;

pub type Slot<'scope, T> = paragc::Slot<'scope, 'scope, T>;

pub type WordSlot<'scope> = paragc::WordSlot<'scope, 'scope>;

pub type GcScope<'scope> = paragc::Scope<'scope, 'scope>;

pub type Handle<'scope, T> = paragc::Handle<'scope, 'scope, T>;

pub type HandleSlot<'scope, T> = paragc::HandleSlot<'scope, 'scope, T>;

pub type ScopeGlobal<'i, B> = paragc::ScopeGlobal<'i, 'i, B>;

pub type Weak<'i, B> = paragc::Weak<'i, B>;

pub(crate) unsafe fn rebrand<From, To>(v: From) -> To {
    const { assert!(size_of::<From>() == size_of::<To>()) };
    let v = ManuallyDrop::new(v);
    unsafe { core::ptr::read(core::ptr::from_ref::<From>(&v).cast::<To>()) }
}

pub(crate) unsafe fn rebrand_ref<From, To>(v: &From) -> &To {
    unsafe { &*core::ptr::from_ref(v).cast::<To>() }
}

#[inline]
pub unsafe fn gc_from_raw<'scope, T>(ptr: *const T) -> ScopeLocal<'scope, T> {
    unsafe { ScopeLocal::from_raw(ptr) }
}

pub struct Mutation<'scope> {
    m: NonNull<GcScope<'scope>>,
    generation: core::cell::Cell<u64>,
    pending: core::cell::Cell<Option<Value<'scope>>>,
    rethrown: core::cell::Cell<bool>,
    owner: core::cell::Cell<u16>,
}

impl<'scope> Mutation<'scope> {
    pub unsafe fn new(m: &GcScope<'scope>, generation: u64) -> Self {
        Self { m: NonNull::from(m), generation: core::cell::Cell::new(generation), pending: core::cell::Cell::new(None), rethrown: core::cell::Cell::new(false), owner: core::cell::Cell::new(0) }
    }

    #[inline]
    pub fn owner(&self) -> u16 {
        self.owner.get()
    }

    /// Marks the objects made from now on, for the embedder to tell apart what belongs to whom.
    pub fn set_owner(&self, owner: u16) {
        self.owner.set(owner);
    }

    pub fn raise(&self, v: Value<'scope>) -> crate::Error {
        self.pending.set(Some(v));
        self.rethrown.set(false);
        crate::Error::Exception
    }

    pub fn rethrow(&self, v: Value<'scope>) -> crate::Error {
        self.pending.set(Some(v));
        self.rethrown.set(true);
        crate::Error::Exception
    }

    pub fn rethrown(&self) -> bool {
        self.rethrown.get()
    }

    pub fn take_exception(&self) -> Option<Value<'scope>> {
        self.pending.take()
    }

    pub fn exception(&self) -> Option<Value<'scope>> {
        self.pending.get()
    }

    #[inline]
    pub fn gc_scope(&self) -> &'scope GcScope<'scope> {
        unsafe { self.m.as_ref() }
    }

    #[inline]
    pub fn alloc<T: Trace + 'scope>(&self, v: T) -> ScopeLocal<'scope, T> {
        self.gc_scope().alloc(v)
    }

    #[cfg(all(target_os = "linux", feature = "crossheap"))]
    #[inline]
    pub(crate) fn alloc_shareable<T: Trace + paragc::Shared + 'scope>(&self, v: T) -> ScopeLocal<'scope, T> {
        self.gc_scope().alloc_shared(v)
    }

    #[cfg(not(all(target_os = "linux", feature = "crossheap")))]
    #[inline]
    pub(crate) fn alloc_shareable<T: Trace + 'scope>(&self, v: T) -> ScopeLocal<'scope, T> {
        self.gc_scope().alloc(v)
    }

    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation.get()
    }

    /// The number of the isolate, which no other one of the program has or had.
    pub fn isolate(&self) -> u64 {
        self.generation.get() >> crate::Isolate::GENERATION_BITS
    }

    fn collected(&self) {
        self.generation.set(self.generation.get() + 1);
        crate::values::moved();
    }

    /// What is in the heap at the addresses that `each` hands over stays there, though that does not keep it alive.
    ///
    /// # Safety
    /// As for [`paragc::Scope::keep_in_place`]: all of it is alive, and only full collections run.
    pub unsafe fn keep_in_place(&self, each: impl Fn(&mut dyn FnMut(*const u8)) + 'static) {
        unsafe { self.gc_scope().keep_in_place(Some(alloc::boxed::Box::new(each))) };
    }

    /// See [`paragc::Scope::keep_words`].
    pub fn keep_words(&self, words: paragc::Words) {
        self.gc_scope().keep_words(words);
    }

    /// See [`paragc::Scope::places`].
    pub fn places(&self) -> paragc::Places {
        self.gc_scope().places()
    }

    pub unsafe fn collect_full_here(&self) {
        unsafe { (*self.m.as_ptr()).collect() };
        self.collected();
    }

    /// As [`Mutation::collect_full_here`], for a collection that was due: it keeps memory for the next one.
    pub unsafe fn collect_whole_here(&self) {
        unsafe { (*self.m.as_ptr()).collect_due() };
        self.collected();
    }

    /// As [`Mutation::collect_full_here`]; what is free afterwards goes back to the system.
    pub unsafe fn shrink_here(&self) {
        unsafe { (*self.m.as_ptr()).shrink() };
        self.collected();
    }

    /// As [`Mutation::collect_here`], but never only the young objects.
    pub unsafe fn collect_all_if_needed(&self) -> bool {
        let due = self.gc_scope().taken_since_collection() >= self.gc_scope().collect_threshold();
        if due {
            unsafe { (*self.m.as_ptr()).collect_due() };
            self.collected();
        }
        due
    }

    pub unsafe fn collect_here(&self) -> bool {
        let collected = unsafe { (*self.m.as_ptr()).collect_if_needed() };
        if collected {
            self.collected();
        }
        collected
    }

    pub fn stash<'i, B: Brand>(&self, v: ScopeLocal<'scope, B::Of<'scope, 'scope>>) -> ScopeGlobal<'i, B> {
        let g: paragc::ScopeGlobal<'scope, 'scope, B> = self.gc_scope().scope_out(v);
        unsafe { rebrand(g) }
    }

    pub fn fetch<B: Brand>(&self, g: &ScopeGlobal<'_, B>) -> ScopeLocal<'scope, B::Of<'scope, 'scope>> {
        let g: &paragc::ScopeGlobal<'scope, 'scope, B> = unsafe { rebrand_ref(g) };
        self.gc_scope().scope_in(g)
    }

    pub fn weak<'i, B: Brand>(&self, v: ScopeLocal<'scope, B::Of<'scope, 'scope>>) -> Weak<'i, B> {
        let w: paragc::Weak<'scope, B> = self.gc_scope().weak(v);
        unsafe { rebrand(w) }
    }

    pub fn upgrade<B: Brand>(&self, w: &Weak<'_, B>) -> Option<ScopeLocal<'scope, B::Of<'scope, 'scope>>> {
        let w: &paragc::Weak<'scope, B> = unsafe { rebrand_ref(w) };
        self.gc_scope().upgrade(w)
    }
}

pub struct Erased(());

impl core::fmt::Debug for Erased {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Erased")
    }
}

unsafe impl Trace for Erased {
    fn trace(&self, _: &mut Tracer<'_>) {}

    fn relocate(&mut self, _: &mut Tracer<'_>) {}
}

#[inline]
pub(crate) fn erase<T>(g: ScopeLocal<'_, T>) -> ScopeLocal<'_, Erased> {
    unsafe { gc_from_raw(g.as_ptr().cast()) }
}

#[derive(Default)]
#[repr(transparent)]
pub struct IsoCell<T>(core::cell::Cell<T>);

unsafe impl<T: Copy> Sync for IsoCell<T> {}

unsafe impl<T: Copy> Send for IsoCell<T> {}

impl<T: Copy> IsoCell<T> {
    pub const fn new(v: T) -> Self {
        Self(core::cell::Cell::new(v))
    }

    #[inline]
    pub fn get(&self) -> T {
        self.0.get()
    }

    #[inline]
    pub fn set(&self, v: T) {
        self.0.set(v);
    }

    #[inline]
    pub fn get_mut(&mut self) -> &mut T {
        self.0.get_mut()
    }

    /// Where the value is, for machine code that reads and writes it in place.
    #[inline]
    pub const fn as_ptr(&self) -> *mut T {
        self.0.as_ptr()
    }
}

unsafe impl<T: Copy + Send + 'static> Trace for IsoCell<T> {
    const NO_EDGES: bool = true;
    fn trace(&self, _: &mut Tracer<'_>) {}
}

impl<T: Copy + fmt::Debug> fmt::Debug for IsoCell<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.get(), f)
    }
}

/// When a [`Snap`] was made. One from before the last collection is not written, but replaced by a copy: a young collection looks only into new ones.
#[cfg(not(feature = "whole"))]
struct Age {
    generation: u64,
    moved: IsoCell<bool>,
}

#[cfg(not(feature = "whole"))]
impl Age {
    #[inline]
    fn new(mc: &Mutation<'_>) -> Self {
        Self { generation: mc.generation(), moved: IsoCell::new(false) }
    }

    #[inline]
    fn is_old(&self, mc: &Mutation<'_>) -> bool {
        self.generation != mc.generation()
    }

    #[inline]
    fn moved(&self) -> bool {
        self.moved.get()
    }

    #[inline]
    fn leave(&self) {
        self.moved.set(true);
    }
}

/// Every collection looks into every [`Snap`].
#[cfg(feature = "whole")]
struct Age;

#[cfg(feature = "whole")]
impl Age {
    #[inline]
    fn new(_: &Mutation<'_>) -> Self {
        Self
    }

    #[inline]
    fn is_old(&self, _: &Mutation<'_>) -> bool {
        false
    }

    #[inline]
    fn moved(&self) -> bool {
        false
    }

    #[inline]
    fn leave(&self) {}
}

#[repr(C)]
struct Snap<T> {
    age: Age,
    /// How often it is borrowed, or [`WRITING`], plus sticky [`WRITTEN`].
    state: IsoCell<usize>,
    data: UnsafeCell<ManuallyDrop<T>>,
}

unsafe impl<T: Send + Sync> Sync for Snap<T> {}

impl<T> Drop for Snap<T> {
    #[inline]
    fn drop(&mut self) {
        if core::mem::needs_drop::<T>() && !self.age.moved() {
            unsafe { ManuallyDrop::drop(self.data.get_mut()) };
        }
    }
}

unsafe impl<T: Trace> Trace for Snap<T> {
    const NO_EDGES: bool = T::NO_EDGES;

    #[inline]
    fn trace(&self, t: &mut Tracer<'_>) {
        if !self.age.moved() {
            unsafe { &*self.data.get() }.trace(t);
        }
    }

    #[inline]
    fn relocate(&mut self, t: &mut Tracer<'_>) {
        if !self.age.moved() {
            self.data.get_mut().relocate(t);
        }
    }

    // Sanderling: fold drop-free `T` to `false` at compile time and inline directly into
    // `paragc::Header::owns_as` so GC sweep avoids an extra call per dead `Snap<ObjectState>`.
    #[expect(clippy::inline_always, reason = "called via paragc::Header::owns_as on every dead GcCell during GC sweep")]
    #[inline(always)]
    fn owns(&self) -> bool {
        core::mem::needs_drop::<T>() && !self.age.moved() && unsafe { &*self.data.get() }.owns()
    }
}

const WRITING: usize = 1 << (usize::BITS - 1);
/// Sanderling: sticky bit set by mutable borrows so `ClearKeptObjects` can skip untouched realms in O(1).
const WRITTEN: usize = 1 << (usize::BITS - 2);

#[repr(C)]
pub struct GcCell<'scope, T> {
    snap: Slot<'scope, Snap<T>>,
}

#[cfg(all(target_os = "linux", feature = "crossheap"))]
unsafe impl<T: Send + Sync> paragc::Shared for GcCell<'_, T> {
    fn edges(map: &mut paragc::EdgeMap, at: u32) {
        <Slot<'_, Snap<T>> as paragc::Shared>::edges(map, at + paragc::EdgeMap::offset(core::mem::offset_of!(GcCell<'static, ()>, snap)));
    }
}

impl<T> GcCell<'_, T> {
    /// Where the reference to the value is, and how far after what that refers to the value itself is.
    pub(crate) const SNAP: usize = core::mem::offset_of!(Self, snap);
    pub(crate) const VALUE: usize = core::mem::offset_of!(Snap<T>, data);
}

impl<'scope, T: Trace + 'scope> GcCell<'scope, T> {
    pub fn new(mc: &Mutation<'scope>, t: T) -> Self {
        Self { snap: Slot::from(Self::snap(mc, t, 0)) }
    }

    pub fn empty() -> Self {
        Self { snap: Slot::default() }
    }

    #[inline]
    fn snap(mc: &Mutation<'scope>, t: T, state: usize) -> ScopeLocal<'scope, Snap<T>> {
        mc.alloc(Snap { age: Age::new(mc), state: IsoCell::new(state), data: UnsafeCell::new(ManuallyDrop::new(t)) })
    }

    /// Where the value is, which is that of `init` if there was none, whether or not it is borrowed.
    pub(crate) fn place_or(&self, mc: &Mutation<'scope>, init: impl FnOnce() -> T) -> *const T {
        let snap = self.snap.get().unwrap_or_else(|| {
            let snap = Self::snap(mc, init(), 0);
            self.snap.set(mc.gc_scope(), Some(snap));
            snap
        });
        snap.get().data.get().cast_const().cast()
    }

    /// Where the value is, if there is one, whether or not it is borrowed.
    pub(crate) fn place(&self) -> Option<*const T> {
        self.snap.get().map(|snap| snap.get().data.get().cast_const().cast())
    }

    #[inline]
    pub(crate) fn has_value(&self) -> bool {
        self.snap.get().is_some()
    }

    /// Sanderling: returns true if this cell has been mutably borrowed since creation or the last [`Self::clear_written`].
    #[inline]
    pub fn was_written(&self) -> bool {
        self.snap.get().is_some_and(|snap| snap.get().state.get() & WRITTEN != 0)
    }

    /// Sanderling: resets the sticky [`WRITTEN`] flag when no mutable borrow is active.
    #[inline]
    pub fn clear_written(&self) {
        if let Some(snap) = self.snap.get() {
            let state = &snap.get().state;
            debug_assert!(state.get() & WRITING == 0);
            state.set(state.get() & !WRITTEN);
        }
    }

    #[inline]
    fn current(&self) -> ScopeLocal<'scope, Snap<T>> {
        self.snap.get().expect("borrowed an empty GcCell (check has_value first)")
    }

    /// The value, without noting that it is borrowed, so that several threads can read it at once.
    ///
    /// # Safety
    /// It is not borrowed mutably, and nothing is collected, while the reference is used.
    #[inline]
    pub unsafe fn peek(&self) -> Option<&T> {
        self.snap.get().map(|snap| unsafe { &**(*snap.as_ptr()).data.get() })
    }

    #[inline]
    pub fn try_borrow(&self) -> Option<CellRef<'_, T>> {
        let snap = self.current().get();
        let s = snap.state.get();
        if s & WRITING != 0 {
            return None;
        }
        snap.state.set(s + 1);
        Some(CellRef { state: &snap.state, data: unsafe { &*snap.data.get() } })
    }

    #[inline]
    pub fn borrow(&self) -> CellRef<'_, T> {
        self.try_borrow().expect("GcCell already mutably borrowed")
    }

    #[inline]
    pub fn try_borrow_mut<'c>(&'c self, mc: &Mutation<'scope>) -> Option<CellMut<'c, T>> {
        self.try_borrow_mut_or(mc, || unreachable!("borrowed an empty GcCell mutably without an initial value"))
    }

    #[inline]
    pub(crate) fn try_borrow_mut_or<'c>(&'c self, mc: &Mutation<'scope>, init: impl FnOnce() -> T) -> Option<CellMut<'c, T>> {
        let Some(mut snap) = self.snap.get() else {
            let snap = Self::snap(mc, init(), WRITING | WRITTEN);
            self.snap.set(mc.gc_scope(), Some(snap));
            let snap = snap.get();
            return Some(CellMut { state: &snap.state, data: unsafe { &mut *snap.data.get() } });
        };
        if snap.state.get() & !WRITTEN != 0 {
            return None;
        }
        snap.state.set(WRITING | WRITTEN);
        if snap.age.is_old(mc) {
            let data = unsafe { ManuallyDrop::take(&mut *snap.data.get()) };
            snap.age.leave();
            snap = Self::snap(mc, data, WRITING | WRITTEN);
            self.snap.set(mc.gc_scope(), Some(snap));
        }
        let snap = snap.get();
        Some(CellMut { state: &snap.state, data: unsafe { &mut *snap.data.get() } })
    }

    #[inline]
    pub fn borrow_mut<'c>(&'c self, mc: &Mutation<'scope>) -> CellMut<'c, T> {
        self.try_borrow_mut(mc).expect("GcCell already borrowed")
    }

    #[inline]
    pub fn get_mut(&mut self) -> &mut T {
        let snap = self.current();
        let snap = snap.get();
        snap.state.set(snap.state.get() | WRITTEN);
        unsafe { &mut *snap.data.get() }
    }
}

unsafe impl<'scope, T: Trace + 'scope> Trace for GcCell<'scope, T> {
    fn trace(&self, t: &mut Tracer<'_>) {
        self.snap.trace(t);
    }

    fn relocate(&mut self, t: &mut Tracer<'_>) {
        self.snap.relocate(t);
    }
}

impl<'scope, T: Trace + fmt::Debug + 'scope> fmt::Debug for GcCell<'scope, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.has_value() {
            return f.write_str("GcCell(<empty>)");
        }
        match self.try_borrow() {
            Some(r) => fmt::Debug::fmt(&*r, f),
            None => f.write_str("GcCell(<borrowed>)"),
        }
    }
}

pub struct CellRef<'c, T> {
    state: &'c IsoCell<usize>,
    data: &'c T,
}

impl<T> Deref for CellRef<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        self.data
    }
}

impl<T> Drop for CellRef<'_, T> {
    #[inline]
    fn drop(&mut self) {
        self.state.set(self.state.get() - 1);
    }
}

pub struct CellMut<'c, T> {
    state: &'c IsoCell<usize>,
    data: &'c mut T,
}

impl<T> Deref for CellMut<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        self.data
    }
}

impl<T> DerefMut for CellMut<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        self.data
    }
}

impl<T> Drop for CellMut<'_, T> {
    #[inline]
    fn drop(&mut self) {
        self.state.set(WRITTEN);
    }
}

#[repr(transparent)]
pub struct ValueCell<'scope>(WordSlot<'scope>);

#[cfg(all(target_os = "linux", feature = "crossheap"))]
unsafe impl paragc::Shared for ValueCell<'_> {
    fn edges(map: &mut paragc::EdgeMap, at: u32) {
        <WordSlot<'_> as paragc::Shared>::edges(map, at);
    }
}

#[cfg(all(target_os = "linux", feature = "crossheap"))]
unsafe impl<T: paragc::Shared + Copy + Send> paragc::Shared for IsoCell<T> {
    const NO_EDGES: bool = T::NO_EDGES;

    fn edges(map: &mut paragc::EdgeMap, at: u32) {
        T::edges(map, at);
    }
}

impl<'scope> ValueCell<'scope> {
    pub fn new(v: Value<'scope>) -> Self {
        Self(WordSlot::new(v.bits()))
    }

    /// New cells with these values.
    #[inline]
    pub(crate) fn full<const N: usize>(values: &[Value<'scope>; N]) -> [Self; N] {
        #[cfg(feature = "whole")]
        // SAFETY: a cell is the bits of its value then.
        unsafe {
            const { assert!(size_of::<[Self; N]>() == size_of::<[Value<'scope>; N]>()) };
            core::mem::transmute_copy(values)
        }
        #[cfg(not(feature = "whole"))]
        values.map(Self::new)
    }

    /// Adds the values of `cells`, which only this thread writes to, to `out`.
    #[inline]
    pub(crate) fn read(cells: &[Self], out: &mut alloc::vec::Vec<Value<'scope>>) {
        #[cfg(feature = "whole")]
        // SAFETY: as above, and nobody writes to them meanwhile.
        out.extend_from_slice(unsafe { core::slice::from_raw_parts(cells.as_ptr().cast::<Value<'scope>>(), cells.len()) });
        #[cfg(not(feature = "whole"))]
        out.extend(cells.iter().map(Self::get));
    }

    #[inline]
    pub fn get(&self) -> Value<'scope> {
        unsafe { Value::from_bits(self.0.get()) }
    }

    #[inline]
    pub fn set(&self, mc: &Mutation<'scope>, v: Value<'scope>) {
        self.0.set(mc.gc_scope(), v.bits());
    }

    pub fn set_mut(&mut self, v: Value<'scope>) {
        self.0.set_mut(v.bits());
    }
}

unsafe impl Trace for ValueCell<'_> {
    fn trace(&self, t: &mut Tracer<'_>) {
        self.0.trace(t);
    }

    fn relocate(&mut self, t: &mut Tracer<'_>) {
        self.0.relocate(t);
    }
}

impl fmt::Debug for ValueCell<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.get(), f)
    }
}

pub struct Cow<'scope, T>(Slot<'scope, T>);

impl<'scope, T: Trace + 'scope> Cow<'scope, T> {
    pub fn new(mc: &Mutation<'scope>, t: T) -> Self {
        Self(Slot::from(mc.alloc(t)))
    }

    pub fn get(&self) -> &'scope T {
        self.0.get().expect("a Cow always holds a value").get()
    }

    pub fn update_with<R>(&self, mc: &Mutation<'scope>, mut f: impl FnMut(&T) -> (T, R)) -> R {
        let mut cur = self.0.get();
        loop {
            let (next, r) = f(cur.expect("a Cow always holds a value").get());
            match self.0.compare_exchange(mc.gc_scope(), cur, Some(mc.alloc(next))) {
                Ok(_) => return r,
                Err(now) => cur = now,
            }
        }
    }

    pub fn update(&self, mc: &Mutation<'scope>, mut f: impl FnMut(&T) -> T) {
        self.update_with(mc, |t| (f(t), ()));
    }

    pub fn set(&self, mc: &Mutation<'scope>, t: T) {
        self.0.set(mc.gc_scope(), Some(mc.alloc(t)));
    }
}

unsafe impl<'scope, T: Trace + 'scope> Trace for Cow<'scope, T> {
    fn trace(&self, t: &mut Tracer<'_>) {
        self.0.trace(t);
    }

    fn relocate(&mut self, t: &mut Tracer<'_>) {
        self.0.relocate(t);
    }
}

struct QNode<'scope, T> {
    value: Option<T>,
    next: Slot<'scope, QNode<'scope, T>>,
}

unsafe impl<'scope, T: Trace + 'scope> Trace for QNode<'scope, T> {
    fn trace(&self, t: &mut Tracer<'_>) {
        self.value.trace(t);
        self.next.trace(t);
    }

    fn relocate(&mut self, t: &mut Tracer<'_>) {
        self.value.relocate(t);
        self.next.relocate(t);
    }
}

pub struct GcQueue<'scope, T> {
    head: Slot<'scope, QNode<'scope, T>>,
    tail: Slot<'scope, QNode<'scope, T>>,
}

impl<'scope, T: Trace + Clone + 'scope> GcQueue<'scope, T> {
    pub fn new(mc: &Mutation<'scope>) -> Self {
        let dummy = mc.alloc(QNode { value: None, next: Slot::default() });
        Self { head: Slot::from(dummy), tail: Slot::from(dummy) }
    }

    fn node(s: &Slot<'scope, QNode<'scope, T>>) -> ScopeLocal<'scope, QNode<'scope, T>> {
        s.get().expect("the queue always has a dummy node")
    }

    pub fn push(&self, mc: &Mutation<'scope>, value: T) {
        let m = mc.gc_scope();
        let node = mc.alloc(QNode { value: Some(value), next: Slot::default() });
        loop {
            let last = Self::node(&self.tail);
            match last.get().next.get() {
                None => {
                    if last.get().next.compare_exchange(m, None, Some(node)).is_ok() {
                        let _ = self.tail.compare_exchange(m, Some(last), Some(node));
                        return;
                    }
                }
                Some(n) => {
                    let _ = self.tail.compare_exchange(m, Some(last), Some(n));
                }
            }
        }
    }

    pub fn pop(&self, mc: &Mutation<'scope>) -> Option<T> {
        let m = mc.gc_scope();
        loop {
            let first = Self::node(&self.head);
            let last = Self::node(&self.tail);
            let next = first.get().next.get()?;
            if ScopeLocal::ptr_eq(first, last) {
                let _ = self.tail.compare_exchange(m, Some(last), Some(next));
                continue;
            }
            let value = next.get().value.clone();
            if self.head.compare_exchange(m, Some(first), Some(next)).is_ok() {
                return value;
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        Self::node(&self.head).get().next.get().is_none()
    }
}

unsafe impl<'scope, T: Trace + 'scope> Trace for GcQueue<'scope, T> {
    fn trace(&self, t: &mut Tracer<'_>) {
        self.head.trace(t);
        self.tail.trace(t);
    }

    fn relocate(&mut self, t: &mut Tracer<'_>) {
        self.head.relocate(t);
        self.tail.relocate(t);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct Static<T: ?Sized>(pub T);

unsafe impl<T: Send + Sync + 'static> Trace for Static<T> {
    const NO_EDGES: bool = true;

    fn trace(&self, _: &mut Tracer<'_>) {}
}

impl<T> From<T> for Static<T> {
    fn from(t: T) -> Self {
        Self(t)
    }
}

impl<T: ?Sized> Deref for Static<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: ?Sized> DerefMut for Static<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

#[macro_export]
macro_rules! leaf {
    ($($ty:ty),* $(,)?) => {$(
        unsafe impl $crate::Trace for $ty {
            const NO_EDGES: bool = true;
            fn trace(&self, _: &mut $crate::Tracer<'_>) {}
        }
    )*};
}

pub trait CellExt<'scope, T> {
    fn borrow(self) -> CellRef<'scope, T>;
    fn try_borrow(self) -> Option<CellRef<'scope, T>>;
    fn borrow_mut(self, mc: &Mutation<'scope>) -> CellMut<'scope, T>;
    fn try_borrow_mut(self, mc: &Mutation<'scope>) -> Option<CellMut<'scope, T>>;
}

impl<'scope, T: Trace + 'scope> CellExt<'scope, T> for ScopeLocal<'scope, GcCell<'scope, T>> {
    #[inline]
    fn borrow(self) -> CellRef<'scope, T> {
        self.get().borrow()
    }

    #[inline]
    fn try_borrow(self) -> Option<CellRef<'scope, T>> {
        self.get().try_borrow()
    }

    #[inline]
    fn borrow_mut(self, mc: &Mutation<'scope>) -> CellMut<'scope, T> {
        self.get().borrow_mut(mc)
    }

    #[inline]
    fn try_borrow_mut(self, mc: &Mutation<'scope>) -> Option<CellMut<'scope, T>> {
        self.get().try_borrow_mut(mc)
    }
}

pub trait Mutable<'scope>: Sized {
    type Cell: Trace + 'scope;
    fn cell(v: Self) -> Self::Cell;
    fn load(cell: &Self::Cell) -> Self;
    fn store(cell: &Self::Cell, mc: &Mutation<'scope>, v: Self);
}

impl<'scope> Mutable<'scope> for Value<'scope> {
    type Cell = ValueCell<'scope>;

    fn cell(v: Self) -> Self::Cell {
        ValueCell::new(v)
    }

    #[inline]
    fn load(cell: &Self::Cell) -> Self {
        cell.get()
    }

    #[inline]
    fn store(cell: &Self::Cell, mc: &Mutation<'scope>, v: Self) {
        cell.set(mc, v);
    }
}

impl<'scope, T: Trace + 'scope> Mutable<'scope> for Option<ScopeLocal<'scope, T>> {
    type Cell = Slot<'scope, T>;

    fn cell(v: Self) -> Self::Cell {
        Slot::from(v)
    }

    #[inline]
    fn load(cell: &Self::Cell) -> Self {
        cell.get()
    }

    #[inline]
    fn store(cell: &Self::Cell, mc: &Mutation<'scope>, v: Self) {
        cell.set(mc.gc_scope(), v);
    }
}

impl<'scope, T: Trace + 'scope> Mutable<'scope> for ScopeLocal<'scope, T> {
    type Cell = Slot<'scope, T>;

    fn cell(v: Self) -> Self::Cell {
        Slot::from(v)
    }

    #[inline]
    fn load(cell: &Self::Cell) -> Self {
        cell.get().expect("a non-optional ScopeLocal field is always set")
    }

    #[inline]
    fn store(cell: &Self::Cell, mc: &Mutation<'scope>, v: Self) {
        cell.set(mc.gc_scope(), Some(v));
    }
}

macro_rules! mutable_scalar {
    ($($t:ty),* $(,)?) => {$(
        impl<'scope> Mutable<'scope> for $t {
            type Cell = IsoCell<$t>;

            fn cell(v: Self) -> Self::Cell {
                IsoCell::new(v)
            }

            #[inline]
            fn load(cell: &Self::Cell) -> Self {
                cell.get()
            }

            #[inline]
            fn store(cell: &Self::Cell, _: &Mutation<'scope>, v: Self) {
                cell.set(v);
            }
        }
    )*};
}

mutable_scalar!(bool, u8, u16, u32, u64, usize, i32, i64, f64);
