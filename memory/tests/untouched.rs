//! What was made usable and never used goes back as well. Alone in its program, as other threads
//! would take memory meanwhile.
#![cfg(windows)]

use std::alloc::{GlobalAlloc, Layout};

use sanderling_memory::{Allocator, collect, process_memory};

#[global_allocator]
static ALLOCATOR: Allocator = Allocator;

#[test]
fn what_no_block_was_made_of_goes_back() {
    const COUNT: usize = 48;
    // One block of each size: each has a page of its own, of which it takes the start.
    let layouts: Vec<_> = (1..=COUNT)
        .map(|i| Layout::from_size_align(i * 8, 8).unwrap())
        .collect();
    let mut blocks = Vec::with_capacity(COUNT);
    for round in 1..=3 {
        for &layout in &layouts {
            let block = unsafe { ALLOCATOR.alloc(layout) };
            unsafe { block.write_bytes(round, layout.size()) };
            blocks.push(block);
        }
        let before = process_memory().unwrap();
        collect();
        let after = process_memory().unwrap();
        if round == 1 {
            // Of sizes that the test program itself uses there was a page already.
            assert!(before - after > 256 << 10, "only {} bytes went back", before - after);
        }
        // All of it can be used again.
        let more: Vec<_> = (layouts.iter().cycle().take(COUNT * 200))
            .map(|&layout| (unsafe { ALLOCATOR.alloc_zeroed(layout) }, layout))
            .collect();
        for &(block, layout) in &more {
            let held = unsafe { std::slice::from_raw_parts(block, layout.size()) };
            assert!(held.iter().all(|&byte| byte == 0));
            unsafe { block.write_bytes(0xa5, layout.size()) };
        }
        for (block, layout) in blocks.drain(..).zip(&layouts) {
            let held = unsafe { std::slice::from_raw_parts(block, layout.size()) };
            assert!(held.iter().all(|&byte| byte == round), "{layout:?} was changed");
            unsafe { ALLOCATOR.dealloc(block, *layout) };
        }
        for (block, layout) in more {
            unsafe { ALLOCATOR.dealloc(block, layout) };
        }
    }
}
