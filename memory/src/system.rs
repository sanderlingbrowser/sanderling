//! What the operating system does with memory: set addresses aside, fill them, take memory back.

#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

#[cfg(unix)]
mod unix {
    use std::ptr::null_mut;

    /// Whether memory has to be asked for before its first use. Here it comes by itself.
    pub const COMMITS: bool = false;
    /// Whether memory that was given back is zero when it is used again.
    pub const RETURNS_ZERO: bool = !cfg!(target_vendor = "apple");
    /// The smallest piece that the system hands out. On ARM, Linux has 4, 16 or 64 KiB, as its kernel
    /// was built. 16 suits the Raspberry Pi 5 and Macs, and [`give_back`] sees to the rest.
    pub const GRAIN: usize = if cfg!(any(target_vendor = "apple", target_arch = "aarch64")) {
        16 << 10
    } else {
        4 << 10
    };

    /// Sets addresses aside, or returns null.
    pub fn reserve(bytes: usize) -> *mut u8 {
        // SAFETY: a new mapping touches nothing that is there.
        let start = unsafe {
            libc::mmap(
                null_mut(),
                bytes,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if start == libc::MAP_FAILED { null_mut() } else { start.cast() }
    }

    /// Makes memory usable. It may hold anything if [`RETURNS_ZERO`] is false.
    ///
    /// # Safety
    /// The range is reserved, nobody uses it, and it begins and ends at a multiple of [`GRAIN`].
    pub unsafe fn commit(start: *mut u8, bytes: usize) -> bool {
        // Tells the system to count it again. It works without that too.
        #[cfg(target_vendor = "apple")]
        // SAFETY: the caller's.
        unsafe {
            libc::madvise(start.cast(), bytes, libc::MADV_FREE_REUSE);
        }
        let _ = (start, bytes);
        true
    }

    /// Milliseconds since some time. They start again after 49 days.
    pub fn now() -> u32 {
        // Exact to some milliseconds, and takes only a few nanoseconds.
        #[cfg(target_os = "linux")]
        const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC_COARSE;
        #[cfg(not(target_os = "linux"))]
        const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: there is room for the time. If it failed, it would stay the same.
        unsafe { libc::clock_gettime(CLOCK, &raw mut time) };
        (time.tv_sec as u32).wrapping_mul(1000).wrapping_add((time.tv_nsec / 1_000_000) as u32)
    }

    /// Gives the memory back and keeps the addresses.
    ///
    /// # Safety
    /// As with [`commit`]. What the range held is lost.
    pub unsafe fn give_back(start: *mut u8, bytes: usize) {
        #[cfg(target_vendor = "apple")]
        const ADVICE: i32 = libc::MADV_FREE_REUSABLE;
        #[cfg(not(target_vendor = "apple"))]
        const ADVICE: i32 = libc::MADV_DONTNEED;
        // SAFETY: the caller's.
        let result = unsafe { advise(start, bytes, ADVICE) };
        // It fails for memory that is locked, which would then not be zero.
        if RETURNS_ZERO && result != 0 {
            // SAFETY: the caller's.
            unsafe { start.write_bytes(0, bytes) };
        }
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[inline(always)]
    unsafe fn advise(start: *mut u8, bytes: usize, advice: i32) -> i32 {
        // SAFETY: the caller's.
        unsafe { libc::madvise(start.cast(), bytes, advice) }
    }

    /// The system rounds the length up to whole pages, and would take what lies behind the range.
    ///
    /// In a function of its own, so that the record of what runs often fits those that call it.
    ///
    /// # Safety
    /// Nobody uses the range.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[inline(never)]
    unsafe extern "C" fn advise(start: *mut u8, bytes: usize, advice: i32) -> i32 {
        // SAFETY: the caller's, and what is given back is in the range.
        unsafe {
            let (start, bytes) = whole_pages(start, bytes, page_size());
            libc::madvise(start.cast(), bytes, advice)
        }
    }

    /// How large the pages of this kernel are.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn page_size() -> usize {
        use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
        static SIZE: AtomicUsize = AtomicUsize::new(0);
        let known = SIZE.load(Relaxed);
        if known != 0 {
            return known;
        }
        // SAFETY: it only reads a number, and allocates nothing.
        let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let size = usize::try_from(size).ok().filter(|size| size.is_power_of_two());
        let size = size.unwrap_or(64 << 10);
        SIZE.store(size, Relaxed);
        size
    }

    /// The whole pages in a range. What it holds before and behind them is made zero.
    ///
    /// # Safety
    /// Nobody uses the range.
    #[cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(dead_code))]
    unsafe fn whole_pages(start: *mut u8, bytes: usize, page: usize) -> (*mut u8, usize) {
        if (start.addr() | bytes) & (page - 1) == 0 {
            return (start, bytes);
        }
        let before = (start.addr().next_multiple_of(page) - start.addr()).min(bytes);
        let inside = (bytes - before) & !(page - 1);
        // SAFETY: all of it is in the range.
        unsafe {
            start.write_bytes(0, before);
            let end = start.add(before + inside);
            end.write_bytes(0, bytes - before - inside);
            (start.add(before), inside)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::whole_pages;

        #[test]
        fn takes_nothing_beside_the_range() {
            const PAGE: usize = 64;
            #[repr(align(64))]
            struct Memory([u8; 4 * PAGE]);
            for from in 0..4 * PAGE {
                for to in from..=4 * PAGE {
                    let mut memory = Memory([1; 4 * PAGE]);
                    let base = memory.0.as_mut_ptr();
                    // SAFETY: the range is in the memory.
                    let (start, bytes) = unsafe { whole_pages(base.add(from), to - from, PAGE) };
                    let start = start.addr() - base.addr();
                    assert!(bytes % PAGE == 0 && (bytes == 0 || start % PAGE == 0));
                    assert!(start >= from && start + bytes <= to);
                    for (at, &byte) in memory.0.iter().enumerate() {
                        let is_left = !(from..to).contains(&at) || (start..start + bytes).contains(&at);
                        assert_eq!(byte, u8::from(is_left), "{at} of {from}..{to}");
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
mod windows {
    use std::ptr::null;

    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_DECOMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32EmptyWorkingSet, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::SystemInformation::{
        GetTickCount, GlobalMemoryStatusEx, MEMORYSTATUSEX,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    /// Whether memory has to be asked for before its first use. The system counts it from then on.
    pub const COMMITS: bool = true;
    /// Whether memory that was given back is zero when it is used again.
    pub const RETURNS_ZERO: bool = true;
    /// The smallest piece that the system hands out.
    pub const GRAIN: usize = 4 << 10;

    /// Sets addresses aside, or returns null.
    pub fn reserve(bytes: usize) -> *mut u8 {
        // SAFETY: a new reservation touches nothing that is there.
        unsafe { VirtualAlloc(null(), bytes, MEM_RESERVE, PAGE_READWRITE).cast() }
    }

    /// Makes memory usable. False if there is none left.
    ///
    /// # Safety
    /// The range is reserved, nobody uses it, and it begins and ends at a multiple of [`GRAIN`].
    pub unsafe fn commit(start: *mut u8, bytes: usize) -> bool {
        // SAFETY: the caller's.
        bytes == 0
            || !unsafe { VirtualAlloc(start.cast(), bytes, MEM_COMMIT, PAGE_READWRITE) }.is_null()
    }

    /// Milliseconds since the system started. They start again after 49 days.
    pub fn now() -> u32 {
        // SAFETY: it can be called at any time.
        unsafe { GetTickCount() }
    }

    /// Gives the memory back and keeps the addresses.
    ///
    /// # Safety
    /// As with [`commit`]. What the range held is lost.
    pub unsafe fn give_back(start: *mut u8, bytes: usize) {
        // With no bytes it would give back everything that was reserved.
        if bytes == 0 {
            return;
        }
        // SAFETY: the caller's.
        let done = unsafe { VirtualFree(start.cast(), bytes, MEM_DECOMMIT) };
        // Others may rely on the range being zero.
        if done == 0 {
            std::process::abort();
        }
    }

    /// How much memory the system has set aside for this process alone, in bytes.
    pub fn process_memory() -> Option<usize> {
        let mut counters = PROCESS_MEMORY_COUNTERS::default();
        let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        // SAFETY: there is room for `size` bytes.
        let done = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
        (done != 0 && counters.PagefileUsage > 0).then_some(counters.PagefileUsage)
    }

    fn status() -> Option<MEMORYSTATUSEX> {
        let mut status = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: `dwLength` says how much room there is.
        let done = unsafe { GlobalMemoryStatusEx(&mut status) };
        (done != 0).then_some(status)
    }

    /// How much of the computer's memory nobody uses, in bytes.
    pub fn unused_memory() -> Option<usize> {
        Some(status()?.ullAvailPhys as usize)
    }

    /// Whether the computer has hardly any memory left that nobody uses.
    pub fn is_memory_short() -> bool {
        status().is_some_and(|status| status.dwMemoryLoad >= 90)
    }

    /// Tells the system that this process will need hardly any of its memory soon. All of it keeps
    /// what it holds.
    pub fn set_aside() {
        // SAFETY: the handle always means this process and needs no closing.
        unsafe { K32EmptyWorkingSet(GetCurrentProcess()) };
    }
}
