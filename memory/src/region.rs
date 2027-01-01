//! One stretch of addresses that all memory comes from, cut into slices of 64 KiB.
//!
//! What is known about a slice is kept apart from it, in a table, where writing past the end of a
//! block does not reach it. An address leads to its entry with a subtraction and a shift, and
//! telling whether an address is ours takes one comparison.

use std::hash::{BuildHasher, RandomState};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};

use crate::page::{Kind, Page};
use crate::system;

/// The size of a slice.
pub const SLICE: usize = 64 << 10;

/// How many addresses to ask for. Only what is used costs memory.
const MOST: usize = 512 << 30;
const LEAST: usize = 1 << 30;

/// Lists of free runs: one for each length up to 64, then one for each doubling.
const LISTS: usize = 64 + 32;

/// How much of the table is made usable at once.
const TABLE_STEP: usize = SLICE;

/// Sanderling: isolate write-once region metadata from mutable allocator state (`used`, `runs`)
/// onto separate 128-byte cache-line pairs so locking `runs` or growing `used` does not cause
/// cross-thread false sharing on hot `base`/`table`/`secret` loads.
#[repr(align(128))]
struct ReadMostly {
    /// Where the slices begin. The first one is never given out, so 0 can stand for none.
    base: AtomicUsize,
    table: AtomicUsize,
    /// Links between free blocks are stored mixed with this, so that a page cannot make one up.
    secret: AtomicU64,
    /// How many slices there are.
    all: AtomicUsize,
}

#[repr(align(128))]
struct CachePadded<T>(T);

#[repr(C)]
pub struct Region {
    ro: ReadMostly,
    /// How many slices have ever been given out. Entries of the table beyond may not be there.
    used: CachePadded<AtomicUsize>,
    runs: CachePadded<Lock<Runs>>,
}

pub static REGION: Region = Region {
    ro: ReadMostly {
        base: AtomicUsize::new(0),
        table: AtomicUsize::new(0),
        secret: AtomicU64::new(0),
        all: AtomicUsize::new(0),
    },
    used: CachePadded(AtomicUsize::new(0)),
    runs: CachePadded(Lock::new(Runs { table_bytes: 0, filled: 0, first: [0; LISTS] })),
};

struct Runs {
    /// How much of the table is usable.
    table_bytes: usize,
    /// Which lists have something in them.
    filled: u128,
    first: [u32; LISTS],
}

impl Region {
    #[inline(always)]
    pub fn base(&self) -> usize {
        self.ro.base.load(Relaxed)
    }

    #[inline(always)]
    pub fn secret(&self) -> usize {
        self.ro.secret.load(Relaxed) as usize
    }

    /// The entry of a slice, which must have been given out once.
    #[inline(always)]
    fn entry(&self, slice: usize) -> *mut Page {
        let table = std::ptr::with_exposed_provenance_mut::<Page>(self.ro.table.load(Relaxed));
        table.wrapping_add(slice)
    }

    /// The page that a block of this allocator is in.
    ///
    /// # Safety
    /// The address is in a block that has been given out and not been freed.
    #[inline(always)]
    pub unsafe fn page(&self, address: usize) -> *mut Page {
        let slice = (address - self.base()) / SLICE;
        let entry = self.entry(slice);
        // SAFETY: a slice in use has an entry.
        entry.wrapping_sub(unsafe { &*entry }.back.load(Relaxed) as usize)
    }

    /// The page at any address, if there is one.
    pub fn find(&self, address: usize) -> Option<&Page> {
        let slice = address.wrapping_sub(self.base()) / SLICE;
        if slice >= self.used.0.load(Acquire) {
            return None;
        }
        // SAFETY: slices below `used` have entries, which stay. They only hold atomics and cells
        // that other threads do not read.
        let entry = unsafe { &*self.entry(slice) };
        let page = match entry.kind() {
            Kind::Free => return None,
            Kind::Inner => {
                let back = entry.back.load(Relaxed) as usize;
                // SAFETY: as above. It leads to a slice further ahead.
                unsafe { &*self.entry(slice.checked_sub(back)?) }
            },
            Kind::Blocks | Kind::Large => entry,
        };
        matches!(page.kind(), Kind::Blocks | Kind::Large).then_some(page)
    }

    #[inline(always)]
    fn slice(&self, page: *const Page) -> usize {
        (page.addr() - self.ro.table.load(Relaxed)) / size_of::<Page>()
    }

    /// Where the memory of a page begins.
    #[inline(always)]
    pub fn start(&self, page: *const Page) -> *mut u8 {
        std::ptr::with_exposed_provenance_mut(self.base() + self.slice(page) * SLICE)
    }

    /// Takes `slices` that lie side by side, or returns null. Nothing in them is usable yet, see
    /// [`system::commit`]. They are zero if [`system::RETURNS_ZERO`].
    pub fn take(&self, slices: usize, kind: Kind) -> *mut Page {
        let first = {
            let mut runs = self.runs.0.lock();
            if self.base() == 0 && !self.reserve() {
                return null_mut();
            }
            match runs.take(self, slices) {
                Some(first) => first,
                None => return null_mut(),
            }
        };
        self.mark(first, slices, kind);
        self.entry(first)
    }

    /// Like [`Region::take`], beginning at a multiple of `align`, which is a power of two.
    pub fn take_aligned(&self, slices: usize, align: usize, kind: Kind) -> *mut Page {
        let more = align / SLICE;
        let Some(all) = slices.checked_add(more) else {
            return null_mut();
        };
        let page = self.take(all, Kind::Free);
        if page.is_null() {
            return page;
        }
        let first = self.slice(page);
        let start = self.base() + first * SLICE;
        let before = (start.next_multiple_of(align) - start) / SLICE;
        let mut runs = self.runs.0.lock();
        if before > 0 {
            runs.give(self, first, before);
        }
        if more > before {
            runs.give(self, first + before + slices, more - before);
        }
        drop(runs);
        self.mark(first + before, slices, kind);
        self.entry(first + before)
    }

    fn mark(&self, first: usize, slices: usize, kind: Kind) {
        for i in (0..slices).rev() {
            // SAFETY: the caller has just taken these slices.
            let entry = unsafe { &*self.entry(first + i) };
            entry.back.store(i as u32, Relaxed);
            entry.set_kind(if i > 0 && kind != Kind::Free { Kind::Inner } else { kind });
        }
        // SAFETY: as above.
        unsafe { &*self.entry(first) }.slices.store(slices as u32, Relaxed);
    }

    /// Gives a page back. The memory of it has gone back to the system already.
    ///
    /// # Safety
    /// Nobody uses the page any more.
    pub unsafe fn give(&self, page: *mut Page) {
        let first = self.slice(page);
        // SAFETY: the caller's.
        let slices = unsafe { &*page }.slices.load(Relaxed) as usize;
        for i in 0..slices {
            // SAFETY: the caller's.
            unsafe { &*self.entry(first + i) }.set_kind(Kind::Free);
        }
        self.runs.0.lock().give(self, first, slices);
    }

    /// Changes how many slices a page has, if those behind it are free. What is given up has gone
    /// back to the system already.
    ///
    /// # Safety
    /// The page belongs to the caller.
    pub unsafe fn resize(&self, page: *mut Page, slices: usize) -> bool {
        let first = self.slice(page);
        // SAFETY: the caller's.
        let had = unsafe { &*page }.slices.load(Relaxed) as usize;
        if slices > had {
            if !self.runs.0.lock().take_behind(self, first + had, slices - had) {
                return false;
            }
            for i in had..slices {
                // SAFETY: they have just been taken.
                let entry = unsafe { &*self.entry(first + i) };
                entry.back.store(i as u32, Relaxed);
                entry.set_kind(Kind::Inner);
            }
        } else if slices < had {
            for i in slices..had {
                // SAFETY: the caller's.
                unsafe { &*self.entry(first + i) }.set_kind(Kind::Free);
            }
            self.runs.0.lock().give(self, first + slices, had - slices);
        }
        // SAFETY: the caller's.
        unsafe { &*page }.slices.store(slices as u32, Relaxed);
        true
    }

    #[cold]
    fn reserve(&self) -> bool {
        let mut bytes = MOST;
        while bytes >= LEAST {
            let slices = bytes / SLICE;
            let table = system::reserve(slices * size_of::<Page>() + SLICE);
            let memory = system::reserve(bytes + SLICE);
            if !table.is_null() && !memory.is_null() {
                // With the system's random numbers. It takes no memory from this allocator.
                let secret = RandomState::new().hash_one(memory.addr());
                self.ro.secret.store(secret & !7, Relaxed);
                self.ro.table.store(table.expose_provenance().next_multiple_of(SLICE), Relaxed);
                self.ro.all.store(slices, Relaxed);
                self.ro.base.store(memory.expose_provenance().next_multiple_of(SLICE), Release);
                return true;
            }
            // Whatever was set aside stays so. It costs nothing, and this hardly ever happens.
            bytes /= 2;
        }
        false
    }
}

/// These all work on entries of free slices, which belong to whoever holds the lock.
impl Runs {
    fn list(slices: usize) -> usize {
        if slices <= 64 { slices - 1 } else { 64 + (slices.ilog2() as usize - 6).min(31) }
    }

    fn take(&mut self, region: &Region, slices: usize) -> Option<usize> {
        let list = Self::list(slices);
        if list >= 64 {
            // Runs in the same list may be too short.
            let mut next = self.first[list] as usize;
            while next != 0 {
                // SAFETY: see above.
                let entry = unsafe { &*region.entry(next) };
                if entry.slices.load(Relaxed) as usize >= slices {
                    return Some(self.cut(region, next, slices));
                }
                next = entry.next_run.get() as usize;
            }
        }
        let from = if list >= 64 { list + 1 } else { list };
        let longer = self.filled.checked_shr(from as u32).unwrap_or(0);
        if longer != 0 {
            let list = from + longer.trailing_zeros() as usize;
            return Some(self.cut(region, self.first[list] as usize, slices));
        }
        // The first slice stays free for ever, and in no list.
        let used = region.used.0.load(Relaxed).max(1);
        // The last run may only be too short because nothing has been used beyond it.
        let first =
            if used > 1 { Self::run_before(region, used).unwrap_or(used) } else { used };
        if !self.grow(region, first + slices) {
            return None;
        }
        if first < used {
            self.unlink(region, first);
        }
        Some(first)
    }

    /// Where the free run begins that ends right before `slice`.
    fn run_before(region: &Region, slice: usize) -> Option<usize> {
        let last = slice.checked_sub(1)?;
        // SAFETY: see above.
        let back = unsafe { &*region.entry(last) }.back.load(Relaxed) as usize;
        let start = last.checked_sub(back)?;
        // The way back may be left from long ago. Only what the list says counts.
        // SAFETY: see above.
        let entry = unsafe { &*region.entry(start) };
        let is_run = entry.is_listed.get() && entry.slices.load(Relaxed) as usize == back + 1;
        is_run.then_some(start)
    }

    /// Lets slices up to `end` be given out.
    fn grow(&mut self, region: &Region, end: usize) -> bool {
        if end > region.ro.all.load(Relaxed) {
            return false;
        }
        let needed = (end * size_of::<Page>()).next_multiple_of(TABLE_STEP);
        if needed > self.table_bytes {
            let at = region.entry(0).cast::<u8>().wrapping_add(self.table_bytes);
            // SAFETY: this part of the table is not in use yet.
            if !unsafe { system::commit(at, needed - self.table_bytes) } {
                return false;
            }
            self.table_bytes = needed;
        }
        region.used.0.store(end, Release);
        true
    }

    /// Takes the beginning of a free run.
    fn cut(&mut self, region: &Region, first: usize, slices: usize) -> usize {
        self.unlink(region, first);
        // SAFETY: see above.
        let had = unsafe { &*region.entry(first) }.slices.load(Relaxed) as usize;
        if had > slices {
            self.link(region, first + slices, had - slices);
        }
        first
    }

    /// Takes exactly those slices that begin at `first`.
    fn take_behind(&mut self, region: &Region, first: usize, slices: usize) -> bool {
        let used = region.used.0.load(Relaxed);
        if first == used {
            return self.grow(region, first + slices);
        }
        // SAFETY: see above.
        let entry = unsafe { &*region.entry(first) };
        if !entry.is_listed.get() {
            return false;
        }
        let had = entry.slices.load(Relaxed) as usize;
        if had >= slices {
            self.cut(region, first, slices);
            return true;
        }
        if first + had != used || !self.grow(region, first + slices) {
            return false;
        }
        self.unlink(region, first);
        true
    }

    /// Adds free slices, whose entries say so already, and joins them with those around them.
    fn give(&mut self, region: &Region, mut first: usize, mut slices: usize) {
        if let Some(start) = Self::run_before(region, first) {
            self.unlink(region, start);
            slices += first - start;
            first = start;
        }
        let behind = first + slices;
        if behind < region.used.0.load(Relaxed) {
            // SAFETY: see above.
            let entry = unsafe { &*region.entry(behind) };
            if entry.is_listed.get() {
                self.unlink(region, behind);
                slices += entry.slices.load(Relaxed) as usize;
            }
        }
        self.link(region, first, slices);
    }

    fn link(&mut self, region: &Region, first: usize, slices: usize) {
        let list = Self::list(slices);
        let next = self.first[list];
        // SAFETY: see above.
        unsafe {
            // Leads from the end of the run to its beginning.
            (*region.entry(first + slices - 1)).back.store(slices as u32 - 1, Relaxed);
            let entry = &*region.entry(first);
            entry.slices.store(slices as u32, Relaxed);
            entry.next_run.set(next);
            entry.previous_run.set(0);
            entry.is_listed.set(true);
            if next != 0 {
                (*region.entry(next as usize)).previous_run.set(first as u32);
            }
        }
        self.first[list] = first as u32;
        self.filled |= 1 << list;
    }

    fn unlink(&mut self, region: &Region, first: usize) {
        // SAFETY: see above.
        let entry = unsafe { &*region.entry(first) };
        let (next, previous) = (entry.next_run.get(), entry.previous_run.get());
        entry.is_listed.set(false);
        if next != 0 {
            // SAFETY: see above.
            unsafe { &*region.entry(next as usize) }.previous_run.set(previous);
        }
        if previous != 0 {
            // SAFETY: see above.
            unsafe { &*region.entry(previous as usize) }.next_run.set(next);
        } else {
            let list = Self::list(entry.slices.load(Relaxed) as usize);
            self.first[list] = next;
            if next == 0 {
                self.filled &= !(1 << list);
            }
        }
    }
}

/// A lock that never allocates, unlike some of the standard library's. It is held only for moments.
pub struct Lock<T> {
    is_locked: AtomicBool,
    value: std::cell::UnsafeCell<T>,
}

// SAFETY: only one thread at a time reaches the value.
unsafe impl<T> Sync for Lock<T> {}

pub struct Locked<'a, T>(&'a Lock<T>);

impl<T> Lock<T> {
    pub const fn new(value: T) -> Self {
        Self { is_locked: AtomicBool::new(false), value: std::cell::UnsafeCell::new(value) }
    }

    pub fn lock(&self) -> Locked<'_, T> {
        let mut tries = 0u32;
        while self.is_locked.swap(true, Acquire) {
            while self.is_locked.load(Relaxed) {
                tries += 1;
                match tries {
                    0..100 => std::hint::spin_loop(),
                    100..1000 => std::thread::yield_now(),
                    // Whoever holds it may have a lower priority.
                    _ => std::thread::sleep(std::time::Duration::from_micros(50)),
                }
            }
        }
        Locked(self)
    }
}

impl<T> std::ops::Deref for Locked<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: this thread holds the lock.
        unsafe { &*self.0.value.get() }
    }
}

impl<T> std::ops::DerefMut for Locked<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: this thread holds the lock.
        unsafe { &mut *self.0.value.get() }
    }
}

impl<T> Drop for Locked<'_, T> {
    fn drop(&mut self) {
        self.0.is_locked.store(false, Release);
    }
}
