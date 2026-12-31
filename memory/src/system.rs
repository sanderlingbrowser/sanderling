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
    /// The smallest piece that the system hands out.
    pub const GRAIN: usize = if cfg!(target_vendor = "apple") { 16 << 10 } else { 4 << 10 };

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
        let result = unsafe { libc::madvise(start.cast(), bytes, ADVICE) };
        // It fails for memory that is locked, which would then not be zero.
        if RETURNS_ZERO && result != 0 {
            // SAFETY: the caller's.
            unsafe { start.write_bytes(0, bytes) };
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
