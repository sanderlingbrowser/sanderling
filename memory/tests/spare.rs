//! What was freed a moment ago is kept for the next use, but only so much of it, and none after
//! `collect`. Alone in its program, as other threads would use the same addresses.
#![cfg(target_os = "linux")]

use std::alloc::{GlobalAlloc, Layout};

use sanderling_memory::{Allocator, collect};

#[global_allocator]
static ALLOCATOR: Allocator = Allocator;

/// How large the system's pages are. On ARM, that is not the same everywhere.
fn page() -> usize {
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) as usize }
}

/// The limit, and some room for the test program itself.
const MOST: usize = (32 << 20) + (1 << 20);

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
fn keeps_a_little_for_a_while() {
    let large = Layout::from_size_align(100 << 10, 8).unwrap();
    for size in [48, 1408, 11 << 10, 64 << 10, 300 << 10, 5 << 20, 20 << 20] {
        let layout = Layout::from_size_align(size, 8).unwrap();
        let count = (80 << 20) / size;
        // Where pages are larger than what we count with, the last one of each block may stay.
        let edges = if page() > 16 << 10 { count * page() } else { 0 };
        for round in 0..3 {
            let blocks: Vec<_> = (0..count)
                .map(|_| unsafe {
                    // Whatever is used again must not show what it held.
                    let block = ALLOCATOR.alloc_zeroed(layout);
                    let held = std::slice::from_raw_parts(block, size);
                    assert!(held.iter().all(|&byte| byte == 0), "{size} in round {round}");
                    block.write_bytes(0xa5, size);
                    block
                })
                .collect();
            let reached = |block: &*mut u8| block.addr() / page()..=(block.addr() + size - 1) / page();
            let mut pages: Vec<_> = blocks.iter().flat_map(reached).collect();
            pages.sort_unstable();
            pages.dedup();
            blocks.iter().for_each(|&block| unsafe { ALLOCATOR.dealloc(block, layout) });
            let left = resident(&pages);
            assert!(left < MOST + edges, "{left} bytes stay of blocks of {size}");
            if size <= 5 << 20 {
                assert!(left > 16 << 20, "only {left} bytes stay of blocks of {size}");
                // Until something else is freed after a second.
                if round == 2 {
                    std::thread::sleep(std::time::Duration::from_millis(1100));
                    unsafe { ALLOCATOR.dealloc(ALLOCATOR.alloc(large), large) };
                    assert!(resident(&pages) < (2 << 20) + edges, "blocks of {size}");
                }
            }
            if round == 1 {
                collect();
                assert!(resident(&pages) < (1 << 20) + edges, "blocks of {size}");
            }
        }
    }
}
