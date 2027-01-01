//! What is known about a page: some slices with blocks of one size, or one large block.

use std::cell::Cell;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, AtomicU8, AtomicU32, AtomicUsize, Ordering::*};

use crate::heap::Heap;
use crate::region::{REGION, SLICE};
use crate::{sizes, spare, system};

/// How much to divide into blocks at once. Memory beyond has not been touched yet.
const STEP: usize = 4 << 10;
/// How much to make usable at once, on systems where that is a call.
// Sanderling: match Windows's 64 KiB allocation granularity (and `SLICE`) instead of 16 KiB so
// small-block pages commit in a single `VirtualAlloc(MEM_COMMIT)` syscall instead of four, and
// commit 512 KiB medium-block pages in 256 KiB halves (2 syscalls instead of 8).
const COMMIT_STEP: usize = 64 << 10;
const MEDIUM_COMMIT_STEP: usize = 256 << 10;
/// More blocks than any page has.
const MOST_BLOCKS: usize = SLICE / 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Kind {
    Free = 0,
    /// The first slice of a page with blocks.
    Blocks,
    /// The first slice of a block of its own.
    Large,
    /// Belongs to a slice before it.
    Inner,
}

/// In [`Page::remote`]: no block was free, so the page is in no list of its heap.
const FULL: usize = 1;
/// In [`Page::remote`]: a thread is telling the heap that the page has free blocks again. Until the
/// heap has heard of it, the page must stay.
const WAKING: usize = 2;
const FLAGS: usize = FULL | WAKING;

/// In [`Page::in_use`]: as [`FULL`], for the thread of the heap.
const IS_FULL: u32 = 1 << 31;

/// A free block. It holds the way to the next one.
struct Block {
    next: usize,
}

/// One for each slice, though only the first of a page is filled in. Zero is what an unused one
/// holds. The first 64 bytes are for the thread that the page belongs to.
#[repr(C, align(128))]
pub struct Page {
    free: Cell<*mut Block>,
    start: Cell<usize>,
    bytes: Cell<usize>,
    pub next: Cell<*const Page>,
    pub previous: Cell<*const Page>,
    /// How many blocks have been given out and not been seen to come back.
    in_use: Cell<u32>,
    room: Cell<u32>,
    /// How far the memory of a page with blocks is usable, and may hold something. Where the system
    /// need not be asked first, only the second.
    committed: Cell<u32>,
    /// When it was last seen empty and kept. See [`Heap::sweep`], and `spare` for what is there.
    pub kept: Cell<u32>,
    pub class: Cell<u8>,
    /// For a large block: somebody had it before, so it need not be zero.
    pub is_used: Cell<bool>,

    /// Blocks that other threads have freed, and [`FLAGS`].
    remote: AtomicUsize,
    heap: AtomicPtr<Heap>,
    pub next_woken: AtomicPtr<Page>,
    block_size: AtomicUsize,
    /// A bit for each piece ([`Page::piece`]) that has been given back while other parts of the page
    /// are in use. The blocks that reach into it are free, and not in the list.
    given: Cell<u64>,
    /// How many blocks have been divided off.
    divided: AtomicU32,
    /// How many slices before this one the page begins.
    pub back: AtomicU32,
    pub slices: AtomicU32,
    kind: AtomicU8,
    /// These belong to whoever holds the lock of the region.
    pub is_listed: Cell<bool>,
    pub next_run: Cell<u32>,
    pub previous_run: Cell<u32>,
}

const _: () = assert!(size_of::<Page>() == 128);

impl Page {
    /// A page that never has a free block. Only for making others.
    #[expect(clippy::declare_interior_mutable_const)]
    pub const EMPTY: Self = Self {
        free: Cell::new(null_mut()),
        start: Cell::new(0),
        bytes: Cell::new(0),
        next: Cell::new(null_mut()),
        previous: Cell::new(null_mut()),
        in_use: Cell::new(0),
        room: Cell::new(0),
        committed: Cell::new(0),
        kept: Cell::new(0),
        class: Cell::new(0),
        is_used: Cell::new(false),
        remote: AtomicUsize::new(0),
        heap: AtomicPtr::new(null_mut()),
        next_woken: AtomicPtr::new(null_mut()),
        block_size: AtomicUsize::new(0),
        given: Cell::new(0),
        divided: AtomicU32::new(0),
        back: AtomicU32::new(0),
        slices: AtomicU32::new(0),
        kind: AtomicU8::new(Kind::Free as u8),
        is_listed: Cell::new(false),
        next_run: Cell::new(0),
        previous_run: Cell::new(0),
    };

    #[inline(always)]
    pub fn kind(&self) -> Kind {
        match self.kind.load(Relaxed) {
            1 => Kind::Blocks,
            2 => Kind::Large,
            3 => Kind::Inner,
            _ => Kind::Free,
        }
    }

    pub fn set_kind(&self, kind: Kind) {
        self.kind.store(kind as u8, Relaxed);
    }

    #[inline(always)]
    pub fn heap(&self) -> *const Heap {
        self.heap.load(Relaxed)
    }

    /// Sanderling: detach this page from its owning heap before pooling or releasing it so
    /// `block_info()` on the former owner thread cannot mistake a pooled/reused page for its own.
    #[inline(always)]
    pub fn clear_heap(&self) {
        self.heap.store(null_mut(), Relaxed);
    }

    #[inline(always)]
    pub fn block_size(&self) -> usize {
        self.block_size.load(Relaxed)
    }

    /// The size of the block at an address in this page, or 0 if none has been there yet.
    pub fn size_at(&self, address: usize) -> usize {
        let size = self.block_size();
        let end = match self.kind() {
            Kind::Large => size,
            _ => size * self.divided.load(Relaxed) as usize,
        };
        if address.wrapping_sub(REGION.start(self).addr()) < end { size } else { 0 }
    }

    /// Sanderling: returns `(block_start, block_size, is_mine_committed)` for `address` in this
    /// page, or `None` if `address` is outside initialized blocks or the page is free.
    #[inline]
    pub fn block_info(&self, address: usize) -> Option<(usize, usize, bool)> {
        let kind = self.kind();
        let size = self.block_size();
        if size == 0 {
            return None;
        }
        let page_start = REGION.start(self).addr();
        let offset = address.checked_sub(page_start)?;
        match kind {
            Kind::Blocks => {
                let divided = self.divided.load(Relaxed) as usize;
                let end = size.saturating_mul(divided);
                if offset >= end {
                    return None;
                }
                let block_offset = (offset / size) * size;
                let block_start = page_start + block_offset;
                // SAFETY / race-freedom: `clear_heap()` clears `self.heap` before a page leaves
                // its heap (in `spare::keep`), and only the owning thread mutates `given` /
                // `committed` or decommits pages of its heap. Thus when `self.heap() == mine()`,
                // reading `given` and `committed` is race-free and no other thread can decommit.
                let is_mine_committed = std::ptr::eq(self.heap(), crate::heap::mine())
                    && self.given.get() == 0
                    && block_offset + size <= self.committed.get() as usize;
                Some((block_start, size, is_mine_committed))
            },
            Kind::Large => {
                if offset >= size {
                    return None;
                }
                // Large pages have no owning thread heap (`heap == null`), so another thread can
                // free and decommit them concurrently.
                Some((page_start, size, false))
            },
            Kind::Free | Kind::Inner => None,
        }
    }

    /// A new page for blocks of a class, or null.
    pub fn new_blocks(heap: &Heap, class: usize) -> *const Page {
        let size = sizes::size(class);
        let slices = if size <= 8 << 10 { 1 } else { 8 };
        let bytes = slices * SLICE;
        let page = match spare::take_blocks(slices) {
            Some(page) => std::ptr::from_ref(page).cast_mut(),
            None => {
                let page = REGION.take(slices, Kind::Blocks);
                if page.is_null() {
                    return page;
                }
                // SAFETY: it has just been made for this thread.
                unsafe {
                    (*page).committed.set(0);
                    if !system::COMMITS {
                        system::commit(REGION.start(page), bytes);
                    }
                }
                page
            },
        };
        // SAFETY: as above.
        let this = unsafe { &*page };
        this.free.set(null_mut());
        this.start.set(REGION.start(page).addr());
        this.bytes.set(bytes);
        this.next.set(null_mut());
        this.previous.set(null_mut());
        this.in_use.set(0);
        this.room.set((bytes / size) as u32);
        this.kept.set(0);
        this.class.set(class as u8);
        this.given.set(0);
        this.remote.store(0, Relaxed);
        this.block_size.store(size, Relaxed);
        this.divided.store(0, Relaxed);
        this.heap.store(std::ptr::from_ref(heap).cast_mut(), Release);
        page
    }

    /// A page with one block of at least `bytes`, or null.
    pub fn new_large(bytes: usize, align: usize) -> *const Page {
        let Some(bytes) = bytes.checked_next_multiple_of(system::GRAIN) else {
            return null_mut();
        };
        if align <= SLICE
            && let Some(page) = spare::take_large(bytes)
        {
            return page;
        }
        let slices = bytes.div_ceil(SLICE);
        let page = if align <= SLICE {
            REGION.take(slices, Kind::Large)
        } else {
            REGION.take_aligned(slices, align, Kind::Large)
        };
        if page.is_null() {
            return page;
        }
        // SAFETY: it has just been made for this thread, and nobody uses its memory yet.
        unsafe {
            (*page).heap.store(null_mut(), Relaxed);
            (*page).block_size.store(bytes, Relaxed);
            (*page).is_used.set(false);
            if !system::commit(REGION.start(page), bytes) {
                REGION.give(page);
                return null_mut();
            }
        }
        page
    }

    /// Changes the size of a large block where it is, if there is room.
    ///
    /// # Safety
    /// The block belongs to the caller.
    pub unsafe fn resize_large(&self, bytes: usize) -> bool {
        let Some(bytes) = bytes.checked_next_multiple_of(system::GRAIN) else {
            return false;
        };
        let (had, start) = (self.block_size(), REGION.start(self));
        let page = std::ptr::from_ref(self).cast_mut();
        let (slices, had_slices) = (bytes.div_ceil(SLICE), had.div_ceil(SLICE));
        // SAFETY: the caller's. Memory goes back before its slices do, and new memory is made
        // usable once they are there.
        unsafe {
            if bytes < had {
                system::give_back(start.add(bytes), had - bytes);
                REGION.resize(page, slices);
            } else if bytes > had {
                if slices > had_slices && !REGION.resize(page, slices) {
                    return false;
                }
                if !system::commit(start.add(had), bytes - had) {
                    REGION.resize(page, had_slices);
                    return false;
                }
            }
        }
        self.block_size.store(bytes, Relaxed);
        true
    }

    /// How many bytes of the system's the page has, at most.
    pub fn held(&self) -> usize {
        match self.kind() {
            Kind::Large => self.block_size(),
            _ => (self.committed.get() as usize).next_multiple_of(system::GRAIN),
        }
    }

    /// Whether nothing in it has been given back by [`Page::give_pieces`].
    pub fn is_whole(&self) -> bool {
        self.kind() == Kind::Large || self.given.get() == 0
    }

    pub fn slices(&self) -> usize {
        self.slices.load(Relaxed) as usize
    }

    /// Gives the page back to the region.
    ///
    /// # Safety
    /// Nobody uses it or knows of it any more.
    pub unsafe fn release(&self) {
        // SAFETY: the caller's.
        unsafe {
            system::give_back(REGION.start(self), self.held());
            REGION.give(std::ptr::from_ref(self).cast_mut());
        }
    }

    #[inline(always)]
    fn seal_with(block: *mut Block, base: usize, secret: usize) -> usize {
        // For null, any number that is no block will do. The first slice has none.
        let offset = if block.is_null() { 0 } else { block.addr() - base };
        offset ^ secret
    }

    #[inline(always)]
    fn seal(block: *mut Block) -> usize {
        Self::seal_with(block, REGION.base(), REGION.secret())
    }

    /// Takes a block out of the list. Null if there is none.
    #[inline(always)]
    pub fn pop(&self) -> *mut u8 {
        let block = self.free.get();
        if block.is_null() {
            return null_mut();
        }
        // SAFETY: what is in the list is free, and in this page.
        self.free.set(self.next_of(unsafe { &*block }));
        self.in_use.set(self.in_use.get() + 1);
        block.cast()
    }

    /// Somebody may have written into a block after freeing it. That must not lead anywhere else.
    #[inline(always)]
    fn next_of(&self, block: &Block) -> *mut Block {
        let offset = block.next ^ REGION.secret();
        if offset == 0 {
            return null_mut();
        }
        let address = REGION.base().wrapping_add(offset);
        if address.wrapping_sub(self.start.get()) >= self.bytes.get() || offset % 8 != 0 {
            damaged();
        }
        std::ptr::with_exposed_provenance_mut(address)
    }

    /// Puts a block back. Returns whether there is more to do, see [`Heap::after_free`].
    ///
    /// # Safety
    /// The block is of this page, was given out, and nobody uses it any more. The page belongs to
    /// this thread.
    #[inline(always)]
    pub unsafe fn push(&self, block: *mut u8) -> bool {
        let block = block.cast::<Block>();
        // SAFETY: the caller's.
        unsafe { (*block).next = Self::seal(self.free.get()) };
        self.free.set(block);
        let left = self.in_use.get().wrapping_sub(1);
        self.in_use.set(left);
        // Either none is left, or the page was full.
        left.wrapping_sub(1) >= IS_FULL - 1
    }

    /// Puts a block back from another thread than the page's. If that returns true, the caller must
    /// hand the page to its heap, see [`Heap::wake`].
    ///
    /// # Safety
    /// The block is of this page, was given out, and nobody uses it any more. As soon as this is
    /// done the page may be gone, unless it returns true.
    pub unsafe fn push_remote(&self, block: *mut u8) -> bool {
        let block = block.cast::<Block>();
        let mut current = self.remote.load(Relaxed);
        loop {
            let first = std::ptr::with_exposed_provenance_mut(current & !FLAGS);
            // SAFETY: the caller's.
            unsafe { (*block).next = Self::seal(first) };
            let wakes = current & FLAGS == FULL;
            let flags = if wakes { WAKING } else { current & WAKING };
            let new = block.expose_provenance() | flags;
            match self.remote.compare_exchange_weak(current, new, AcqRel, Relaxed) {
                Ok(_) => return wakes,
                Err(now) => current = now,
            }
        }
    }

    /// Fetches the blocks that other threads have freed.
    pub fn collect(&self) {
        if self.remote.load(Relaxed) & !FLAGS == 0 {
            return;
        }
        let first = self.remote.fetch_and(FLAGS, AcqRel) & !FLAGS;
        let first = std::ptr::with_exposed_provenance_mut::<Block>(first);
        let mut last = first;
        let mut count = 1;
        loop {
            // SAFETY: they are free blocks of this page, and nobody else has them.
            let next = self.next_of(unsafe { &*last });
            if next.is_null() {
                break;
            }
            last = next;
            count += 1;
            if count > self.room.get() {
                damaged();
            }
        }
        // SAFETY: as above.
        unsafe { (*last).next = Self::seal(self.free.get()) };
        self.free.set(first);
        if count > self.in_use.get() & !IS_FULL {
            damaged();
        }
        self.in_use.set(self.in_use.get() - count);
    }

    /// Divides off some more blocks. False if there is no more room.
    pub fn divide(&self) -> bool {
        let (size, divided) = (self.block_size(), self.divided.load(Relaxed));
        let bytes = self.bytes.get();
        let committed = self.committed.get() as usize;
        // Sanderling: on Windows, divide in larger batches (16 KiB fresh, 32 KiB when already
        // fully committed e.g. reused from `spare` or post-64 KiB commit) to cut `Page::divide`
        // frequency while preserving Linux's 4 KiB lazy-faulting granularity.
        let step = if cfg!(windows) {
            if committed >= bytes { 32 << 10 } else { 16 << 10 }
        } else {
            STEP
        };
        let count = ((step / size) as u32).max(1).min(self.room.get() - divided);
        if count == 0 {
            return false;
        }
        let start = REGION.start(self);
        let from = divided as usize * size;
        let end = from + count as usize * size;
        if end > committed && !system::COMMITS {
            self.committed.set(end as u32);
        } else if end > committed {
            let commit_step = if bytes > SLICE { MEDIUM_COMMIT_STEP } else { COMMIT_STEP };
            let more = (end - committed).next_multiple_of(commit_step);
            let more = more.min(bytes - committed);
            // SAFETY: this part of the page has not been used since the system gave it.
            if !unsafe { system::commit(start.add(committed), more) } {
                return false;
            }
            self.committed.set((committed + more) as u32);
        }
        // Sanderling: hoist region base/secret, page start, and block size out of the inner
        // free-list initialization loop so dividing blocks avoids per-block table lookups/atomics.
        let (base, secret) = (REGION.base(), REGION.secret());
        let mut next = self.free.get();
        // SAFETY: `from..end` lies within `0..bytes` and is committed above.
        unsafe {
            let mut ptr = start.add(end);
            for _ in 0..count {
                ptr = ptr.sub(size);
                let block = ptr.cast::<Block>();
                (*block).next = Self::seal_with(next, base, secret);
                next = block;
            }
        }
        self.free.set(next);
        self.divided.store(divided + count, Relaxed);
        true
    }

    /// How much of a page goes back to the system at once, so that a bit for each fits into a number.
    fn piece(&self) -> usize {
        (self.bytes.get() / 64).max(system::GRAIN)
    }

    /// Whether a block reaches into one of the `pieces`.
    fn reaches_into(&self, block: usize, pieces: u64) -> bool {
        let (size, piece) = (self.block_size(), self.piece());
        let (first, last) = (block * size / piece, ((block + 1) * size - 1) / piece);
        pieces >> first & (u64::MAX >> (63 - (last - first))) != 0
    }

    /// Gives back the pieces in which no block is in use, though some are elsewhere in the page.
    /// Reads and writes free blocks, so it takes about a millisecond for a hundred pages.
    pub fn give_pieces(&self) {
        let (size, piece) = (self.block_size(), self.piece());
        let divided = self.divided.load(Relaxed) as usize;
        let (given, in_use) = (self.given.get(), (self.in_use.get() & !IS_FULL) as usize);
        let already = given.count_ones() as usize * piece;
        if (divided - in_use) * size < already + piece {
            return;
        }
        let mut is_free = [0_u64; MOST_BLOCKS / 64];
        let mut next = self.free.get();
        let mut count = 0;
        while !next.is_null() {
            count += 1;
            let block = (next.addr() - self.start.get()) / size;
            if count > divided || block >= divided {
                damaged();
            }
            is_free[block / 64] |= 1 << (block % 64);
            // SAFETY: what is in the list is free, and in this page.
            next = self.next_of(unsafe { &*next });
        }
        let is_free = |block: usize| is_free[block / 64] >> (block % 64) & 1 != 0;
        // Only what has been divided off counts: the rest has not been touched.
        let mut pieces = given;
        for i in 0..divided * size / piece {
            let blocks = i * piece / size..=((i + 1) * piece - 1) / size;
            if given >> i & 1 == 0
                && blocks.into_iter().all(|b| is_free(b) || self.reaches_into(b, given))
            {
                pieces |= 1 << i;
            }
        }
        if pieces == given {
            return;
        }
        // The rest makes a new list, with the first block first.
        let mut next = null_mut();
        for block in (0..divided).rev() {
            if is_free(block) && !self.reaches_into(block, pieces) {
                next = self.link(block, next);
            }
        }
        self.free.set(next);
        self.given.set(pieces);
        let mut new = pieces & !given;
        while new != 0 {
            let first = new.trailing_zeros() as usize;
            let count = (new >> first).trailing_ones() as usize;
            // SAFETY: the blocks in there are free, and nothing leads to them any more.
            unsafe { system::give_back(REGION.start(self).add(first * piece), count * piece) };
            new &= !(u64::MAX >> (64 - count) << first);
        }
    }

    /// Takes back some of what [`Page::give_pieces`] gave away, until there is a free block. False if
    /// there is nothing to take, or the system has no more memory.
    pub fn take_pieces(&self) -> bool {
        let (size, piece) = (self.block_size(), self.piece());
        let divided = self.divided.load(Relaxed) as usize;
        // Sanderling: coalesce contiguous given-back pieces into a single `system::commit`
        // syscall (matching `give_pieces`), capped at `COMMIT_STEP` (or enough to span any single
        // block) so medium 512 KiB pages do not fault in the whole page for one allocation.
        let max_count = (COMMIT_STEP / piece).max(size.div_ceil(piece) + 1);
        while self.given.get() != 0 {
            let old_given = self.given.get();
            let first = old_given.trailing_zeros() as usize;
            let count = ((old_given >> first).trailing_ones() as usize).min(max_count);
            // SAFETY: the contiguous run lies inside the page, and nobody uses those pieces.
            if !unsafe { system::commit(REGION.start(self).add(first * piece), count * piece) } {
                return false;
            }
            let mask = (u64::MAX >> (64 - count)) << first;
            let given = old_given & !mask;
            self.given.set(given);
            let end = (((first + count) * piece - 1) / size + 1).min(divided);
            let mut next = self.free.get();
            for block in (first * piece / size..end).rev() {
                if !self.reaches_into(block, given) {
                    next = self.link(block, next);
                }
            }
            self.free.set(next);
            if !next.is_null() {
                return true;
            }
        }
        false
    }

    /// Makes a block the first of a list that goes on with `next`. It must be divided off, free, and
    /// in memory that is there.
    fn link(&self, block: usize, next: *mut Block) -> *mut Block {
        // SAFETY: see above.
        unsafe {
            let block = REGION.start(self).add(block * self.block_size()).cast::<Block>();
            (*block).next = Self::seal(next);
            block
        }
    }

    pub fn has_free(&self) -> bool {
        !self.free.get().is_null()
    }

    /// Says that no block is free. False if another thread has just freed one.
    pub fn set_full(&self) -> bool {
        let mut current = self.remote.load(Relaxed);
        loop {
            if current & !FLAGS != 0 {
                return false;
            }
            match self.remote.compare_exchange_weak(current, current | FULL, AcqRel, Relaxed) {
                Ok(_) => break,
                Err(now) => current = now,
            }
        }
        self.in_use.set(self.in_use.get() | IS_FULL);
        true
    }

    pub fn is_full(&self) -> bool {
        self.in_use.get() & IS_FULL != 0
    }

    /// Says that there are free blocks again.
    pub fn clear_full(&self) {
        self.remote.fetch_and(!FULL, AcqRel);
        self.in_use.set(self.in_use.get() & !IS_FULL);
    }

    /// The heap has heard that the page has free blocks. False if that is not so any more.
    pub fn clear_waking(&self) -> bool {
        self.remote.fetch_and(!WAKING, AcqRel) & FULL == 0
    }

    /// Whether it can go: no block is in use, and no other thread still has to do with it.
    pub fn is_unused(&self) -> bool {
        self.in_use.get() == 0 && self.remote.load(Acquire) == 0
    }

    pub fn is_underflown(&self) -> bool {
        self.in_use.get() == u32::MAX
    }
}

/// Going on could do anything.
#[cold]
#[inline(never)]
pub fn damaged() -> ! {
    std::process::abort();
}
