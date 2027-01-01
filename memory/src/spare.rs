//! Pages and large blocks that were freed a moment ago. Programs often ask for the same again: for
//! the next elements, the next picture, the next piece of a file. Filling memory from the system
//! takes longer than using it, and holds up other threads that do so at the same time.

use std::ptr::null;

use crate::page::{Kind, Page, damaged};
use crate::region::Lock;
use crate::system;

/// How many bytes to keep at most, for the whole program.
// Sanderling: on Windows, `VirtualFree(MEM_DECOMMIT)` / `VirtualAlloc(MEM_COMMIT)` is much
// costlier than Unix `madvise`, so keep a larger warm spare pool across bursty page-load phases
// while preserving the existing Linux limits (and `memory/tests/spare.rs`). `release_memory()`
// still returns everything when idle.
const MOST: usize = if cfg!(windows) { 96 << 20 } else { 32 << 20 };
/// For how many milliseconds to keep it at most. Nothing looks after this while the program rests:
/// `release_memory` is for that.
const TIME: u32 = if cfg!(windows) { 10_000 } else { 1000 };
/// Larger blocks go back at once.
const LARGEST: usize = 8 << 20;
/// How many large blocks to look at for one that fits.
const LOOK: usize = 16;

static SPARE: Lock<Spare> = Lock::new(Spare {
    lists: [const { List { first: null(), last: null() } }; LISTS],
    bytes: 0,
});

/// Pages for small blocks, pages for medium blocks, and 8 size-class lists for large blocks.
// Sanderling: bucket large spare blocks into 8 doubling size-class intrusive lists
// (`<=128K`, `<=256K`, `<=512K`, `<=1M`, `<=2M`, `<=4M`, `<=8M`, `>8M`) so `take_large` finds a
// matching spare block in O(1) instead of missing past `LOOK` entries in a single unsorted list.
const LARGE_START: usize = 2;
const LARGE_LISTS: usize = 8;
const LISTS: usize = LARGE_START + LARGE_LISTS;

/// The newest one is first. Pages in here are nobody else's, and of [`Kind::Free`].
struct List {
    first: *const Page,
    last: *const Page,
}

struct Spare {
    lists: [List; LISTS],
    bytes: usize,
}

/// The list for pages with so many slices, which have blocks.
fn list(slices: usize) -> usize {
    usize::from(slices > 1)
}

/// Sanderling: maps a large-block byte size to its size-class list in `LARGE_START..LISTS`.
#[inline]
fn large_list(bytes: usize) -> usize {
    let bucket = if bytes <= 128 << 10 {
        0
    } else {
        (((bytes - 1) >> 17).ilog2() as usize + 1).min(LARGE_LISTS - 1)
    };
    LARGE_START + bucket
}

impl Spare {
    fn put(&mut self, list: usize, page: &Page, now: u32) {
        page.kept.set(now);
        self.bytes += page.held();
        page.set_kind(Kind::Free);
        let list = &mut self.lists[list];
        page.previous.set(null());
        page.next.set(list.first);
        // SAFETY: see `List`.
        match unsafe { list.first.as_ref() } {
            Some(next) => next.previous.set(page),
            None => list.last = page,
        }
        list.first = page;
    }

    fn remove(&mut self, at: usize, page: &Page) {
        let list = &mut self.lists[at];
        let (next, previous) = (page.next.replace(null()), page.previous.replace(null()));
        // SAFETY: see `List`.
        match unsafe { next.as_ref() } {
            Some(next) => next.previous.set(previous),
            None => list.last = previous,
        }
        // SAFETY: as above.
        match unsafe { previous.as_ref() } {
            Some(previous) => previous.next.set(next),
            None => list.first = next,
        }
        page.set_kind(if at >= LARGE_START { Kind::Large } else { Kind::Blocks });
        self.bytes -= page.held();
    }

    /// Takes out the oldest ones until no more than `most` bytes are left, and those that have been
    /// here for too long. They come as a list.
    fn shrink(&mut self, most: usize, now: u32) -> *const Page {
        let mut old = null();
        loop {
            let last = |list: usize| {
                // SAFETY: see `List`.
                let page = unsafe { self.lists[list].last.as_ref() }?;
                // Another thread may have looked at the clock before this one, and come later.
                Some((now.wrapping_sub(page.kept.get()).cast_signed().max(0), list, page))
            };
            let oldest = (0..LISTS).filter_map(last).max_by_key(|&(age, ..)| age);
            let Some((age, list, page)) = oldest else {
                return old;
            };
            if self.bytes <= most && age.cast_unsigned() <= TIME {
                return old;
            }
            self.remove(list, page);
            page.next.set(old);
            old = page;
        }
    }
}

/// A page for blocks with so many slices. It may hold anything.
pub fn take_blocks(slices: usize) -> Option<&'static Page> {
    let mut spare = SPARE.lock();
    // SAFETY: see `List`.
    let page = unsafe { spare.lists[list(slices)].first.as_ref() }?;
    spare.remove(list(slices), page);
    Some(page)
}

/// A large block with room for `bytes` that wastes little. It may hold anything.
pub fn take_large(bytes: usize) -> Option<&'static Page> {
    if bytes > LARGEST {
        return None;
    }
    let first = large_list(bytes);
    // Sanderling: also check the next bucket if the +12.5% size tolerance crosses a bucket edge.
    let last = large_list(bytes.saturating_add(bytes / 8));
    let mut spare = SPARE.lock();
    for at in first..=last {
        let mut next = spare.lists[at].first;
        for _ in 0..LOOK {
            // SAFETY: see `List`.
            let Some(page) = (unsafe { next.as_ref() }) else {
                break;
            };
            let size = page.block_size();
            if size >= bytes && size - bytes <= bytes / 8 {
                spare.remove(at, page);
                return Some(page);
            }
            next = page.next.get();
        }
    }
    None
}

/// Keeps a page for a while instead of giving it back.
///
/// # Safety
/// Nobody uses it or knows of it any more. For a large block, somebody may do so wrongly: then this
/// stops the program.
pub unsafe fn keep(page: &Page) {
    if matches!(page.kind(), Kind::Free | Kind::Inner) {
        damaged();
    }
    // Sanderling: clear owning heap before pooling/releasing so `block_info()` never treats a
    // freed or recycled page as belonging to its former thread's heap.
    page.clear_heap();
    if page.held() > LARGEST || !page.is_whole() {
        // SAFETY: the caller's.
        unsafe { page.release() };
        return;
    }
    let now = system::now();
    let old = {
        let mut spare = SPARE.lock();
        let list = match page.kind() {
            Kind::Large => large_list(page.block_size()),
            Kind::Blocks => list(page.slices()),
            // Freed twice, by two threads at once.
            Kind::Free | Kind::Inner => damaged(),
        };
        page.is_used.set(true);
        spare.put(list, page, now);
        spare.shrink(MOST, now)
    };
    release(old);
}

/// Gives all of them back.
pub fn collect() {
    let old = SPARE.lock().shrink(0, 0);
    release(old);
}

/// Without the lock, as this takes a while.
fn release(mut next: *const Page) {
    // SAFETY: they have been taken out, so nobody else has them.
    while let Some(page) = unsafe { next.as_ref() } {
        next = page.next.replace(null());
        unsafe { page.release() };
    }
}
