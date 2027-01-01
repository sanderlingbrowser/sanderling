//! Memory for what goes with a function's code.
//!
//! A page's scripts make many small tables while it loads, and let go of nearly all of them at once when it is quiet. An
//! allocator that puts each next to lasting data of its size gets few whole pages back from that. These have chunks of
//! their own, filled from start to end without looking at sizes; a chunk goes when the last table in it does. What stays
//! for longer has other chunks, as it would keep these.

use alloc::alloc::{alloc, dealloc, handle_alloc_error};
use alloc::vec::Vec;
use core::alloc::Layout;
use core::cell::Cell;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::ptr::{NonNull, null_mut};
use core::sync::atomic::{AtomicUsize, Ordering, fence};
use std::sync::{Mutex, MutexGuard, PoisonError};

use j8pages::Pages;

/// The size of a chunk, and what tables are aligned to at most.
// Sanderling: 64 KiB matches Windows's `VirtualAlloc` reservation granularity, halving kernel
// transitions and eliminating 50% virtual address space waste on Windows.
const CHUNK: usize = 64 << 10;
const ALIGN: usize = 16;

/// Larger tables are apart.
const LARGE: usize = 4 << 10;

/// Before the elements: how far they are from the start of their chunk, or [`APART`].
type Distance = u32;

/// The table is in no chunk.
const APART: Distance = 0;

/// The start of a chunk.
struct Head {
    /// The tables in it, and one for the thread that fills it.
    held: AtomicUsize,
}

impl Head {
    /// # Safety
    /// The caller held the chunk, and does not any more.
    unsafe fn release(chunk: NonNull<Self>) {
        // SAFETY: the chunk is there while anybody holds it.
        if unsafe { chunk.as_ref() }.held.fetch_sub(1, Ordering::Release) == 1 {
            fence(Ordering::Acquire);
            // SAFETY: from `Filling::renew`, and nobody else holds it.
            give_back(unsafe { Pages::from_start(chunk.cast(), CHUNK) });
        }
    }
}

/// Chunks that nobody holds, for the next to need one: a page that loads goes through hundreds.
static SPARE: Mutex<Vec<Pages>> = Mutex::new(Vec::new());

/// How many are kept.
// Sanderling: retain up to 128 chunks (8 MiB max process-wide) so bytecode chunk drops during
// heavy SPA compilation bursts (e.g. Gmail) do not invoke synchronous `VirtualFree` on `Script#1`.
const SPARES: usize = 128;

fn spare() -> MutexGuard<'static, Vec<Pages>> {
    SPARE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn give_back(chunk: Pages) {
    let mut spare = spare();
    if spare.len() < SPARES {
        spare.push(chunk);
    }
}

/// The chunk a thread fills.
struct Filling {
    chunk: Cell<*mut Head>,
    used: Cell<usize>,
}

impl Filling {
    const fn new() -> Self {
        Self { chunk: Cell::new(null_mut()), used: Cell::new(CHUNK) }
    }

    /// Where the next table goes, from the start of the chunk.
    fn next(&self, layout: Layout) -> usize {
        (self.used.get() + size_of::<Distance>()).next_multiple_of(layout.align().max(align_of::<Distance>()))
    }

    fn take(&self, layout: Layout) -> NonNull<u8> {
        let mut at = self.next(layout);
        if at + layout.size() > CHUNK {
            self.renew();
            self.used.set(size_of::<Head>());
            at = self.next(layout);
        }
        self.used.set(at + layout.size());
        let chunk = self.chunk.get();
        // SAFETY: this thread holds the chunk, and there is room at `at` and for the distance before it.
        unsafe {
            (*chunk).held.fetch_add(1, Ordering::Relaxed);
            let start = chunk.cast::<u8>().add(at);
            start.cast::<Distance>().sub(1).write(at as Distance);
            NonNull::new_unchecked(start)
        }
    }

    fn renew(&self) {
        if let Some(old) = NonNull::new(self.chunk.get()) {
            // SAFETY: this thread holds it.
            if unsafe { old.as_ref() }.held.load(Ordering::Acquire) == 1 {
                return;
            }
            self.chunk.set(null_mut());
            // SAFETY: as above.
            unsafe { Head::release(old) };
        }
        let pages = spare().pop();
        let new = pages.unwrap_or_else(|| Pages::new(CHUNK)).into_start().cast::<Head>().as_ptr();
        // SAFETY: there is room for it.
        unsafe { new.write(Head { held: AtomicUsize::new(1) }) };
        self.chunk.set(new);
    }
}

impl Drop for Filling {
    fn drop(&mut self) {
        if let Some(chunk) = NonNull::new(self.chunk.get()) {
            // SAFETY: this thread holds it.
            unsafe { Head::release(chunk) };
        }
    }
}

thread_local! {
    static FILLING: Filling = const { Filling::new() };
    static LASTING: Filling = const { Filling::new() };
}

/// What a table apart takes, with elements of this layout, and where they are in that.
fn apart(elements: Layout) -> (Layout, usize) {
    Layout::new::<Distance>().align_to(ALIGN).and_then(|before| before.pad_to_align().extend(elements)).expect("as large as a `Vec` was")
}

/// Memory of this layout, in a chunk unless it is large.
fn take(layout: Layout, lasting: bool) -> NonNull<u8> {
    debug_assert!(layout.align() <= ALIGN);
    if layout.size() == 0 {
        layout.dangling_ptr()
    } else if layout.size() > LARGE {
        let (whole, at) = apart(layout);
        // SAFETY: the size is not 0, and there is room for the distance before the elements.
        unsafe {
            let Some(start) = NonNull::new(alloc(whole)) else { handle_alloc_error(whole) };
            let start = start.add(at);
            start.cast::<Distance>().sub(1).write(APART);
            start
        }
    } else {
        let filling = if lasting { &LASTING } else { &FILLING };
        // A thread that ends has none any more.
        filling.try_with(|f| f.take(layout)).unwrap_or_else(|_| Filling::new().take(layout))
    }
}

/// Gives back what [`take`] gave.
///
/// # Safety
/// It was for this layout, and is not used after this.
unsafe fn give(start: NonNull<u8>, layout: Layout) {
    if layout.size() == 0 {
        return;
    }
    // SAFETY: the distance is before it, and leads to the start of a chunk that it holds, or it is apart.
    unsafe {
        match start.cast::<Distance>().sub(1).read() {
            APART => {
                let (whole, at) = apart(layout);
                dealloc(start.sub(at).as_ptr(), whole);
            }
            distance => Head::release(start.sub(distance as usize).cast()),
        }
    }
}

/// A slice in a [`Box`](alloc::boxed::Box), but among others like it.
pub struct Table<T> {
    start: NonNull<T>,
    len: usize,
    _owns: PhantomData<T>,
}

// SAFETY: it owns its elements, as a `Box` does.
unsafe impl<T: Send> Send for Table<T> {}
// SAFETY: as above.
unsafe impl<T: Sync> Sync for Table<T> {}

impl<T> Default for Table<T> {
    fn default() -> Self {
        Self { start: NonNull::dangling(), len: 0, _owns: PhantomData }
    }
}

impl<T> Table<T> {
    /// Where the address of the first element is.
    pub const START: usize = core::mem::offset_of!(Self, start);

    /// Moves elements to a new table.
    ///
    /// # Safety
    /// There are `len` at `from`, which are not used there any more.
    unsafe fn moved(from: NonNull<T>, len: usize, lasting: bool) -> Self {
        const { assert!(align_of::<T>() <= ALIGN) };
        // SAFETY: the caller's.
        let layout = Layout::for_value(unsafe { NonNull::slice_from_raw_parts(from, len).as_ref() });
        let start = take(layout, lasting).cast::<T>();
        // SAFETY: there is room for them, and they are the caller's.
        unsafe { start.copy_from_nonoverlapping(from, len) };
        Self { start, len, _owns: PhantomData }
    }

    /// Goes where it holds none of the others, as it is likely to outlive them.
    pub fn settle(&mut self) {
        // SAFETY: the elements are not dropped here, only their memory given back.
        unsafe {
            let new = Self::moved(self.start, self.len, true);
            give(self.start.cast(), Layout::for_value(&self[..]));
            core::ptr::write(self, new);
        }
    }
}

impl<T> From<Vec<T>> for Table<T> {
    fn from(mut from: Vec<T>) -> Self {
        let len = from.len();
        // SAFETY: the vector has none any more.
        unsafe {
            from.set_len(0);
            Self::moved(NonNull::new_unchecked(from.as_mut_ptr()), len, false)
        }
    }
}

impl<T> Drop for Table<T> {
    fn drop(&mut self) {
        let elements = Layout::for_value(&self[..]);
        // SAFETY: it owns the elements, and nobody sees them after this.
        unsafe {
            core::ptr::drop_in_place(&raw mut self[..]);
            give(self.start.cast(), elements);
        }
    }
}

impl<T> Deref for Table<T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        // SAFETY: it owns `len` elements.
        unsafe { core::slice::from_raw_parts(self.start.as_ptr(), self.len) }
    }
}

impl<T> DerefMut for Table<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: it owns `len` elements.
        unsafe { core::slice::from_raw_parts_mut(self.start.as_ptr(), self.len) }
    }
}

impl<T> FromIterator<T> for Table<T> {
    fn from_iter<I: IntoIterator<Item = T>>(from: I) -> Self {
        from.into_iter().collect::<Vec<T>>().into()
    }
}

impl<'t, T> IntoIterator for &'t Table<T> {
    type Item = &'t T;
    type IntoIter = core::slice::Iter<'t, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<T: Clone> Table<T> {
    /// Sanderling: clones elements directly into a single table allocation without an intermediate `Vec`.
    pub fn from_slice(from: &[T]) -> Self {
        const { assert!(align_of::<T>() <= ALIGN) };
        let len = from.len();
        let layout = Layout::for_value(from);
        let start = take(layout, false).cast::<T>();
        struct Guard<T> {
            start: NonNull<T>,
            written: usize,
            layout: Layout,
        }
        impl<T> Drop for Guard<T> {
            fn drop(&mut self) {
                // SAFETY: `self.written` elements were initialized at `self.start`, and `self.start` came from `take(self.layout, false)`.
                unsafe {
                    core::ptr::drop_in_place(NonNull::slice_from_raw_parts(self.start, self.written).as_ptr());
                    give(self.start.cast(), self.layout);
                }
            }
        }
        let mut guard = Guard { start, written: 0, layout };
        for item in from {
            // SAFETY: `guard.written < len`, so `start.add(guard.written)` lies within the allocation of `layout`.
            unsafe { guard.start.add(guard.written).write(item.clone()) };
            guard.written += 1;
        }
        core::mem::forget(guard);
        Self { start, len, _owns: PhantomData }
    }
}

impl<T: Clone> Clone for Table<T> {
    fn clone(&self) -> Self {
        Self::from_slice(self)
    }
}

impl<T: core::fmt::Debug> core::fmt::Debug for Table<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self[..].fmt(f)
    }
}

/// One thing, kept as a [`Table`] is.
pub struct Kept<T>(NonNull<T>, PhantomData<T>);

// SAFETY: it owns the thing, as a `Box` does.
unsafe impl<T: Send> Send for Kept<T> {}
// SAFETY: as above.
unsafe impl<T: Sync> Sync for Kept<T> {}

impl<T> From<T> for Kept<T> {
    fn from(t: T) -> Self {
        const { assert!(align_of::<T>() <= ALIGN) };
        let start = take(Layout::new::<T>(), false).cast::<T>();
        // SAFETY: there is room for it.
        unsafe { start.write(t) };
        Self(start, PhantomData)
    }
}

impl<T: Default> Default for Kept<T> {
    fn default() -> Self {
        T::default().into()
    }
}

impl<T> Deref for Kept<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: it owns the thing.
        unsafe { self.0.as_ref() }
    }
}

impl<T> Drop for Kept<T> {
    fn drop(&mut self) {
        // SAFETY: it owns the thing, and nobody sees it after this.
        unsafe {
            self.0.drop_in_place();
            give(self.0.cast(), Layout::new::<T>());
        }
    }
}

/// A short text, kept as a [`Table`] is.
#[derive(Default)]
pub struct Text(Table<u8>);

impl Clone for Text {
    fn clone(&self) -> Self {
        // Sanderling: copy raw bytes directly into a chunk without allocating an intermediate `Vec<u8>`.
        Self::from(&**self)
    }
}

impl Text {
    /// As [`Table::settle`].
    pub fn settle(&mut self) {
        self.0.settle();
    }
}

impl From<&str> for Text {
    fn from(text: &str) -> Self {
        // SAFETY: bytes are copied.
        Self(unsafe { Table::moved(NonNull::from(text.as_bytes()).cast(), text.len(), false) })
    }
}

impl Deref for Text {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        // SAFETY: it is made from a text only.
        unsafe { core::str::from_utf8_unchecked(&self.0) }
    }
}

impl PartialEq for Text {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl core::fmt::Debug for Text {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        (**self).fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use alloc::rc::Rc;
    use alloc::string::{String, ToString};

    use super::*;

    #[test]
    fn tables_of_all_sizes_keep_what_was_put_in() {
        let sizes = [0, 1, 7, 100, 511, 512, 513, 5000];
        let tables: Vec<Table<u64>> = sizes.iter().cycle().take(400).map(|&n| (0..n).collect()).collect();
        let mut tables = tables;
        tables.iter_mut().step_by(3).for_each(Table::settle);
        for (t, &n) in tables.iter().zip(sizes.iter().cycle()) {
            assert!(t.iter().copied().eq(0..n));
        }
    }

    #[test]
    fn elements_are_dropped_once() {
        let one = Rc::new(());
        let table: Table<Rc<()>> = (0..50).map(|_| Rc::clone(&one)).collect();
        let copy = table.clone();
        assert_eq!(Rc::strong_count(&one), 101);
        drop(table);
        assert_eq!(Rc::strong_count(&one), 51);
        drop((copy, Kept::from(Rc::clone(&one))));
        assert_eq!(Rc::strong_count(&one), 1);
    }

    #[test]
    fn tables_outlive_the_thread_that_made_them_and_go_on_any() {
        let made: Vec<Table<String>> = std::thread::spawn(|| (0..3000).map(|n: u32| (0..n % 9).map(|i| (n + i).to_string()).collect()).collect()).join().expect("it ends");
        std::thread::scope(|s| {
            let mut made = made.into_iter().zip(0u32..);
            for _ in 0..3 {
                let part: Vec<_> = made.by_ref().take(1000).collect();
                s.spawn(move || part.iter().for_each(|(t, n)| assert!(t.iter().enumerate().all(|(i, s)| s.parse() == Ok(*n as usize + i)))));
            }
        });
    }

    #[test]
    fn aligned_and_apart() {
        let bytes: Table<u8> = [1, 2, 3].into_iter().collect();
        let words: Table<u128> = [4, 5].into_iter().collect();
        assert!(words.as_ptr().addr().is_multiple_of(16));
        assert_eq!((&bytes[..], &words[..]), (&[1, 2, 3][..], &[4, 5][..]));
        let mut text = Text::from("naïve");
        assert_eq!(text.clone(), text);
        text.settle();
        assert_eq!((&*text, &*Text::default()), ("naïve", ""));
        let empty: Table<u64> = Table::from_slice(&[]);
        assert!(empty.is_empty());
        let direct = Table::from_slice(&[10u64, 20, 30]);
        assert_eq!(&*direct, &[10, 20, 30]);
    }
}
