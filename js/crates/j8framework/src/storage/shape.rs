use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::hash::{BuildHasher, BuildHasherDefault};
use core::mem::MaybeUninit;
use core::num::NonZeroUsize;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicPtr, Ordering};

use crate::{Handle, HandleSlot, Weak};
use j8lockfree::OnceBox;

use crate::Collect;
use rustc_hash::FxHasher;

use crate::Store;
use crate::{Erased, GcCell, GcSlot, IsoCell, Mutation, Property, ScopeLocal, Slot, SmallStr, Value, ValueCell};

const LINEAR: usize = 8;

// Sanderling: lowered from 256 to 64 so medium objects stay fast while large dictionary-like
// objects switch to `Dict` sooner without accumulating deep transition chains.
const MAX_FAST: usize = 64;

/// The most properties of a wide object (`Object::widen`) that a removed or redefined one leaves fast.
const MAX_WIDE: usize = 8192;

const INLINE: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Attrs(u8);

impl Attrs {
    const ENUMERABLE: u8 = 1;
    const WRITABLE: u8 = 1 << 1;
    const CONFIGURABLE: u8 = 1 << 2;

    /// A private field: only its name finds it, which no script has, and nothing that goes over the properties of an object says that it is there.
    const HIDDEN: u8 = 1 << 3;

    /// Those of a private field, which stays as it is in a frozen object too.
    pub(crate) const PRIVATE: Self = Self(Self::WRITABLE | Self::CONFIGURABLE | Self::HIDDEN);

    /// Those of a property that an assignment makes.
    pub(crate) const PLAIN: Self = Self(Self::ENUMERABLE | Self::WRITABLE | Self::CONFIGURABLE);

    pub fn enumerable(self) -> bool {
        self.0 & Self::ENUMERABLE != 0
    }

    pub fn writable(self) -> bool {
        self.0 & Self::WRITABLE != 0
    }

    pub fn configurable(self) -> bool {
        self.0 & Self::CONFIGURABLE != 0
    }

    fn hidden(self) -> bool {
        self.0 & Self::HIDDEN != 0
    }
}

impl From<&Property<'_>> for Attrs {
    /// An accessor is never writable here, so that a writable property of a shape is data.
    fn from(p: &Property<'_>) -> Self {
        let writable = p.writable && matches!(p.slot, Slot::Data(_));
        Self((u8::from(p.enumerable) * Self::ENUMERABLE) | (u8::from(writable) * Self::WRITABLE) | (u8::from(p.configurable) * Self::CONFIGURABLE))
    }
}

impl<'scope> From<(Slot<'scope>, Attrs)> for Property<'scope> {
    fn from((slot, a): (Slot<'scope>, Attrs)) -> Self {
        Self { slot, enumerable: a.enumerable(), writable: a.writable(), configurable: a.configurable() }
    }
}

pub type ShapeRef<'scope> = Handle<'scope, Shape<'scope>>;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ShapeKey(NonZeroUsize);

impl ShapeKey {
    #[inline]
    pub fn id(self) -> usize {
        self.0.get()
    }

    /// The key of the shape with this [`ShapeKey::id`].
    ///
    /// # Safety
    /// There is one.
    #[inline]
    pub unsafe fn from_id(id: usize) -> Self {
        // SAFETY: an id is the address of a handle.
        Self(unsafe { NonZeroUsize::new_unchecked(id) })
    }

    pub unsafe fn shape<'a>(self) -> &'a Shape<'a> {
        unsafe { Handle::<'a, Shape<'a>>::from_id(self.id()) }.get().get()
    }

    pub unsafe fn handle<'scope>(self) -> ShapeRef<'scope> {
        unsafe { Handle::from_id(self.id()) }
    }
}

unsafe impl crate::Trace for ShapeKey {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        unsafe { self.handle() }.trace(t);
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        self.trace(t);
    }
}

impl From<ShapeRef<'_>> for ShapeKey {
    fn from(h: ShapeRef<'_>) -> Self {
        // SAFETY: the shape has this id.
        unsafe { Self::from_id(h.id()) }
    }
}

paragc::brand!(pub ShapeBrand = for<'heap, 'scope> Shape<'scope>);

/// With the shape that it leads to, if that is still there, and the key of it.
type Transition<'scope> = (SmallStr, Attrs, Weak<'scope, ShapeBrand>, ShapeKey);

/// Where to look for a transition. Objects that start empty can go on with thousands of keys.
fn transition_hash(key: &str, attrs: Attrs) -> u64 {
    BuildHasherDefault::<FxHasher>::default().hash_one((key, attrs.0))
}

/// Finds names among many: where each is in the list that has them.
#[derive(Clone, Default)]
struct Index(hashbrown::HashTable<u32>);

impl Index {
    fn hash(key: &str) -> u64 {
        BuildHasherDefault::<FxHasher>::default().hash_one(key)
    }

    /// Of the names at the places `all`, which `key` gives.
    fn of<'k>(all: impl ExactSizeIterator<Item = usize>, key: impl Fn(usize) -> &'k str) -> Self {
        let mut index = Self(hashbrown::HashTable::with_capacity(all.len()));
        for i in all {
            index.push(i, &key);
        }
        index
    }

    /// Adds name `i`, which is not there yet.
    fn push<'k>(&mut self, i: usize, key: impl Fn(usize) -> &'k str) {
        let at = u32::try_from(i).expect("fewer than 2^32 properties");
        self.0.insert_unique(Self::hash(key(i)), at, |&at| Self::hash(key(at as usize)));
    }

    /// Forgets name `i`, which is `key`. The others stay where they are.
    fn remove(&mut self, i: usize, key: &str) {
        if let Ok(entry) = self.0.find_entry(Self::hash(key), |&at| at as usize == i) {
            entry.remove();
        }
    }

    fn find<'k>(&self, name: &str, key: impl Fn(usize) -> &'k str) -> Option<usize> {
        self.0.find(Self::hash(name), |&at| key(at as usize) == name).map(|&at| at as usize)
    }
}

/// Sanderling: zero-overhead thread-local `RefCell` when shapes are isolate-local
/// (`!feature = "crossheap"`), falling back to `AtomicRefCell` when `crossheap` is enabled.
#[cfg(not(feature = "crossheap"))]
#[repr(transparent)]
struct IsoRefCell<T>(core::cell::RefCell<T>);

#[cfg(not(feature = "crossheap"))]
// SAFETY: without `crossheap`, shapes and their `SharedKeys` / `ShapeSide` belong to a single
// isolate thread (same invariant as `IsoCell`).
unsafe impl<T> Send for IsoRefCell<T> {}
#[cfg(not(feature = "crossheap"))]
unsafe impl<T> Sync for IsoRefCell<T> {}

#[cfg(not(feature = "crossheap"))]
impl<T> IsoRefCell<T> {
    #[inline]
    fn new(value: T) -> Self {
        Self(core::cell::RefCell::new(value))
    }

    #[inline]
    fn borrow(&self) -> core::cell::Ref<'_, T> {
        self.0.borrow()
    }

    #[inline]
    fn borrow_mut(&self) -> core::cell::RefMut<'_, T> {
        self.0.borrow_mut()
    }

    #[inline]
    fn get_mut(&mut self) -> &mut T {
        self.0.get_mut()
    }
}

#[cfg(feature = "crossheap")]
type IsoRefCell<T> = j8lockfree::AtomicRefCell<T>;

/// Sanderling: one immutable key entry inside a [`SharedKeys`] power-of-2 slab.
#[derive(Clone, Copy)]
struct KeyEntry {
    ptr: *const u8,
    len: u32,
    attrs: Attrs,
}

/// Sanderling: direct `(index, ptr, len)` hash-table entry inside [`SharedKeysWrite`] pointing into
/// `SharedKeys`'s immutable UTF-8 byte chunks so `SharedKeys::find` avoids `slab_pos()` and
/// `Acquire`-loading `self.slabs[slab_idx]` on every hash probe.
#[derive(Clone, Copy)]
struct SharedKeyIndexEntry {
    index: u32,
    ptr: *const u8,
    len: u32,
}

impl SharedKeyIndexEntry {
    #[inline]
    unsafe fn as_str<'a>(self) -> &'a str {
        // SAFETY: caller ensures `self.ptr..self.ptr + self.len` points to immutable UTF-8 bytes
        // owned by the live `SharedKeys` (or `NonNull::dangling()` when `len == 0`).
        unsafe { core::str::from_utf8_unchecked(core::slice::from_raw_parts(self.ptr, self.len as usize)) }
    }
}

/// Sanderling: mutable writer tail of [`SharedKeys`], guarded by [`IsoRefCell`] only during
/// appends and hash lookups; slab reads (`key`/`attrs`) are completely lock-free.
struct SharedKeysWrite {
    len: usize,
    index: hashbrown::HashTable<SharedKeyIndexEntry>,
    /// Immutable UTF-8 byte slabs (raw pointers + capacities, freed only in [`SharedKeys::drop`]).
    text_chunks: Vec<(*mut u8, usize)>,
    cur_chunk: *mut u8,
    cur_used: usize,
    cur_cap: usize,
}

/// Sanderling: append-only power-of-2 slab key table + incremental hash index shared across
/// linear chains of shapes with `len > LINEAR`. Slabs and UTF-8 byte chunks are never moved or
/// reallocated while alive, keeping `&str` borrows tied to `&Shape` sound.
struct SharedKeys {
    slabs: [AtomicPtr<KeyEntry>; Self::NUM_SLABS],
    write: IsoRefCell<SharedKeysWrite>,
}

// SAFETY: `SharedKeys` exclusively owns all allocated entry slabs and UTF-8 text chunks; writers
// are serialized by `IsoRefCell` and readers only access indices `< shape.len()` whose entry
// and UTF-8 bytes were initialized prior to publishing the `Shape`.
unsafe impl Send for SharedKeys {}
unsafe impl Sync for SharedKeys {}

impl SharedKeys {
    const SLAB_BASE_BITS: u32 = 4;
    const SLAB_BASE: usize = 1 << Self::SLAB_BASE_BITS;
    /// 24 power-of-2 slabs starting at 16 cover up to `16 * (2^24 - 1)` = 268,435,440 keys.
    const NUM_SLABS: usize = 24;

    #[inline]
    const fn slab_pos(i: usize) -> (usize, usize) {
        let shifted = i + Self::SLAB_BASE;
        let bit = usize::BITS - 1 - shifted.leading_zeros();
        let slab_idx = (bit - Self::SLAB_BASE_BITS) as usize;
        let offset = shifted - (1usize << bit);
        (slab_idx, offset)
    }

    #[inline]
    const fn slab_cap(slab_idx: usize) -> usize {
        Self::SLAB_BASE << slab_idx
    }

    fn from_iter<'k>(keys: impl Iterator<Item = (&'k str, Attrs)>, count: usize, total_bytes: usize) -> Self {
        let mut shared = Self {
            slabs: core::array::from_fn(|_| AtomicPtr::new(core::ptr::null_mut())),
            write: IsoRefCell::new(SharedKeysWrite {
                len: 0,
                index: hashbrown::HashTable::with_capacity(count),
                text_chunks: Vec::new(),
                cur_chunk: core::ptr::null_mut(),
                cur_used: 0,
                cur_cap: 0,
            }),
        };
        if total_bytes > 0 {
            let cap = total_bytes.checked_next_power_of_two().unwrap_or(total_bytes).max(256);
            let boxed = alloc::vec![0u8; cap].into_boxed_slice();
            let raw = Box::into_raw(boxed).cast::<u8>();
            let w = shared.write.get_mut();
            w.text_chunks.push((raw, cap));
            w.cur_chunk = raw;
            w.cur_cap = cap;
        }
        {
            let mut w = shared.write.borrow_mut();
            for (key, attrs) in keys {
                shared.push_locked(&mut w, key, attrs);
            }
        }
        shared
    }

    /// Appends `(key, attrs)` in O(1) amortized time if `self` is at the linear tip (`w.len == expected_len`).
    /// Returns `false` if another branch already extended past `expected_len` (caller must fork).
    fn try_append(&self, expected_len: usize, key: &str, attrs: Attrs) -> bool {
        let mut w = self.write.borrow_mut();
        if w.len != expected_len {
            return false;
        }
        self.push_locked(&mut w, key, attrs);
        true
    }

    fn push_locked(&self, w: &mut SharedKeysWrite, key: &str, attrs: Attrs) {
        let i = w.len;
        let ptr: *const u8 = if key.is_empty() {
            NonNull::dangling().as_ptr()
        } else {
            if w.cur_chunk.is_null() || w.cur_used + key.len() > w.cur_cap {
                let cap = w.cur_cap.saturating_mul(2).max(256).max(key.len());
                let boxed = alloc::vec![0u8; cap].into_boxed_slice();
                let raw = Box::into_raw(boxed).cast::<u8>();
                w.text_chunks.push((raw, cap));
                w.cur_chunk = raw;
                w.cur_used = 0;
                w.cur_cap = cap;
            }
            // SAFETY: `w.cur_used + key.len() <= w.cur_cap`, and bytes at `>= w.cur_used` have
            // never been exposed to any reader.
            let dst = unsafe { w.cur_chunk.add(w.cur_used) };
            unsafe { core::ptr::copy_nonoverlapping(key.as_ptr(), dst, key.len()) };
            w.cur_used += key.len();
            dst.cast_const()
        };
        let key_len = u32::try_from(key.len()).expect("a key is shorter than 4 GiB");
        let entry = KeyEntry { ptr, len: key_len, attrs };
        let (slab_idx, offset) = Self::slab_pos(i);
        debug_assert!(slab_idx < Self::NUM_SLABS);
        let existing_slab = self.slabs[slab_idx].load(Ordering::Relaxed);
        if existing_slab.is_null() {
            let cap = Self::slab_cap(slab_idx);
            let boxed = alloc::vec![MaybeUninit::<KeyEntry>::uninit(); cap].into_boxed_slice();
            let slab_ptr = Box::into_raw(boxed).cast::<KeyEntry>();
            // SAFETY: `offset < cap` and this newly allocated slab is not visible yet.
            unsafe { slab_ptr.add(offset).write(entry) };
            self.slabs[slab_idx].store(slab_ptr, Ordering::Release);
        } else {
            // SAFETY: `offset < Self::slab_cap(slab_idx)` and slot `i` has never been published
            // yet (`i == w.len`), so no reader can observe `existing_slab.add(offset)` yet.
            unsafe { existing_slab.add(offset).write(entry) };
        }
        let idx_entry = SharedKeyIndexEntry {
            index: u32::try_from(i).expect("fewer than 2^32 properties"),
            ptr,
            len: key_len,
        };
        let hash = Index::hash(key);
        w.index.insert_unique(hash, idx_entry, |&e| {
            // SAFETY: `e.ptr..e.ptr + e.len` lives in `w.text_chunks` for the lifetime of `SharedKeys`.
            Index::hash(unsafe { e.as_str() })
        });
        w.len = i + 1;
    }

    #[inline]
    fn entry(&self, i: usize) -> KeyEntry {
        let (slab_idx, offset) = Self::slab_pos(i);
        let slab = self.slabs[slab_idx].load(Ordering::Acquire);
        debug_assert!(!slab.is_null(), "SharedKeys entry out of bounds");
        // SAFETY: `i < shape.len() <= w.len`, so the slab and entry at `offset` were initialized
        // before the `Shape` was published and are immutable thereafter.
        unsafe { *slab.add(offset) }
    }

    #[inline]
    fn key(&self, i: usize) -> &str {
        let entry = self.entry(i);
        // SAFETY: `entry.ptr..entry.ptr + entry.len` points to immutable UTF-8 bytes owned by
        // `self` (or `NonNull::dangling()` when `entry.len == 0`), valid for at least `&self`.
        unsafe { core::str::from_utf8_unchecked(core::slice::from_raw_parts(entry.ptr, entry.len as usize)) }
    }

    #[inline]
    fn attrs(&self, i: usize) -> Attrs {
        self.entry(i).attrs
    }

    #[inline]
    fn find(&self, name: &str, limit: usize) -> Option<usize> {
        let w = self.write.borrow();
        let name_bytes = name.as_bytes();
        let name_len = name_bytes.len();
        let hash = Index::hash(name);
        w.index
            .find(hash, |&e| {
                (e.index as usize) < limit
                    && e.len as usize == name_len
                    // SAFETY: `e.ptr..e.ptr + e.len` lives in `w.text_chunks` for the lifetime of `self`.
                    && unsafe { core::slice::from_raw_parts(e.ptr, name_len) == name_bytes }
            })
            .map(|&e| e.index as usize)
    }
}

impl Drop for SharedKeys {
    fn drop(&mut self) {
        for (k, slot) in self.slabs.iter_mut().enumerate() {
            let ptr = *slot.get_mut();
            if !ptr.is_null() {
                let cap = Self::slab_cap(k);
                // SAFETY: allocated as `Box<[MaybeUninit<KeyEntry>]>` of length `cap`; `&mut self`
                // guarantees no live readers exist.
                unsafe {
                    drop(Box::from_raw(core::ptr::slice_from_raw_parts_mut(ptr.cast::<MaybeUninit<KeyEntry>>(), cap)));
                }
            }
        }
        for (ptr, cap) in self.write.get_mut().text_chunks.drain(..) {
            // SAFETY: allocated as `Box<[u8]>` of length `cap`; `&mut self` guarantees no `&str`
            // borrows into any chunk exist.
            unsafe {
                drop(Box::from_raw(core::ptr::slice_from_raw_parts_mut(ptr, cap)));
            }
        }
    }
}

/// Sanderling: inline 0/1-child representation for shape transitions before promoting to a
/// `HashTable`, since most JS object shapes form linear chains with a single outgoing transition.
enum Transitions<'scope> {
    Empty,
    One(Transition<'scope>),
    Many(hashbrown::HashTable<Transition<'scope>>),
}

impl<'scope> Transitions<'scope> {
    #[inline]
    fn find(&self, key: &str, attrs: Attrs) -> Option<&Transition<'scope>> {
        match self {
            Self::Empty => None,
            Self::One(t) => (t.1 == attrs && *t.0 == *key).then_some(t),
            Self::Many(table) => table.find(transition_hash(key, attrs), |(k, a, ..)| *a == attrs && **k == *key),
        }
    }

    #[cfg(test)]
    fn capacity(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::One(_) => 1,
            Self::Many(table) => table.capacity(),
        }
    }
}

pub struct ShapeSide<'scope> {
    transitions: IsoRefCell<Transitions<'scope>>,
    /// Sanderling: shared slab key table + incremental hash index for shapes with `len > LINEAR`.
    keys: Option<Arc<SharedKeys>>,
    /// The prototype that the shape is the root for. Whoever has an object of a shape that comes from it has that too: nobody else is to keep it.
    proto: OnceBox<Weak<'scope, crate::ObjectBrand>>,
}

unsafe impl crate::Trace for ShapeSide<'_> {
    const NO_EDGES: bool = true;

    fn trace(&self, _: &mut crate::Tracer<'_>) {}
}

#[repr(C)]
pub struct Shape<'scope> {
    this: IsoCell<usize>,
    side: GcSlot<'scope, ShapeSide<'scope>>,
    len: u32,
    bytes: u32,
    searches: IsoCell<u32>,
    /// See [`Shape::DIGITS`] and [`Shape::FIXED`].
    traits: u32,
    /// The [`Shape::id`] of the shape without keys that this comes from, or [`Shape::NOBODY`]; 0 if it comes from none.
    root: usize,
}

std::thread_local! {
    /// The numbers of names, and whether an instruction that writes asked for them.
    static MARKS: core::cell::RefCell<hashbrown::HashMap<SmallStr, (u16, bool)>> = core::cell::RefCell::new(hashbrown::HashMap::new());
}

/// What a shape says of each of its properties for machine code to look at: the number of its name, if that is known to be always a value that may be replaced,
/// all objects with the shape are plain ones, and what is not in the object itself is in one piece; else 0. Objects of many shapes often have a property at the
/// same place, as when their classes have a base class that makes it. The numbers stay the same for the thread, which is where the shapes stay too.
pub struct ShapeMarks;

impl ShapeMarks {
    /// Where in a shape is how many properties it has, in 32 bits, and where the mark of the first one is, if it has one. Each has 16.
    pub const LEN: usize = core::mem::offset_of!(Shape<'static>, len);
    pub const FIRST: usize = core::mem::size_of::<Shape<'static>>();
    pub const SIZE: usize = core::mem::size_of::<u16>();
    /// For so many properties there is always a mark, which is 0 where a shape has fewer: nobody need ask then how many it has.
    pub const ALWAYS: usize = 24;

    /// Whether property `slot` of `shape` is always a value that may be replaced: never an accessor or one that is made only when somebody asks for it.
    pub fn always_data(shape: &Shape<'_>, slot: usize) -> bool {
        shape.attrs(slot).writable() && !crate::Lazy::possible(shape.key(slot))
    }

    /// The number of the name `text`, and whether it is asked for the first time, by an instruction that `writes` or by any. None if there are too many, or
    /// shapes are for several threads.
    pub(crate) fn number(text: &str, writes: bool) -> Option<(u16, bool)> {
        if cfg!(feature = "crossheap") {
            return None;
        }
        MARKS.with_borrow_mut(|all| {
            let next = u16::try_from(all.len() + 1).ok();
            if let Some((mark, written)) = all.get_mut(text) {
                let first = writes && !core::mem::replace(written, *written || writes);
                return Some((*mark, first));
            }
            all.insert(SmallStr::from(text), (next?, writes));
            Some((next?, true))
        })
    }

    /// Marks property `slot` of `shape`, if its name has a number and it is what that is to say.
    pub(crate) fn note(shape: &Shape<'_>, slot: usize) {
        if slot >= shape.len() || shape.len() > INLINE + Store::WIDE || shape.marks()[slot].get() != 0 || !shape.is_of_plain() || !Self::always_data(shape, slot) {
            return;
        }
        if let Some((mark, _)) = MARKS.with_borrow(|all| all.get(shape.key(slot)).copied()) {
            shape.marks()[slot].set(mark);
        }
    }
}

/// Where the first property of an object starts from: all objects of a shape are plain ones with the same prototype, or none is a plain one.
pub enum Root<'scope> {
    /// The shape that the prototype has for that.
    Of(ShapeRef<'scope>),
    /// There is no prototype.
    Nobody,
    /// No other object is to have the shape.
    Alone,
}

const _: () = assert!(core::mem::size_of::<Shape<'static>>().is_multiple_of(8), "the key table starts right after the shape");

unsafe impl crate::Trace for Shape<'_> {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        self.side.trace(t);
        if self.root > Self::NOBODY {
            // SAFETY: this shape kept that one until now.
            unsafe { ShapeKey::from_id(self.root) }.trace(t);
        }
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        self.side.relocate(t);
        if self.root > Self::NOBODY {
            // SAFETY: as above.
            unsafe { ShapeKey::from_id(self.root) }.trace(t);
        }
    }
}

#[cfg(all(target_os = "linux", feature = "crossheap"))]
unsafe impl paragc::Shared for Shape<'_> {
    fn edges(map: &mut paragc::EdgeMap, at: u32) {
        <GcSlot<'_, ShapeSide<'_>> as paragc::Shared>::edges(map, at + paragc::EdgeMap::offset(core::mem::offset_of!(Shape<'static>, side)));
    }
}

const KEY_END: usize = core::mem::size_of::<u32>();

impl<'scope> Shape<'scope> {
    fn tail(&self) -> *const u8 {
        (&raw const *self).wrapping_add(1).cast()
    }

    /// How many bytes at the start of the tail the marks of `len` keys take, so that the ends come at a boundary of theirs.
    // Sanderling: clamp mark storage at `INLINE + Store::WIDE` (Cranelift never reads marks beyond
    // that bound and `ShapeMarks::note` never marks wider shapes).
    const fn marked(len: usize) -> usize {
        let max = INLINE + Store::WIDE;
        let len = if len < ShapeMarks::ALWAYS {
            ShapeMarks::ALWAYS
        } else if len > max {
            max
        } else {
            len
        };
        (ShapeMarks::SIZE * len).next_multiple_of(KEY_END)
    }

    /// See [`ShapeMarks`].
    fn marks(&self) -> &[IsoCell<u16>] {
        let count = (self.len as usize).min(INLINE + Store::WIDE);
        #[expect(clippy::cast_ptr_alignment, reason = "the tail starts at an 8-byte boundary")]
        unsafe {
            core::slice::from_raw_parts(self.tail().cast(), count)
        }
    }

    /// What of the tail comes after the marks for inline shapes (`len <= LINEAR`): `len` ends, `len` attributes and `bytes` of text.
    fn table(&self) -> *const u8 {
        debug_assert!((self.len as usize) <= LINEAR);
        self.tail().wrapping_add(Self::marked(self.len as usize))
    }

    fn ends(&self) -> &[u32] {
        #[expect(clippy::cast_ptr_alignment, reason = "the marks end at a 4-byte boundary")]
        unsafe {
            core::slice::from_raw_parts(self.table().cast::<u32>(), self.len as usize)
        }
    }

    fn attr_bytes(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.table().add(KEY_END * self.len as usize), self.len as usize) }
    }

    fn text(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.table().add((KEY_END + 1) * self.len as usize), self.bytes as usize) }
    }

    #[inline]
    fn shared_keys_arc(&self) -> &Arc<SharedKeys> {
        self.side()
            .expect("shape with len > LINEAR always has side")
            .keys
            .as_ref()
            .expect("shape with len > LINEAR always has SharedKeys")
    }

    #[inline]
    fn shared_keys(&self) -> &SharedKeys {
        self.shared_keys_arc()
    }

    /// What [`Shape::root`] is for objects without a prototype. No shape is there.
    pub(crate) const NOBODY: usize = 1;

    /// Sanderling: builds a plain-property `Shape` for `proto` in one shot (`O(N)`) when `n` is
    /// in `(LINEAR..=MAX_FAST]` and every key is a distinct, non-index, non-`"__proto__"` string.
    /// Returns `None` on any edge case so the caller falls back to sequential `define()`.
    pub fn try_build_plain<'k>(
        mc: &Mutation<'scope>,
        proto: crate::JsObject<'scope>,
        keys: impl ExactSizeIterator<Item = &'k str> + Clone,
    ) -> Option<ShapeRef<'scope>> {
        let n = keys.len();
        if n <= LINEAR || n > MAX_FAST {
            return None;
        }
        let mut seen: hashbrown::HashTable<&'k str> = hashbrown::HashTable::with_capacity(n);
        for key in keys.clone() {
            if key == "__proto__" || crate::index_of_str(key).is_some() {
                return None;
            }
            let hash = Index::hash(key);
            if seen.find(hash, |&prev| prev == key).is_some() {
                return None;
            }
            seen.insert_unique(hash, key, |&prev| Index::hash(prev));
        }
        let root = proto.get().root_shape(mc).id();
        Some(Self::build(mc, root, keys.map(|k| (k, Attrs::PLAIN))))
    }

    fn build<'k>(mc: &Mutation<'scope>, root: usize, keys: impl Iterator<Item = (&'k str, Attrs)> + Clone) -> ShapeRef<'scope> {
        let n = |x: usize| u32::try_from(x).expect("a shape is smaller than 4 GiB");
        let (len, bytes) = keys.clone().fold((0, 0), |(l, b), (k, _)| (l + 1, b + k.len()));
        let traits = keys.clone().fold(0, |all, (key, attrs)| all | Self::traits_of(key, attrs));
        let s = Self { this: IsoCell::new(0), side: GcSlot::default(), len: n(len), bytes: n(bytes), searches: IsoCell::new(0), traits, root };
        if len <= LINEAR {
            let fill = |t: &mut [MaybeUninit<u8>]| {
                let (ends, rest) = t.split_at_mut(KEY_END * len);
                let (attrs, text) = rest.split_at_mut(len);
                let mut end = 0;
                for (i, (k, a)) in keys.enumerate() {
                    text[end..end + k.len()].iter_mut().zip(k.as_bytes()).for_each(|(d, &b)| _ = d.write(b));
                    end += k.len();
                    ends[KEY_END * i..KEY_END * (i + 1)].iter_mut().zip(n(end).to_ne_bytes()).for_each(|(d, b)| _ = d.write(b));
                    attrs[i].write(a.0);
                }
            };
            Self::alloc_inline(mc, s, &[], fill)
        } else {
            let shared = Arc::new(SharedKeys::from_iter(keys, len, bytes));
            Self::alloc_shared(mc, s, &[], shared)
        }
    }

    /// The shape with one more key: compact inline copy for `<= LINEAR`, O(1)-amortized append into
    /// [`SharedKeys`] at the linear tip (or fork on branch) for `> LINEAR`.
    fn extend(&self, mc: &Mutation<'scope>, key: &str, attrs: Attrs) -> ShapeRef<'scope> {
        let n = |x: usize| u32::try_from(x).expect("a shape is smaller than 4 GiB");
        let (len, bytes) = (self.len(), self.bytes as usize);
        let new_len = len + 1;
        let new_bytes = bytes + key.len();
        let end = n(new_bytes);
        // With one more, the store may be in more than one piece.
        let marks: &[IsoCell<u16>] = if len < INLINE + Store::WIDE { self.marks() } else { &[] };
        let traits = self.traits | Self::traits_of(key, attrs);
        let s = Self { this: IsoCell::new(0), side: GcSlot::default(), len: n(new_len), bytes: end, searches: IsoCell::new(0), traits, root: self.root() };
        if new_len <= LINEAR {
            // SAFETY: `self.len() < LINEAR`, so keys live in inline `table()`.
            let ends = unsafe { core::slice::from_raw_parts(self.table(), KEY_END * len) };
            Self::alloc_inline(mc, s, marks, |t| {
                let mut at = 0;
                for part in [ends, &end.to_ne_bytes(), self.attr_bytes(), &[attrs.0], self.text(), key.as_bytes()] {
                    t[at..at + part.len()].write_copy_of_slice(part);
                    at += part.len();
                }
            })
        } else if len <= LINEAR {
            // Sanderling: crossing `LINEAR -> LINEAR + 1` promotes inline keys into `SharedKeys`.
            let shared = Arc::new(SharedKeys::from_iter(
                self.keys().chain(core::iter::once((key, attrs))),
                new_len,
                new_bytes,
            ));
            Self::alloc_shared(mc, s, marks, shared)
        } else {
            // Sanderling: O(1)-amortized append into `SharedKeys` at linear tip; fork on interior branch.
            let existing = self.shared_keys_arc();
            let shared = if existing.try_append(len, key, attrs) {
                Arc::clone(existing)
            } else {
                Arc::new(SharedKeys::from_iter(
                    self.keys().chain(core::iter::once((key, attrs))),
                    new_len,
                    new_bytes,
                ))
            };
            Self::alloc_shared(mc, s, marks, shared)
        }
    }

    /// A shape of its own with the same keys, of which the one at `i` has `attrs`. A program may change those of each global, one after another.
    fn with_attrs(&self, mc: &Mutation<'scope>, i: usize, attrs: Attrs) -> ShapeRef<'scope> {
        self.alone(mc, Some((i, attrs)))
    }

    /// A shape with the same keys that no object has yet, and maybe other attributes of one.
    fn alone(&self, mc: &Mutation<'scope>, other: Option<(usize, Attrs)>) -> ShapeRef<'scope> {
        let len = self.len();
        let traits = self.traits | other.map_or(0, |(i, attrs)| Self::traits_of(self.key(i), attrs));
        let s = Self { this: IsoCell::new(0), side: GcSlot::default(), len: self.len, bytes: self.bytes, searches: IsoCell::new(self.searches.get()), traits, root: 0 };
        if len <= LINEAR {
            // SAFETY: `len <= LINEAR`, so keys live in inline `table()`.
            let tail = unsafe { core::slice::from_raw_parts(self.table(), (KEY_END + 1) * len + self.bytes as usize) };
            Self::alloc_inline(mc, s, &[], |t| {
                t.write_copy_of_slice(tail);
                if let Some((i, attrs)) = other {
                    t[KEY_END * len + i].write(attrs.0);
                }
            })
        } else {
            let shared = match other {
                None => Arc::clone(self.shared_keys_arc()),
                Some((change_i, new_attrs)) => {
                    let keys = (0..len).map(|i| (self.key(i), if i == change_i { new_attrs } else { self.attrs(i) }));
                    Arc::new(SharedKeys::from_iter(keys, len, self.bytes as usize))
                }
            };
            Self::alloc_shared(mc, s, &[], shared)
        }
    }

    /// Allocates an inline shape (`len <= LINEAR`) with `marks` and the inline key table `fill` writes.
    fn alloc_inline(mc: &Mutation<'scope>, s: Self, marks: &[IsoCell<u16>], fill: impl FnOnce(&mut [MaybeUninit<u8>])) -> ShapeRef<'scope> {
        let len = s.len();
        debug_assert!(len <= LINEAR);
        let tail = Self::marked(len) + (KEY_END + 1) * len + s.bytes as usize;
        let fill = |t: &mut [MaybeUninit<u8>]| {
            let (all, rest) = t.split_at_mut(Self::marked(len));
            all.fill(MaybeUninit::new(0));
            for (to, mark) in all.chunks_exact_mut(ShapeMarks::SIZE).zip(marks) {
                to.write_copy_of_slice(&mark.get().to_ne_bytes());
            }
            fill(rest);
        };
        #[cfg(all(target_os = "linux", feature = "crossheap"))]
        let h = mc.gc_scope().alloc_shared_handle_tail(s, tail, fill);
        #[cfg(not(all(target_os = "linux", feature = "crossheap")))]
        let h = mc.gc_scope().alloc_handle_tail(s, tail, fill);
        h.this.set(h.id());
        h
    }

    /// Sanderling: allocates a marks-only shape (`len > LINEAR`) backed by `shared` in its [`ShapeSide`].
    fn alloc_shared(mc: &Mutation<'scope>, s: Self, marks: &[IsoCell<u16>], shared: Arc<SharedKeys>) -> ShapeRef<'scope> {
        let len = s.len();
        debug_assert!(len > LINEAR);
        let tail = Self::marked(len);
        let fill = |t: &mut [MaybeUninit<u8>]| {
            t.fill(MaybeUninit::new(0));
            for (to, mark) in t.chunks_exact_mut(ShapeMarks::SIZE).zip(marks) {
                to.write_copy_of_slice(&mark.get().to_ne_bytes());
            }
        };
        #[cfg(all(target_os = "linux", feature = "crossheap"))]
        let h = mc.gc_scope().alloc_shared_handle_tail(s, tail, fill);
        #[cfg(not(all(target_os = "linux", feature = "crossheap")))]
        let h = mc.gc_scope().alloc_handle_tail(s, tail, fill);
        h.this.set(h.id());
        let side = mc.alloc(ShapeSide {
            transitions: IsoRefCell::new(Transitions::Empty),
            keys: Some(shared),
            proto: OnceBox::default(),
        });
        h.get().side.set(mc.gc_scope(), Some(side));
        h
    }

    pub(crate) const MAX_FAST: usize = self::MAX_FAST;

    pub fn handle(&self, _: &Mutation<'scope>) -> ShapeRef<'scope> {
        unsafe { Handle::from_id(self.this.get()) }
    }

    pub fn id(&self) -> usize {
        self.this.get()
    }

    pub fn digit_keys(&self) -> bool {
        self.traits & Self::DIGITS != 0
    }

    /// Sanderling: true if any property other than `"__proto__"` is non-writable (including any
    /// accessor, since [`Attrs::from`] clears `WRITABLE` for accessors).
    #[inline]
    pub(crate) fn has_other_non_writable(&self) -> bool {
        self.traits & Self::NON_WRITABLE_OTHER != 0
    }

    /// A key begins with a digit.
    const DIGITS: u32 = 1;
    /// A property may be one that is not configurable.
    const FIXED: u32 = 2;
    /// Sanderling: a property other than `"__proto__"` is non-writable or an accessor.
    const NON_WRITABLE_OTHER: u32 = 4;

    fn traits_of(key: &str, attrs: Attrs) -> u32 {
        let digit = key.as_bytes().first().is_some_and(u8::is_ascii_digit);
        let non_writable_other = !attrs.writable() && (key.len() != 9 || key != "__proto__");
        (if digit { Self::DIGITS } else { 0 })
            | (if attrs.configurable() { 0 } else { Self::FIXED })
            | (if non_writable_other { Self::NON_WRITABLE_OTHER } else { 0 })
    }

    pub fn len(&self) -> usize {
        self.len as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn keys(&self) -> impl Iterator<Item = (&str, Attrs)> + Clone + '_ {
        (0..self.len()).map(|i| (self.key(i), self.attrs(i)))
    }

    fn side(&self) -> Option<&ShapeSide<'scope>> {
        self.side.get().map(ScopeLocal::get)
    }

    fn side_or_new(&self, mc: &Mutation<'scope>) -> &ShapeSide<'scope> {
        if let Some(s) = self.side() {
            return s;
        }
        let s = mc.alloc(ShapeSide { transitions: IsoRefCell::new(Transitions::Empty), keys: None, proto: OnceBox::default() });
        self.side.set(mc.gc_scope(), Some(s));
        ScopeLocal::get(s)
    }

    pub fn find(&self, key: &str) -> Option<usize> {
        let len = self.len();
        if len > LINEAR {
            return self.shared_keys().find(key, len);
        }
        // Sanderling: hoist `ends`/`text` once and pre-check key length (plus first/last byte)
        // before comparing string contents so mismatched lengths never touch `text` or `attr_bytes`.
        let ends = self.ends();
        let text = self.text();
        let key_bytes = key.as_bytes();
        let key_len = key_bytes.len();
        let mut start = 0usize;
        for (i, &end_u32) in ends.iter().enumerate() {
            let end = end_u32 as usize;
            if end - start == key_len
                && (key_len == 0
                    || (text[start] == key_bytes[0]
                        && text[end - 1] == key_bytes[key_len - 1]
                        && &text[start..end] == key_bytes))
            {
                return Some(i);
            }
            start = end;
        }
        None
    }

    pub fn key(&self, i: usize) -> &str {
        debug_assert!(i < self.len());
        if self.len() <= LINEAR {
            let ends = self.ends();
            let start = if i == 0 { 0 } else { ends[i - 1] as usize };
            unsafe { core::str::from_utf8_unchecked(&self.text()[start..ends[i] as usize]) }
        } else {
            self.shared_keys().key(i)
        }
    }

    pub fn attrs(&self, i: usize) -> Attrs {
        debug_assert!(i < self.len());
        if self.len() <= LINEAR {
            Attrs(self.attr_bytes()[i])
        } else {
            self.shared_keys().attrs(i)
        }
    }

    /// The shape without keys that this comes from, see [`Root`].
    #[inline]
    pub fn root(&self) -> usize {
        if self.root == 0 { self.id() } else { self.root }
    }

    fn rooted(mc: &Mutation<'scope>, root: usize, keys: &[(SmallStr, Attrs)]) -> ShapeRef<'scope> {
        Self::build(mc, root, keys.iter().map(|(k, a)| (&**k, *a)))
    }

    /// The root for the objects that `proto` is the prototype of.
    pub(crate) fn root_of(mc: &Mutation<'scope>, proto: crate::JsObject<'scope>) -> ShapeRef<'scope> {
        let root = Self::empty(mc);
        root.get().get().side_or_new(mc).proto.get_or_init(|| mc.weak::<crate::ObjectBrand>(proto));
        root
    }

    /// The prototype that all objects of this shape have, if they have one. None if that is not known here, or there are no such objects any more.
    pub fn proto(&self, mc: &Mutation<'scope>) -> Option<Option<crate::JsObject<'scope>>> {
        if self.root() == Self::NOBODY {
            return Some(None);
        }
        self.origin()?.proto.get().and_then(|proto| mc.upgrade(proto)).map(Some)
    }

    /// Whether objects of this shape are plain ones with the same prototype, or with none.
    pub fn is_of_plain(&self) -> bool {
        self.root() == Self::NOBODY || self.has_proto()
    }

    /// Whether objects of this shape are plain ones with the same prototype.
    pub fn has_proto(&self) -> bool {
        self.origin().is_some_and(|side| side.proto.get().is_some())
    }

    /// What there is of the root.
    fn origin(&self) -> Option<&ShapeSide<'scope>> {
        if self.root == Self::NOBODY {
            return None;
        }
        if self.root > Self::NOBODY {
            // SAFETY: this shape keeps that one.
            return unsafe { ShapeKey::from_id(self.root).shape() }.side();
        }
        self.side()
    }

    fn empty(mc: &Mutation<'scope>) -> ShapeRef<'scope> {
        Self::build(mc, 0, core::iter::empty())
    }

    pub fn child(&self, mc: &Mutation<'scope>, key: &str, attrs: Attrs) -> ShapeRef<'scope> {
        self.next(mc, key, attrs, || self.extend(mc, key, attrs))
    }

    /// The shapes that an object has had before it has this one, if each of its first properties was added to the one before. As long as these are kept,
    /// objects that are made in the same way have this shape too: else the first of them would go with the last object that is being made, and all that
    /// come after it would be others.
    pub fn before(&self) -> impl Iterator<Item = ShapeKey> {
        /// Sanderling: raised from 32 to 64 now that `SharedKeys` eliminates per-shape key copies.
        const MOST: usize = 64;
        let root = (self.root > Self::NOBODY && self.len() <= MOST).then(|| {
            // SAFETY: this shape keeps that one.
            unsafe { ShapeKey::from_id(self.root) }
        });
        core::iter::successors(root, |at| {
            // SAFETY: this shape keeps the first, and nothing is collected meanwhile.
            let at = unsafe { at.shape() };
            // The last one leads to this.
            if at.len() + 1 >= self.len() {
                return None;
            }
            let (key, attrs) = (self.key(at.len()), self.attrs(at.len()));
            let ts = at.side()?.transitions.borrow();
            let next = ts.find(key, attrs)?;
            (!next.2.is_cleared()).then_some(next.3)
        })
    }

    /// The root for objects that have the prototype that this is the root for, and are no plain ones.
    pub(crate) fn unplain(&self, mc: &Mutation<'scope>) -> ShapeRef<'scope> {
        self.next(mc, "", Self::UNPLAIN, || Self::empty(mc))
    }

    /// No property has these.
    const UNPLAIN: Attrs = Attrs(u8::MAX);

    /// The shape of an object that had this one when it was sealed or frozen, which is the same for all of them.
    fn closed(&self, mc: &Mutation<'scope>, frozen: bool) -> ShapeRef<'scope> {
        let kept = if frozen { Attrs::ENUMERABLE } else { Attrs::ENUMERABLE | Attrs::WRITABLE };
        let close = |attrs: Attrs| if attrs.hidden() { attrs } else { Attrs(attrs.0 & kept) };
        let keys = self.keys().map(|(key, attrs)| (key, close(attrs)));
        if self.keys().all(|(_, attrs)| close(attrs) == attrs) {
            return self.handle(mc);
        }
        self.next(mc, "", if frozen { Self::FROZEN } else { Self::SEALED }, || Self::build(mc, self.root, keys))
    }

    /// The shape of an object that was given properties with the same names by assignments, if it is known what they all start from.
    fn opened(&self, mc: &Mutation<'scope>) -> Option<ShapeRef<'scope>> {
        if self.root <= Self::NOBODY {
            return None;
        }
        // SAFETY: this shape keeps that one.
        let root = unsafe { ShapeKey::from_id(self.root).shape() };
        // Where the objects start from that lost or changed a property is a shape with all that they had then.
        if root.len() != 0 {
            return None;
        }
        Some(self.next(mc, "", Self::OPEN, || self.keys().fold(root.handle(mc), |to, (key, _)| to.child(mc, key, Attrs::PLAIN))))
    }

    /// Nor these.
    const FROZEN: Attrs = Attrs(u8::MAX - 1);
    const SEALED: Attrs = Attrs(u8::MAX - 2);
    const OPEN: Attrs = Attrs(u8::MAX - 3);

    fn next(&self, mc: &Mutation<'scope>, key: &str, attrs: Attrs, make: impl FnOnce() -> ShapeRef<'scope>) -> ShapeRef<'scope> {
        // Sanderling: probe transitions under a shared read borrow first so cache hits never take `borrow_mut()`.
        if let Some(side) = self.side() {
            let ts = side.transitions.borrow();
            if let Some(found) = ts.find(key, attrs)
                && let Some(child) = mc.upgrade(&found.2)
            {
                return child.get().handle(mc);
            }
        }
        let mut ts = self.side_or_new(mc).transitions.borrow_mut();
        match &mut *ts {
            Transitions::Empty => {
                let child = make();
                let next = (SmallStr::from(key), attrs, mc.weak::<ShapeBrand>(child.get()), ShapeKey::from(child));
                *ts = Transitions::One(next);
                child
            }
            Transitions::One(existing) => {
                if existing.1 == attrs && *existing.0 == *key {
                    if let Some(child) = mc.upgrade(&existing.2) {
                        return child.get().handle(mc);
                    }
                    let child = make();
                    *existing = (SmallStr::from(key), attrs, mc.weak::<ShapeBrand>(child.get()), ShapeKey::from(child));
                    return child;
                }
                if existing.2.is_cleared() {
                    let child = make();
                    *existing = (SmallStr::from(key), attrs, mc.weak::<ShapeBrand>(child.get()), ShapeKey::from(child));
                    return child;
                }
                let child = make();
                let next = (SmallStr::from(key), attrs, mc.weak::<ShapeBrand>(child.get()), ShapeKey::from(child));
                let Transitions::One(prev) = core::mem::replace(&mut *ts, Transitions::Empty) else { unreachable!() };
                let mut table = hashbrown::HashTable::with_capacity(4);
                let prev_hash = transition_hash(&prev.0, prev.1);
                table.insert_unique(prev_hash, prev, |(k, a, ..)| transition_hash(k, *a));
                let next_hash = transition_hash(key, attrs);
                table.insert_unique(next_hash, next, |(k, a, ..)| transition_hash(k, *a));
                *ts = Transitions::Many(table);
                child
            }
            Transitions::Many(table) => {
                let hash = transition_hash(key, attrs);
                if let Ok(found) = table.find_entry(hash, |(k, a, ..)| *a == attrs && **k == *key) {
                    if let Some(child) = mc.upgrade(&found.get().2) {
                        return child.get().handle(mc);
                    }
                    found.remove();
                }
                // Only grow when every slot is live. Churn can then reuse the existing capacity.
                if table.len() == table.capacity() {
                    let before = table.len();
                    table.retain(|(_, _, weak, _)| !weak.is_cleared());
                    // Sanderling: do NOT call `shrink_to_fit()` right before inserting; `insert_unique`
                    // rehashes in-place with zero allocation when `retain` freed >= half the table.
                    // Only shrink if massively oversized after pruning, preserving room for the incoming entry.
                    if table.len() < before && table.len() * 8 < before && before > 16 {
                        table.shrink_to(table.len() + 1, |(k, a, ..)| transition_hash(k, *a));
                    }
                }
                let child = make();
                let next = (SmallStr::from(key), attrs, mc.weak::<ShapeBrand>(child.get()), ShapeKey::from(child));
                table.insert_unique(hash, next, |(k, a, ..)| transition_hash(k, *a));
                child
            }
        }
    }
}

/// Names and values by place, in the order they came. What is removed leaves a hole, so that the others stay where they are: large objects are often
/// used as maps. Once more than half are holes, all moves together, in [`Self::remove`], or in [`Self::push`] when a small one gets
/// its index. Whoever calls these says that the object changed.
#[derive(Collect)]
pub struct Dict<'scope> {
    #[collect(require_static)]
    keys: Vec<Option<(SmallStr, Attrs)>>,
    #[collect(require_static)]
    index: Option<Index>,
    /// As in a [`Store`], and [`Self::hole`] for a hole.
    slots: Vec<ValueCell<'scope>>,
    holes: usize,
    /// A number that no other dictionary has had, for as long as every property stays at its place; 0 if nobody asked for it since. New
    /// properties change nothing about the places of the others.
    #[collect(require_static)]
    stamp: IsoCell<u64>,
    /// How often a property was read by its place, up to a point.
    #[collect(require_static)]
    reads: IsoCell<u32>,
    /// Somebody may know the address of a slot, until [`crate::values::places::changed`] is called.
    #[collect(require_static)]
    known: IsoCell<bool>,
}

/// The last [`Dict::stamp`].
static STAMPS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

impl<'scope> Dict<'scope> {
    /// What says to whoever has its address that nothing is to be learned from the slot: it is no value of a property.
    fn hole() -> Value<'scope> {
        // SAFETY: nothing but bits.
        unsafe { Value::from_bits(crate::ValueBits::NOTHING) }
    }

    fn new(mc: &Mutation<'scope>, all: impl ExactSizeIterator<Item = (SmallStr, Attrs, Slot<'scope>)>) -> Self {
        // Sanderling: reserve `+ 16` headroom so transitioning from a 64-prop `Shape` to `Dict`
        // and inserting subsequent keys does not immediately triple-reallocate and fire `places::changed()`.
        let cap = all.len() + 16;
        let mut keys = Vec::with_capacity(cap);
        let mut slots = Vec::with_capacity(cap);
        for (k, a, s) in all {
            keys.push(Some((k, a)));
            slots.push(ValueCell::new(s.encode(mc)));
        }
        let index = (keys.len() > LINEAR).then(|| {
            let mut idx = Index(hashbrown::HashTable::with_capacity(cap));
            for i in 0..keys.len() {
                idx.push(i, |j| Self::name(&keys, j));
            }
            idx
        });
        Self { keys, index, slots, holes: 0, stamp: IsoCell::new(0), reads: IsoCell::new(0), known: IsoCell::new(false) }
    }

    fn slot(&self, i: usize) -> Slot<'scope> {
        Slot::decode(self.slots[i].get())
    }

    /// The slots are about to be elsewhere, or for other names.
    fn moves(&self) {
        if self.known.get() {
            self.known.set(false);
            crate::values::changed();
        }
    }

    fn stamp(&self) -> u64 {
        if self.stamp.get() == 0 {
            self.stamp.set(STAMPS.fetch_add(1, core::sync::atomic::Ordering::Relaxed) + 1);
        }
        self.stamp.get()
    }

    /// The name at place `i`, which is no hole.
    fn name(keys: &[Option<(SmallStr, Attrs)>], i: usize) -> &str {
        &keys[i].as_ref().expect("a property's place").0
    }

    fn attrs(&self, i: usize) -> Attrs {
        self.keys[i].as_ref().expect("a property's place").1
    }

    fn property(&self, i: usize) -> Property<'scope> {
        Property::from((self.slot(i), self.attrs(i)))
    }

    fn len(&self) -> usize {
        self.keys.len() - self.holes
    }

    fn all(&self) -> impl Iterator<Item = (&SmallStr, Attrs, Slot<'scope>)> {
        self.keys.iter().zip(&self.slots).filter_map(|(k, s)| k.as_ref().map(|(k, a)| (k, *a, Slot::decode(s.get()))))
    }

    /// There are no holes.
    fn reindex(&mut self) {
        self.index = (self.keys.len() > LINEAR).then(|| Index::of(0..self.keys.len(), |i| Self::name(&self.keys, i)));
    }

    fn find(&self, key: &str) -> Option<usize> {
        match &self.index {
            Some(m) => m.find(key, |i| Self::name(&self.keys, i)),
            None => self.keys.iter().position(|k| k.as_ref().is_some_and(|(k, _)| **k == *key)),
        }
    }

    fn push(&mut self, mc: &Mutation<'scope>, key: &str, attrs: Attrs, slot: Slot<'scope>) {
        if self.slots.len() == self.slots.capacity() {
            self.moves();
        }
        self.keys.push(Some((SmallStr::from(key), attrs)));
        self.slots.push(ValueCell::new(slot.encode(mc)));
        match &mut self.index {
            Some(m) => m.push(self.keys.len() - 1, |i| Self::name(&self.keys, i)),
            None if self.keys.len() > LINEAR => self.close(),
            None => {}
        }
    }

    /// Sanderling: single-pass writable data update or plain insertion into a dictionary,
    /// computing `Index::hash(key)` once under a single `borrow_mut`. Returns `false` if `key`
    /// already exists as a non-writable or accessor property.
    fn put_data(&mut self, mc: &Mutation<'scope>, key: &str, v: Value<'scope>) -> bool {
        if let Some(index) = &self.index {
            let hash = Index::hash(key);
            if let Some(&at) = index.0.find(hash, |&at| Self::name(&self.keys, at as usize) == key) {
                let i = at as usize;
                if self.attrs(i).writable() && self.slots[i].get().as_accessor().is_none() {
                    self.slots[i].set(mc, v);
                    return true;
                }
                return false;
            }
            if self.slots.len() == self.slots.capacity() {
                self.moves();
            }
            let i = self.keys.len();
            self.keys.push(Some((SmallStr::from(key), Attrs::PLAIN)));
            self.slots.push(ValueCell::new(v));
            let at = u32::try_from(i).expect("fewer than 2^32 properties");
            let keys = &self.keys;
            if let Some(index) = &mut self.index {
                index.0.insert_unique(hash, at, |&at| Index::hash(Self::name(keys, at as usize)));
            }
            return true;
        }
        if let Some(i) = self.keys.iter().position(|k| k.as_ref().is_some_and(|(k, _)| **k == *key)) {
            if self.attrs(i).writable() && self.slots[i].get().as_accessor().is_none() {
                self.slots[i].set(mc, v);
                return true;
            }
            return false;
        }
        if self.slots.len() == self.slots.capacity() {
            self.moves();
        }
        self.keys.push(Some((SmallStr::from(key), Attrs::PLAIN)));
        self.slots.push(ValueCell::new(v));
        if self.keys.len() > LINEAR {
            self.close();
        }
        true
    }

    /// Takes the holes out.
    fn close(&mut self) {
        if self.holes > 0 {
            self.stamp.set(0);
            self.moves();
            let mut keys = self.keys.iter();
            self.slots.retain(|_| keys.next().is_some_and(Option::is_some));
            self.keys.retain(Option::is_some);
            self.holes = 0;
        }
        self.reindex();
    }

    fn remove(&mut self, mc: &Mutation<'scope>, i: usize) {
        let Some((key, _)) = self.keys[i].take() else { return };
        self.stamp.set(0);
        if let Some(index) = &mut self.index {
            index.remove(i, &key);
        }
        self.slots[i].set(mc, Self::hole());
        self.holes += 1;
        // Another name would come to the same place.
        while !self.known.get() && self.keys.last().is_some_and(Option::is_none) {
            self.keys.pop();
            self.slots.pop();
            self.holes -= 1;
        }
        if self.holes > LINEAR && self.holes * 2 > self.keys.len() {
            self.close();
        }
    }
}

#[repr(C)]
#[cfg_attr(all(target_os = "linux", feature = "crossheap"), derive(paragc::Shared))]
pub struct Props<'scope> {
    // The order matters: with what comes before it in an object, all is in the first 64 bytes.
    shape: HandleSlot<'scope, Shape<'scope>>,
    inline: [ValueCell<'scope>; INLINE],
    /// What has no room inline, or the dictionary: see [`Self::DICT`].
    store: GcSlot<'scope, Erased>,
}

impl Default for Props<'_> {
    fn default() -> Self {
        Self { shape: HandleSlot::default(), store: GcSlot::default(), inline: core::array::from_fn(|_| ValueCell::new(Value::Undefined)) }
    }
}

unsafe impl crate::Trace for Props<'_> {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        self.shape.trace(t);
        self.store.trace(t);
        self.inline.iter().for_each(|c| c.trace(t));
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        self.shape.relocate(t);
        self.store.relocate(t);
        self.inline.iter_mut().for_each(|c| c.relocate(t));
    }
}

impl<'scope> Props<'scope> {
    pub(crate) const SHAPE_OFFSET: usize = core::mem::offset_of!(Props<'static>, shape);
    pub(crate) const STORE_OFFSET: usize = core::mem::offset_of!(Props<'static>, store);
    pub(crate) const INLINE_OFFSET: usize = core::mem::offset_of!(Props<'static>, inline);
    pub const INLINE: usize = INLINE;
    /// Without a shape, what the first inline cell holds if the properties are in a dictionary, which is then in the place of the store. It is nobody's value.
    pub const DICT: u64 = crate::ValueBits::boxed(crate::ValueTag::LAZY, crate::ValueBits::PAYLOAD);

    /// With room for `n` properties, but in one piece: machine code takes the store of an object for that if its shape has no more than fit there.
    pub fn with_capacity(mc: &Mutation<'scope>, n: usize) -> Self {
        let store = (n > INLINE).then(|| Store::reserve_wide(mc, (n - INLINE).min(Store::WIDE)).gc());
        Self { store: GcSlot::from(store), ..Self::default() }
    }

    /// Sanderling: resolves dictionary storage when `self.shape.get()` is already known to be `None`.
    #[inline]
    fn dict_cell_unshaped(&self) -> Option<&'scope GcCell<'scope, Dict<'scope>>> {
        if self.inline[0].get().bits() != Self::DICT {
            return None;
        }
        // SAFETY: that is what is there, see `with_dict`.
        self.store.get().map(|all| unsafe { ScopeLocal::<GcCell<'scope, Dict<'scope>>>::from_raw(all.as_ptr().cast()) }.get())
    }

    #[inline]
    fn dict_cell(&self) -> Option<&'scope GcCell<'scope, Dict<'scope>>> {
        if self.shape.get().is_some() {
            return None;
        }
        self.dict_cell_unshaped()
    }

    #[inline]
    fn store_non_dict(&self) -> Option<Store<'scope>> {
        debug_assert!(!self.is_dict(), "a dictionary stores a GcCell<Dict>, not a Store");
        self.store.get().map(|g| unsafe { Store::from_gc(g) })
    }

    #[inline]
    fn cell_non_dict(&self, i: usize) -> Option<&ValueCell<'scope>> {
        match i.checked_sub(INLINE) {
            None => Some(&self.inline[i]),
            Some(k) => self.store_non_dict()?.cell(k),
        }
    }

    #[inline]
    fn store(&self) -> Option<Store<'scope>> {
        if self.is_dict() { None } else { self.store.get().map(|g| unsafe { Store::from_gc(g) }) }
    }

    /// Where the store is, without a look at it.
    pub(crate) fn store_address(&self) -> Option<*const u8> {
        self.store.get().map(|store| ScopeLocal::as_ptr(store).cast())
    }

    /// The store, if there is one: None if that is more than one piece.
    #[expect(clippy::option_option, reason = "nothing, one or many")]
    pub(crate) fn leaf(&self) -> Option<Option<ScopeLocal<'scope, Erased>>> {
        self.store().map_or(Some(None), |store| store.is_leaf().then(|| Some(store.gc())))
    }

    /// What is in the place of property `i`, be it a value or not.
    pub(crate) fn raw(&self, i: usize) -> Option<Value<'scope>> {
        self.cell(i).map(ValueCell::get)
    }

    pub fn store_path(&self, i: usize) -> Option<crate::StorePath> {
        self.store()?.path(i.checked_sub(INLINE)?)
    }

    #[inline]
    fn cell(&self, i: usize) -> Option<&ValueCell<'scope>> {
        match i.checked_sub(INLINE) {
            None => Some(&self.inline[i]),
            Some(k) => self.store()?.cell(k),
        }
    }

    /// Where the value of property `i` is, if this has a shape or no properties: there it stays until the shape is another or a collection moves it.
    pub fn place(&self, i: usize) -> Option<*const ValueCell<'scope>> {
        if self.is_dict() { None } else { self.cell_non_dict(i).map(core::ptr::from_ref) }
    }

    #[inline]
    pub(crate) fn shape_handle(&self) -> Option<ShapeRef<'scope>> {
        self.shape.get()
    }

    #[inline]
    pub(crate) fn shape_ref(&self) -> Option<&'scope Shape<'scope>> {
        self.shape.get().map(|h| h.get().get())
    }

    #[inline]
    pub fn shape_id(&self) -> Option<usize> {
        self.shape.get().map(Handle::id)
    }

    #[inline]
    pub fn shape(&self) -> Option<ShapeRef<'scope>> {
        self.shape.get()
    }

    #[inline]
    pub fn is_dict(&self) -> bool {
        self.shape.get().is_none() && self.inline[0].get().bits() == Self::DICT
    }

    #[inline]
    pub fn len(&self) -> usize {
        // Sanderling: load `shape` once on the common shaped fast path instead of probing `dict_cell` first.
        if let Some(shape) = self.shape_ref() {
            return shape.len();
        }
        self.dict_cell_unshaped().map_or(0, |d| d.borrow().len())
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// All places of properties are below this. In a dictionary there may be more of them than properties: only [`Self::position`] tells which are in use.
    #[inline]
    pub(crate) fn places(&self) -> usize {
        if let Some(shape) = self.shape_ref() {
            return shape.len();
        }
        self.dict_cell_unshaped().map_or(0, |d| d.borrow().keys.len())
    }

    #[inline]
    pub fn position(&self, key: &str) -> Option<usize> {
        if let Some(shape) = self.shape_ref() {
            return shape.find(key);
        }
        self.dict_cell_unshaped()?.borrow().find(key)
    }

    pub fn key(&self, i: usize) -> SmallStr {
        if let Some(shape) = self.shape_ref() {
            return SmallStr::from(shape.key(i));
        }
        SmallStr::from(Dict::name(&self.dict_cell_unshaped().expect("a property's storage").borrow().keys, i))
    }

    /// If the properties are in a dictionary, a number for it: as long as that is the same, a property stays at its [`Self::position`]. Whoever has the
    /// same number later has the same dictionary, whatever was collected or moved meanwhile.
    #[inline]
    pub fn dict_stamp(&self) -> Option<u64> {
        self.dict_cell().map(|d| d.borrow().stamp())
    }

    /// What the dictionary with the number `stamp` has at `place`, which a name had there under that number. None if this is another one, or if it is no
    /// larger than `most` and was read so often in this way that a shape is worth its price.
    #[inline]
    pub fn dict_slot(&self, stamp: u64, place: usize, most: usize) -> Option<Slot<'scope>> {
        let d = self.dict_cell()?.borrow();
        let reads = d.reads.get();
        if d.stamp.get() != stamp || reads as usize > d.keys.len() && d.keys.len() <= most {
            return None;
        }
        d.reads.set(reads.saturating_add(1));
        d.slots.get(place).map(|cell| Slot::decode(cell.get()))
    }

    /// The address of the dictionary, which stands for the shape, and that of the cell of [`Self::dict_slot`], for as long as nothing
    /// [changes](crate::Places::changes). What is in the cell may become something else than a value.
    pub fn dict_place(&self, stamp: u64, place: usize) -> Option<(usize, *const ValueCell<'scope>)> {
        let d = self.dict_cell()?.borrow();
        if d.stamp.get() != stamp {
            return None;
        }
        let cell = core::ptr::from_ref(d.slots.get(place)?);
        d.known.set(true);
        Some((self.store_address()?.addr(), cell))
    }

    /// Counts a read of the dictionary that had to look for the name. Whether there were more than it has properties.
    pub fn dict_read(&self) -> bool {
        self.dict_cell().is_some_and(|d| {
            let d = d.borrow();
            d.reads.set(d.reads.get().saturating_add(1));
            d.reads.get() as usize > d.keys.len()
        })
    }

    #[inline]
    pub fn attrs(&self, i: usize) -> Attrs {
        if let Some(shape) = self.shape_ref() {
            return shape.attrs(i);
        }
        self.dict_cell_unshaped().expect("a property's storage").borrow().attrs(i)
    }

    #[inline]
    pub fn read_data(&self, i: usize) -> Option<Value<'scope>> {
        debug_assert!(!self.is_dict(), "a dictionary has its values by name");
        let v = self.cell_non_dict(i)?.get();
        v.is_plain_slot().then_some(v)
    }

    /// As [`Self::read_data`], if that takes no search through a tree.
    #[expect(clippy::inline_always, reason = "for instructions that call nothing")]
    #[inline(always)]
    pub fn read_near(&self, i: usize) -> Option<Value<'scope>> {
        debug_assert!(!self.is_dict(), "a dictionary has its values by name");
        let v = match i.checked_sub(INLINE) {
            None => self.inline[i].get(),
            Some(k) => self.store_non_dict()?.leaf_get(k)?,
        };
        v.is_plain_slot().then_some(v)
    }

    #[inline]
    pub fn write_data(&self, mc: &Mutation<'scope>, i: usize, v: Value<'scope>) -> bool {
        debug_assert!(!self.is_dict(), "a dictionary has its values by name");
        let Some(c) = self.cell_non_dict(i) else { return false };
        if c.get().as_accessor().is_some() {
            return false;
        }
        c.set(mc, v);
        true
    }

    /// As [`Self::write_data`], if that takes no search through a tree.
    #[expect(clippy::inline_always, reason = "see `Self::read_near`")]
    #[inline(always)]
    pub fn write_near(&self, mc: &Mutation<'scope>, i: usize, v: Value<'scope>) -> bool {
        debug_assert!(!self.is_dict(), "a dictionary has its values by name");
        let cell = match i.checked_sub(INLINE) {
            None => Some(&self.inline[i]),
            Some(k) => self.store_non_dict().and_then(|store| store.near_cell(k)),
        };
        let Some(cell) = cell.filter(|cell| cell.get().is_plain_slot()) else { return false };
        cell.set(mc, v);
        true
    }

    #[inline]
    pub fn word(&self, i: usize) -> Option<Value<'scope>> {
        if self.is_dict() {
            return None;
        }
        Some(self.cell_non_dict(i).map_or(Value::Undefined, ValueCell::get))
    }

    #[inline]
    pub fn same_words(&self, slots: &[(u16, Value<'scope>)]) -> bool {
        if self.is_dict() {
            return false;
        }
        let mut store = None;
        let mut loaded = false;
        for &(i, orig) in slots {
            let got = match usize::from(i).checked_sub(INLINE) {
                None => self.inline[usize::from(i)].get(),
                Some(k) => {
                    if !loaded {
                        store = self.store_non_dict();
                        loaded = true;
                    }
                    let Some(cell) = store.and_then(|s| s.cell(k)) else { return false };
                    cell.get()
                }
            };
            if got.bits() != orig.bits() {
                return false;
            }
        }
        true
    }

    #[inline]
    pub fn slot(&self, i: usize) -> Slot<'scope> {
        if self.shape.get().is_some() {
            return Slot::decode(self.cell_non_dict(i).map_or(Value::Undefined, ValueCell::get));
        }
        match self.dict_cell_unshaped() {
            Some(d) => d.borrow().slot(i),
            None => Slot::decode(self.cell_non_dict(i).map_or(Value::Undefined, ValueCell::get)),
        }
    }

    #[inline]
    pub fn get(&self, i: usize) -> Property<'scope> {
        if let Some(shape) = self.shape_ref() {
            let slot = Slot::decode(self.cell_non_dict(i).map_or(Value::Undefined, ValueCell::get));
            return Property::from((slot, shape.attrs(i)));
        }
        self.dict_cell_unshaped().expect("a property's storage").borrow().property(i)
    }

    #[inline]
    pub fn lookup(&self, key: &str) -> Option<(usize, Property<'scope>)> {
        // Sanderling: single shape load on lookup instead of repeated `dict_cell` / `shape_ref` checks.
        if let Some(shape) = self.shape_ref() {
            let i = shape.find(key)?;
            let slot = Slot::decode(self.cell_non_dict(i).map_or(Value::Undefined, ValueCell::get));
            return Some((i, Property::from((slot, shape.attrs(i)))));
        }
        let d = self.dict_cell_unshaped()?.borrow();
        d.find(key).map(|i| (i, d.property(i)))
    }

    #[inline]
    pub fn set_slot(&self, mc: &Mutation<'scope>, i: usize, slot: Slot<'scope>) {
        if self.shape.get().is_none()
            && let Some(d) = self.dict_cell_unshaped()
        {
            return d.borrow_mut(mc).slots[i].set(mc, slot.encode(mc));
        }
        if let Some(c) = self.cell_non_dict(i) {
            c.set(mc, slot.encode(mc));
        }
    }

    /// Sanderling: single-pass writable data update or plain insertion when `self` is already a
    /// dictionary. Returns `None` if `self` is not a dictionary, `Some(true)` on update/insert,
    /// or `Some(false)` if `key` exists as a non-writable or accessor property.
    #[inline]
    pub(crate) fn put_dict_data(&self, mc: &Mutation<'scope>, key: &str, v: Value<'scope>) -> Option<bool> {
        let d = self.dict_cell()?;
        Some(d.borrow_mut(mc).put_data(mc, key, v))
    }

    /// Goes over the keys, in the order they were added, but for those of private fields.
    pub fn each_key(&self, mut each: impl FnMut(&str, Attrs)) {
        self.each_place(|_, k, a| each(k, a));
    }

    /// Sanderling: iterates visible keys in insertion order, stopping early if `each` returns `false`,
    /// without touching dictionary value slots.
    pub fn try_each_key(&self, mut each: impl FnMut(&str, Attrs) -> bool) -> bool {
        if let Some(shape) = self.shape_ref() {
            for i in 0..shape.len() {
                let a = shape.attrs(i);
                if !a.hidden() && !each(shape.key(i), a) {
                    return false;
                }
            }
            return true;
        }
        if let Some(d) = self.dict_cell_unshaped() {
            let d = d.borrow();
            for (k, a) in d.keys.iter().flatten() {
                if !a.hidden() && !each(k, *a) {
                    return false;
                }
            }
        }
        true
    }

    /// As [`Self::each_key`], with the number of each property. Those of private fields are left out.
    pub fn each_place(&self, mut each: impl FnMut(usize, &str, Attrs)) {
        let mut at = 0;
        let mut each = |k: &str, a: Attrs| {
            if !a.hidden() {
                each(at, k, a);
            }
            at += 1;
        };
        if let Some(shape) = self.shape_ref() {
            shape.keys().for_each(|(k, a)| each(k, a));
        } else if let Some(d) = self.dict_cell_unshaped() {
            // Sanderling: iterate `d.keys` directly without decoding every `ValueCell` slot.
            d.borrow().keys.iter().flatten().for_each(|(k, a)| each(k, *a));
        }
    }

    /// The shape that assignments of all these properties make, if they are enumerable data, and no more than other objects keep a shape for.
    pub(crate) fn assigned_shape(&self, mc: &Mutation<'scope>) -> Option<ShapeRef<'scope>> {
        let shape = self.shape()?;
        let all = shape.get().get();
        if all.len() > MAX_FAST || (0..all.len()).any(|i| !all.attrs(i).enumerable()) || (0..all.len()).any(|i| self.read_data(i).is_none()) {
            return None;
        }
        if (0..all.len()).all(|i| all.attrs(i) == Attrs::PLAIN) {
            return Some(shape);
        }
        // Whoever gets it has as many values as there are properties here: with more names, machine code would read past them.
        all.opened(mc).filter(|to| to.get().get().len() == all.len())
    }

    /// Seals or freezes all properties, unless this is a dictionary.
    pub(crate) fn close(&self, mc: &Mutation<'scope>, frozen: bool) -> bool {
        if let Some(shape) = self.shape_ref() {
            self.shape.set(Some(shape.closed(mc, frozen)));
        }
        !self.is_dict()
    }

    /// Whether all properties are known to be configurable without a look at each of them.
    #[inline]
    pub(crate) fn is_open(&self) -> bool {
        match self.shape_ref() {
            Some(shape) => shape.traits & Shape::FIXED == 0,
            None => !self.is_dict(),
        }
    }

    /// Whether all properties are sealed, or frozen.
    pub(crate) fn is_closed(&self, frozen: bool) -> bool {
        let closed = |attrs: Attrs| attrs.hidden() || !attrs.configurable() && !(frozen && attrs.writable());
        if let Some(shape) = self.shape_ref() {
            return (0..shape.len()).all(|i| closed(shape.attrs(i)));
        }
        self.dict_cell_unshaped().is_none_or(|d| d.borrow().keys.iter().flatten().all(|(_, attrs)| closed(*attrs)))
    }

    /// Whether any property is enumerable.
    pub fn any_enumerable(&self) -> bool {
        if let Some(shape) = self.shape_ref() {
            return (0..shape.len()).any(|i| shape.attrs(i).enumerable());
        }
        self.dict_cell_unshaped().is_some_and(|d| d.borrow().keys.iter().flatten().any(|(_, a)| a.enumerable()))
    }

    /// All properties but private fields.
    pub fn entries(&self) -> Vec<(SmallStr, Property<'scope>)> {
        self.all().into_iter().filter(|(_, a, _)| !a.hidden()).map(|(k, a, s)| (k, Property::from((s, a)))).collect()
    }

    fn with_dict(&self, mc: &Mutation<'scope>, f: impl FnOnce(&mut Dict<'scope>)) {
        if !self.is_dict() {
            let d = mc.alloc(GcCell::new(mc, Dict::new(mc, self.all().into_iter())));
            self.shape.set(None);
            // Once in dictionary mode, only the dictionary should root property values.
            // SAFETY: it is an object of the heap, whatever kind of one.
            self.store.set(mc.gc_scope(), Some(unsafe { ScopeLocal::from_raw(d.as_ptr().cast()) }));
            for cell in &self.inline {
                cell.set(mc, Value::Undefined);
            }
            // SAFETY: nothing but bits.
            self.inline[0].set(mc, unsafe { Value::from_bits(Self::DICT) });
        }
        f(&mut self.dict_cell().expect("just converted").borrow_mut(mc));
    }

    /// The store with room for cell `i`, if it is in one piece and not that of a dictionary, for machine code to put a new property there.
    pub(crate) fn make_room(&self, mc: &Mutation<'scope>, i: usize) -> Option<*const u8> {
        if self.is_dict() {
            return None;
        }
        let store = Store::with_room(self.store(), mc, i)?;
        self.store.set(mc.gc_scope(), Some(store.gc()));
        self.store_address()
    }

    fn advance(&self, mc: &Mutation<'scope>, from: Option<ShapeRef<'scope>>, to: ShapeRef<'scope>, slot: Slot<'scope>) -> bool {
        let n = to.len() - 1;
        let v = slot.encode(mc);
        match n.checked_sub(INLINE) {
            None => self.inline[n].set(mc, v),
            Some(k) => {
                let cur = self.store();
                let grown = Store::put(cur, mc, k, k, v);
                if cur.is_none_or(|s| !ScopeLocal::ptr_eq(s.gc(), grown.gc())) {
                    self.store.set(mc.gc_scope(), Some(grown.gc()));
                }
            }
        }
        if self.shape.get() != from {
            return false;
        }
        self.shape.set(Some(to));
        true
    }

    pub fn push(&self, mc: &Mutation<'scope>, key: &str, prop: Property<'scope>, wide: bool, root: impl Fn() -> Root<'scope>) {
        self.push_as(mc, key, prop.slot, Attrs::from(&prop), wide, root);
    }

    pub(crate) fn push_as(&self, mc: &Mutation<'scope>, key: &str, slot: Slot<'scope>, attrs: Attrs, wide: bool, root: impl Fn() -> Root<'scope>) {
        while !self.is_dict() {
            let from = self.shape();
            let to = match from {
                Some(f) if !wide && f.len() >= MAX_FAST => break,
                Some(f) => f.child(mc, key, attrs),
                None => match root() {
                    Root::Of(r) => r.child(mc, key, attrs),
                    Root::Nobody => Shape::rooted(mc, Shape::NOBODY, &[(SmallStr::from(key), attrs)]),
                    Root::Alone => Shape::rooted(mc, 0, &[(SmallStr::from(key), attrs)]),
                },
            };
            if self.advance(mc, from, to, slot) {
                return;
            }
        }
        self.with_dict(mc, |d| d.push(mc, key, attrs, slot));
    }

    pub fn push_to(&self, mc: &Mutation<'scope>, to: ShapeRef<'scope>, slot: Slot<'scope>) {
        loop {
            let from = self.shape();
            debug_assert_eq!(to.len(), from.map_or(0, |f| f.len()) + 1);
            if self.advance(mc, from, to, slot) {
                return;
            }
        }
    }

    /// As [`Self::push_to`], if there is a shape already and room for property `i`, the new one.
    #[expect(clippy::inline_always, reason = "see `Self::read_near`")]
    #[inline(always)]
    pub fn push_near(&self, mc: &Mutation<'scope>, to: ShapeRef<'scope>, i: usize, v: Value<'scope>) -> bool {
        if self.shape.get().is_none() {
            return false;
        }
        debug_assert!(to.len() == i + 1 && self.len() == i, "one more property");
        let cell = match i.checked_sub(INLINE) {
            None => Some(&self.inline[i]),
            Some(k) => self.store().and_then(|store| store.near_cell(k)),
        };
        let Some(cell) = cell else { return false };
        cell.set(mc, v);
        self.shape.set(Some(to));
        true
    }

    pub fn fill(&self, mc: &Mutation<'scope>, to: ShapeRef<'scope>, slots: impl IntoIterator<Item = Slot<'scope>>) {
        debug_assert!(self.shape_ref().is_none() && !self.is_dict());
        let mut filled = 0;
        for (i, slot) in slots.into_iter().enumerate().take(to.len()) {
            let v = slot.encode(mc);
            filled += 1;
            match i.checked_sub(INLINE) {
                None => self.inline[i].set(mc, v),
                Some(k) => {
                    let cur = self.store();
                    let grown = Store::put(cur, mc, k, k, v);
                    if cur.is_none_or(|s| !ScopeLocal::ptr_eq(s.gc(), grown.gc())) {
                        self.store.set(mc.gc_scope(), Some(grown.gc()));
                    }
                }
            }
        }
        debug_assert_eq!(filled, to.len(), "each name of a shape needs its value");
        self.shape.set(Some(to));
    }

    /// Whether to give the object a shape of its own rather than a dictionary when a property is removed or gets other
    /// attributes: a script's globals are read through caches, which only know shapes. It costs what a dictionary's
    /// removal does, which makes its index again.
    fn reshapes(&self, wide: bool) -> bool {
        wide && !self.is_dict() && self.len() <= MAX_WIDE
    }

    /// The object holds just `props`, under a shape no other object has: what was cached for the old one is not found again.
    /// `root` is the [`Shape::root`] of what else is like it, or 0.
    fn reshape(&self, mc: &Mutation<'scope>, root: usize, props: impl Iterator<Item = (SmallStr, Attrs, Slot<'scope>)>) {
        let (keys, slots): (Vec<_>, Vec<_>) = props.map(|(k, a, s)| ((k, a), s)).unzip();
        let to = Shape::rooted(mc, root, &keys);
        self.shape.set(None);
        let store = (slots.len() > INLINE).then(|| Store::reserve_wide(mc, slots.len() - INLINE).gc());
        self.store.set(mc.gc_scope(), store);
        for cell in &self.inline {
            cell.set(mc, Value::Undefined);
        }
        self.fill(mc, to, slots);
    }

    /// The object, which has no property yet, gets the shape that its first one starts from.
    pub(crate) fn begin(&self, root: ShapeRef<'scope>) {
        if self.shape.get().is_none() && !self.is_dict() {
            self.shape.set(Some(root));
        }
    }

    /// The object is not what others of its shape are any more: it has another prototype, whose root that is, or is no plain one.
    pub(crate) fn part(&self, mc: &Mutation<'scope>, root: &Root<'scope>) {
        let Some(shape) = self.shape_ref() else { return };
        let to = match root {
            Root::Of(root) if root.id() == shape.root() => return,
            Root::Of(root) if shape.len() <= MAX_FAST => shape.keys().fold(*root, |to, (key, attrs)| to.child(mc, key, attrs)),
            _ => shape.alone(mc, None),
        };
        self.shape.set(Some(to));
    }

    /// Turns a dictionary back into a shape, unless it is a very large one. `root` is as for [`Self::reshape`].
    pub(crate) fn settle(&self, mc: &Mutation<'scope>, root: usize) {
        if self.is_dict() && self.len() <= MAX_WIDE {
            let all = self.all();
            self.reshape(mc, root, all.into_iter());
        }
    }

    fn all(&self) -> Vec<(SmallStr, Attrs, Slot<'scope>)> {
        match self.dict_cell() {
            Some(d) => d.borrow().all().map(|(k, a, s)| (k.clone(), a, s)).collect(),
            None => (0..self.len()).map(|i| (self.key(i), self.attrs(i), self.slot(i))).collect(),
        }
    }

    pub fn replace(&self, mc: &Mutation<'scope>, i: usize, prop: Property<'scope>, wide: bool) {
        let attrs = Attrs::from(&prop);
        if self.attrs(i) == attrs {
            return self.set_slot(mc, i, prop.slot);
        }
        if self.reshapes(wide)
            && let Some(from) = self.shape()
        {
            self.set_slot(mc, i, prop.slot);
            return self.shape.set(Some(from.get().with_attrs(mc, i, attrs)));
        }
        self.with_dict(mc, |d| {
            d.keys[i].as_mut().expect("a property's place").1 = attrs;
            d.slots[i].set(mc, prop.slot.encode(mc));
        });
    }

    pub fn remove(&self, mc: &Mutation<'scope>, i: usize, wide: bool) {
        if self.reshapes(wide) {
            let mut all = self.all();
            all.remove(i);
            return self.reshape(mc, 0, all.into_iter());
        }
        self.with_dict(mc, |d| d.remove(mc, i));
    }

    pub fn retain(&self, mc: &Mutation<'scope>, keep: impl Fn(&str) -> bool) {
        if self.all().iter().all(|(k, ..)| keep(k)) {
            return;
        }
        self.with_dict(mc, |d| {
            for key in &mut d.keys {
                if key.as_ref().is_some_and(|(k, _)| !keep(k)) {
                    *key = None;
                    d.stamp.set(0);
                    d.holes += 1;
                }
            }
            d.close();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Attrs, Shape, ShapeBrand, ShapeKey};
    use crate::{Heap, Mutation};
    use core::num::NonZeroUsize;

    /// The shapes that adding three names gives, one after another.
    fn path<'scope>(mc: &Mutation<'scope>, root: &Shape<'scope>) -> [usize; 3] {
        let mut at = root.handle(mc);
        ["a", "b", "c"].map(|key| {
            at = at.get().get().child(mc, key, Attrs(0));
            at.id()
        })
    }

    #[test]
    fn shapes_kept_with_those_before_are_found_again() {
        Heap::new(NonZeroUsize::MIN, |mut heap| {
            let (root, kept, ids) = heap.scope(|m| {
                let mc = unsafe { Mutation::new(crate::rebrand_ref(&*m), 0) };
                let root = Shape::empty(&mc);
                let ids = path(&mc, root.get().get());
                // SAFETY: as above.
                let last = unsafe { ShapeKey::from_id(ids[2]).handle() };
                let before: alloc::vec::Vec<_> = last.get().get().before().collect();
                assert_eq!(before.iter().map(|k| k.id()).collect::<alloc::vec::Vec<_>>(), [root.id(), ids[0], ids[1]]);
                // SAFETY: as above.
                let kept = before.iter().map(|k| mc.stash::<ShapeBrand>(unsafe { k.handle() }.get())).chain([mc.stash::<ShapeBrand>(last.get())]).collect::<alloc::vec::Vec<_>>();
                (mc.stash::<ShapeBrand>(root.get()), kept, ids)
            });
            heap.collect();
            heap.scope(|m| {
                let mc = unsafe { Mutation::new(crate::rebrand_ref(&*m), 1) };
                assert_eq!(path(&mc, mc.fetch(&root).get()), ids);
            });
            drop(kept);
        });
    }

    #[test]
    fn transitions_reuse_live_shapes_and_reclaim_dead_branches() {
        Heap::new(NonZeroUsize::MIN, |mut heap| {
            let (parent, held, capacity) = heap.scope(|m| {
                let mc = unsafe { Mutation::new(crate::rebrand_ref(&*m), 0) };
                let parent = Shape::empty(&mc);
                let shape = parent.get().get();
                let held = shape.child(&mc, "key", Attrs(0));
                assert_ne!(held.id(), shape.child(&mc, "key", Attrs(1)).id());
                for i in 0..32 {
                    shape.child(&mc, &alloc::format!("branch{i}"), Attrs(0));
                }
                let capacity = shape.side().expect("a shape with transitions has a side").transitions.borrow().capacity();
                (mc.stash::<ShapeBrand>(parent.get()), mc.stash::<ShapeBrand>(held.get()), capacity)
            });
            for generation in 1..=4 {
                heap.collect();
                heap.scope(|m| {
                    let mc = unsafe { Mutation::new(crate::rebrand_ref(&*m), generation) };
                    let shape = mc.fetch(&parent).get();
                    assert_eq!(shape.child(&mc, "key", Attrs(0)).id(), mc.fetch(&held).get().id());
                    let replaced = shape.child(&mc, "key", Attrs(1));
                    assert_eq!(shape.child(&mc, "key", Attrs(1)).id(), replaced.id());
                    assert_eq!(replaced.get().get().attrs(0), Attrs(1));
                    for i in 0..32 {
                        shape.child(&mc, &alloc::format!("branch{generation}-{i}"), Attrs(0));
                    }
                    assert!(shape.side().expect("a shape with transitions has a side").transitions.borrow().capacity() <= capacity);
                });
            }
        });
    }
}
