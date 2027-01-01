//! Sanderling's memory allocator, in Rust alone.
//!
//! Each thread has pages of its own, with blocks of one size each, so that taking and freeing a
//! block needs no lock and touches little memory. Blocks that another thread frees go into a list of
//! their page, which its own thread empties when it runs out. Memory that is no longer needed goes
//! back to the system at once, because browsers are judged by how much they keep.
//!
//! The design follows what mimalloc has shown to work well (Leijen, Zorn and de Moura, "Mimalloc:
//! Free List Sharding in Action", 2019). The code is our own. It differs in these points:
//! - All memory lies in one stretch of addresses, so asking whether an address is ours is cheap.
//!   The garbage collector of our JavaScript engine asks that for every word on the stack.
//! - What is known about pages is kept apart from them, where writing past the end of a block does
//!   not reach it.
//! - The links between free blocks are mixed with a secret and checked when they are followed, so
//!   that writing to a freed block stops the program instead of giving an attacker a pointer.
//! - The pages of a thread that ends go to the next one that begins, all together.

mod heap;
mod page;
mod region;
mod sizes;
mod spare;
mod system;

use std::alloc::{GlobalAlloc, Layout};
use std::ptr::null_mut;

use page::{Kind, Page};
use region::REGION;
#[cfg(windows)]
pub use system::process_memory;

/// For `#[global_allocator]`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Allocator;

/// The size to ask for so that blocks begin at multiples of `align`.
#[inline(always)]
fn padded(size: usize, align: usize) -> usize {
    // Blocks of a size that is a multiple of a power of two begin at multiples of it.
    if align <= 8 { size } else { (size.max(1) + align - 1) & !(align - 1) }
}

#[inline(always)]
fn allocate(size: usize, align: usize) -> *mut u8 {
    let size = padded(size, align);
    if size <= sizes::LARGEST {
        heap::mine().allocate(sizes::class(size))
    } else {
        allocate_large(size, align)
    }
}

#[cold]
#[inline(never)]
fn allocate_large(size: usize, align: usize) -> *mut u8 {
    if size > isize::MAX as usize {
        return null_mut();
    }
    let page = Page::new_large(size, align);
    if page.is_null() { null_mut() } else { REGION.start(page) }
}

/// # Safety
/// The block came from this allocator, and nobody uses it any more.
#[inline(always)]
unsafe fn free(block: *mut u8) {
    let heap = heap::mine();
    // SAFETY: the caller's.
    unsafe {
        let page = &*REGION.page(block.addr());
        if std::ptr::eq(page.heap(), heap) {
            heap.free(page, block);
        } else {
            heap::free_elsewhere(page, block);
        }
    }
}

/// # Safety
/// As with [`GlobalAlloc::realloc`].
unsafe fn reallocate(block: *mut u8, old: usize, new: usize, align: usize) -> *mut u8 {
    // SAFETY: the caller's.
    let page = unsafe { &*REGION.page(block.addr()) };
    let (size, padded) = (page.block_size(), padded(new, align));
    if page.kind() == Kind::Large {
        // SAFETY: the caller's.
        if padded > sizes::LARGEST && unsafe { page.resize_large(padded) } {
            return block;
        }
    } else if padded <= size && padded >= size / 2 {
        return block;
    }
    let to = allocate(new, align);
    if !to.is_null() {
        // SAFETY: both have room for this, and the new block is not the old one.
        unsafe {
            to.copy_from_nonoverlapping(block, old.min(new));
            free(block);
        }
    }
    to
}

// SAFETY: blocks are as large and as aligned as asked for, and nobody else gets them until they are
// freed. Nothing here panics.
//
// These are called from everywhere. Copies of them in all those places made the program 12 MB larger.
unsafe impl GlobalAlloc for Allocator {
    #[inline(never)]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        allocate(layout.size(), layout.align())
    }

    #[inline(never)]
    unsafe fn dealloc(&self, block: *mut u8, _: Layout) {
        // SAFETY: the caller's.
        unsafe { free(block) }
    }

    #[inline(never)]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let block = allocate(layout.size(), layout.align());
        // Large blocks are mostly new from the system.
        let is_zero = |block: *mut u8| {
            system::RETURNS_ZERO
                && padded(layout.size(), layout.align()) > sizes::LARGEST
                // SAFETY: it has just been given out.
                && !unsafe { &*REGION.page(block.addr()) }.is_used.get()
        };
        if !block.is_null() && !is_zero(block) {
            // SAFETY: it is as large.
            unsafe { block.write_bytes(0, layout.size()) };
        }
        block
    }

    #[inline(never)]
    unsafe fn realloc(&self, block: *mut u8, layout: Layout, new: usize) -> *mut u8 {
        // SAFETY: the caller's.
        unsafe { reallocate(block, layout.size(), new, layout.align()) }
    }
}

/// The size of the block that an address is in, or 0 if it is in none. Any address may be asked for.
/// Blocks that have been freed may still count.
///
/// The memory at the address may be gone by the time this returns, if another thread is giving it back.
/// Whoever does not own the block must read it through the system, which can refuse.
#[inline]
pub fn size_of_block(address: usize) -> usize {
    REGION.find(address).map_or(0, |page| page.size_at(address))
}

/// Sanderling: returns `(block_start, block_size, is_mine_committed)` for the block containing
/// `address`, or `None` if `address` is outside allocated memory. When `is_mine_committed` is
/// `true`, the block lies inside a fully committed, whole (`given == 0`) page owned exclusively
/// by this thread's heap, so this thread can read it directly without a kernel probe provided no
/// allocator calls occur between this check and the read.
#[inline]
pub fn block_info(address: usize) -> Option<(usize, usize, bool)> {
    REGION.find(address).and_then(|page| page.block_info(address))
}

/// Whether an address is in memory that this allocator has given out, or could.
#[inline]
pub fn is_ours(address: usize) -> bool {
    REGION.find(address).is_some()
}

/// Gives memory back to the system that this thread, and threads that have ended, do not need.
pub fn collect() {
    heap::collect();
}

/// `malloc`, for libraries that ask for one.
pub extern "C" fn malloc(size: usize) -> *mut std::ffi::c_void {
    if size > isize::MAX as usize {
        return null_mut();
    }
    allocate(size, 16).cast()
}

/// `free`.
///
/// # Safety
/// The block is null or came from this allocator, and nobody uses it any more.
pub unsafe extern "C" fn c_free(block: *mut std::ffi::c_void) {
    if !block.is_null() {
        // SAFETY: the caller's.
        unsafe { free(block.cast()) };
    }
}

/// `realloc`.
///
/// # Safety
/// As with [`c_free`], unless it returns null for a size above 0. Then the block stays as it is.
pub unsafe extern "C" fn realloc(
    block: *mut std::ffi::c_void,
    size: usize,
) -> *mut std::ffi::c_void {
    if block.is_null() || size > isize::MAX as usize {
        return if block.is_null() { malloc(size) } else { null_mut() };
    }
    let old = size_of_block(block.addr());
    // SAFETY: the caller's.
    unsafe { reallocate(block.cast(), old, size, 16).cast() }
}
