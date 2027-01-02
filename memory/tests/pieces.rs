//! A few blocks that stay do not keep the memory around them. Alone in its program, as other threads
//! would use the addresses that it looks at.
#![cfg(target_os = "linux")]

use std::alloc::{GlobalAlloc, Layout};

use sanderling_memory::{Allocator, collect};

#[global_allocator]
static ALLOCATOR: Allocator = Allocator;

/// How large the system's pages are. On ARM, that is not the same everywhere.
fn page() -> usize {
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) as usize }
}

fn make(layout: Layout, mark: u8) -> *mut u8 {
    let block = unsafe { ALLOCATOR.alloc(layout) };
    unsafe { block.write_bytes(mark, layout.size()) };
    block
}

fn check(block: *mut u8, size: usize, mark: u8) {
    let held = unsafe { std::slice::from_raw_parts(block, size) };
    assert!(held.iter().all(|&byte| byte == mark), "a block of {size} was changed");
}

fn resident(pages: &[usize]) -> usize {
    let page = page();
    let is_there = |index: &&usize| {
        let mut state = 0;
        let start = std::ptr::without_provenance_mut(**index * page);
        assert_eq!(unsafe { libc::mincore(start, page, &mut state) }, 0);
        state & 1 != 0
    };
    pages.iter().filter(is_there).count() * page
}

#[test]
fn what_lies_between_blocks_goes_back() {
    // Sizes with pages of 64 KiB and of 512 KiB, some of which do not divide the system's pages.
    for size in [16, 48, 256, 1408, 5120, 11 << 10, 64 << 10] {
        let layout = Layout::from_size_align(size, 8).unwrap();
        let count = (16 << 20) / size;
        // One in every 256 KiB stays.
        let every = (256 << 10) / size + 1;
        let mut blocks: Vec<_> = (0..count).map(|_| make(layout, 1)).collect();
        let mut kept = Vec::with_capacity(count / every + 1);
        let reached = |block: &*mut u8| block.addr() / page()..=(block.addr() + size - 1) / page();
        let mut pages: Vec<_> = blocks.iter().flat_map(reached).collect();
        pages.sort_unstable();
        pages.dedup();
        assert!(resident(&pages) >= count * size);
        for (i, block) in blocks.drain(..).enumerate() {
            if i % every == 0 {
                kept.push(block);
            } else {
                unsafe { ALLOCATOR.dealloc(block, layout) };
            }
        }
        for _ in 0..2 {
            collect();
            let left = resident(&pages);
            // Each keeps the pieces that it lies in, of up to 16 KiB, or more if pages are larger.
            let around = 2 * page().max(16 << 10);
            let most = kept.len() * (size + around) + (256 << 10);
            assert!(left < most, "{left} bytes stay for blocks of {size}");
        }
        // All of it can be used again, and nothing lies on what was kept.
        blocks.extend((0..count).map(|_| make(layout, 2)));
        kept.iter().for_each(|&block| check(block, size, 1));
        blocks.iter().for_each(|&block| check(block, size, 2));
        for block in blocks.into_iter().chain(kept) {
            unsafe { ALLOCATOR.dealloc(block, layout) };
        }
        collect();
        // A page or two may have blocks of the test program itself.
        assert!(resident(&pages) < 256 << 10, "blocks of {size}");
    }
}
