//! What is set aside takes no room, and is still there when somebody looks at it. Alone in its program,
//! as other threads would use memory meanwhile.
#![cfg(windows)]

use sanderling_memory::{Allocator, set_aside};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

#[global_allocator]
static ALLOCATOR: Allocator = Allocator;

fn resident() -> usize {
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    assert_ne!(unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) }, 0);
    counters.WorkingSetSize
}

#[test]
fn keeps_what_it_holds() {
    const SIZE: usize = 64 << 20;
    let held: Vec<u32> = (0..SIZE as u32 / 4).collect();
    assert!(resident() > SIZE);
    set_aside();
    assert!(resident() < SIZE / 4, "{} bytes stay", resident());
    assert!(held.iter().zip(0..).all(|(&number, expected)| number == expected));
}
