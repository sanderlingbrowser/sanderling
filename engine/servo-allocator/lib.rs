/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Selecting the default global allocator for Servo, and exposing common
//! allocator introspection APIs for memory profiling.

use std::os::raw::c_void;

#[cfg(not(feature = "allocation-tracking"))]
#[global_allocator]
static ALLOC: Allocator = Allocator;

#[cfg(feature = "allocation-tracking")]
#[global_allocator]
static ALLOC: crate::tracking::AccountingAlloc<Allocator> =
    crate::tracking::AccountingAlloc::with_allocator(Allocator);

#[cfg(feature = "allocation-tracking")]
mod tracking;

pub fn is_tracking_unmeasured() -> bool {
    cfg!(feature = "allocation-tracking")
}

pub fn dump_unmeasured(_writer: impl std::io::Write) {
    #[cfg(feature = "allocation-tracking")]
    ALLOC.dump_unmeasured_allocations(_writer);
}

pub fn disable_unmeasured_tracking() {
    #[cfg(feature = "allocation-tracking")]
    ALLOC.disable();
}

pub struct HeapReport {
    pub path: &'static str,
    pub size: Option<usize>,
}

pub use crate::platform::*;

/// Sanderling: how much memory belongs to this process alone, in bytes. That is all of it, also
/// what the JavaScript engine and the graphics driver claimed. Takes some microseconds.
#[cfg(target_os = "linux")]
pub fn process_memory() -> Option<usize> {
    use std::fs::File;
    use std::os::unix::fs::FileExt;
    use std::sync::OnceLock;

    // It stays open, because a page process cannot open it any more once it is locked in.
    static FILE: OnceLock<Option<File>> = OnceLock::new();
    let file = FILE.get_or_init(|| File::open("/proc/self/statm").ok());
    let mut bytes = [0; 128];
    let length = file.as_ref()?.read_at(&mut bytes, 0).ok()?;
    let statm = std::str::from_utf8(&bytes[..length]).ok()?;
    let mut pages = statm.split_whitespace().skip(1).map(str::parse::<usize>);
    let (resident, shared) = (pages.next()?.ok()?, pages.next()?.ok()?);
    // SAFETY: This only reads a constant of the system.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    Some(resident.saturating_sub(shared) * usize::try_from(page_size).ok()?)
}

/// Sanderling: how much memory belongs to this process alone, in bytes. That is all of it, also
/// what the JavaScript engine and the graphics driver claimed. Takes some microseconds.
#[cfg(all(windows, sanderling_memory_enabled))]
pub use sanderling_memory::process_memory;

/// Sanderling: how much memory belongs to this process alone, in bytes. That is all of it, also
/// what the JavaScript engine and the graphics driver claimed. Takes some microseconds.
#[cfg(target_os = "macos")]
pub fn process_memory() -> Option<usize> {
    // SAFETY: the structure is plain numbers, for which zero is fine.
    let mut usage: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    // SAFETY: `usage` is the structure for this version, and any process may ask about itself.
    let result = unsafe {
        libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V4,
            (&raw mut usage).cast(),
        )
    };
    // What the Activity Monitor shows, with what is compressed.
    (result == 0)
        .then(|| usize::try_from(usage.ri_phys_footprint).ok())
        .flatten()
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    all(windows, sanderling_memory_enabled)
)))]
pub fn process_memory() -> Option<usize> {
    None
}

/// Sanderling: whether other programs could use what this one can do without, where that is easy to
/// know.
pub fn is_memory_short() -> bool {
    #[cfg(all(windows, sanderling_memory_enabled))]
    return sanderling_memory::is_memory_short();
    #[cfg(not(all(windows, sanderling_memory_enabled)))]
    false
}

/// Sanderling: how much of the computer's memory nobody uses, in bytes, where that is easy to know.
pub fn unused_memory() -> Option<usize> {
    #[cfg(all(windows, sanderling_memory_enabled))]
    return sanderling_memory::unused_memory();
    #[cfg(not(all(windows, sanderling_memory_enabled)))]
    None
}

type EnclosingSizeFn = unsafe extern "C" fn(*const c_void) -> usize;

/// # Safety
/// No restrictions. The passed pointer is never dereferenced.
/// This function is only marked unsafe because the MallocSizeOfOps APIs
/// requires an unsafe function pointer.
#[cfg(feature = "allocation-tracking")]
unsafe extern "C" fn enclosing_size_impl(ptr: *const c_void) -> usize {
    let (adjusted, size) = crate::ALLOC.enclosing_size(ptr);
    if size != 0 {
        crate::ALLOC.note_allocation(adjusted, size);
    }
    size
}

#[expect(non_upper_case_globals)]
#[cfg(feature = "allocation-tracking")]
pub static enclosing_size: Option<EnclosingSizeFn> = Some(crate::enclosing_size_impl);

#[expect(non_upper_case_globals)]
#[cfg(not(feature = "allocation-tracking"))]
pub static enclosing_size: Option<EnclosingSizeFn> = None;

#[cfg(jemalloc_enabled)]
mod platform {
    use std::ffi::CStr;
    use std::mem::size_of_val;
    use std::os::raw::c_void;
    use std::ptr;

    use tikv_jemalloc_sys::mallctl;
    pub use tikv_jemallocator::Jemalloc as Allocator;

    pub fn heap_reports() -> Vec<crate::HeapReport> {
        vec![
            crate::HeapReport {
                path: "jemalloc-heap-allocated",
                size: jemalloc_stat(c"stats.allocated"),
            },
            crate::HeapReport {
                path: "jemalloc-heap-active",
                size: jemalloc_stat(c"stats.active"),
            },
            crate::HeapReport {
                path: "jemalloc-heap-mapped",
                size: jemalloc_stat(c"stats.mapped"),
            },
        ]
    }

    fn jemalloc_stat(value_name: &CStr) -> Option<usize> {
        // Before we request the measurement of interest, we first send an "epoch"
        // request. Without that jemalloc gives cached statistics(!) which can be
        // highly inaccurate.
        let epoch_c_name = c"epoch";
        let mut epoch: u64 = 0;
        let epoch_ptr = &raw mut epoch;
        let mut epoch_len = size_of_val(&epoch);

        let mut value: usize = 0;
        let value_ptr = &raw mut value;
        let mut value_len = size_of_val(&value);

        // Using the same values for the `old` and `new` parameters is enough
        // to get the statistics updated.
        let rv = unsafe {
            mallctl(
                epoch_c_name.as_ptr(),
                epoch_ptr.cast(),
                &mut epoch_len,
                epoch_ptr.cast(),
                epoch_len,
            )
        };
        if rv != 0 {
            return None;
        }

        let rv = unsafe {
            mallctl(
                value_name.as_ptr(),
                value_ptr.cast(),
                &mut value_len,
                ptr::null_mut(),
                0,
            )
        };
        if rv != 0 {
            return None;
        }

        Some(value)
    }

    /// Get the size of a heap block.
    ///
    /// # Safety
    ///
    /// Passing a non-heap allocated pointer to this function results in undefined behavior.
    pub unsafe extern "C" fn usable_size(ptr: *const c_void) -> usize {
        let size = unsafe { tikv_jemallocator::usable_size(ptr) };
        #[cfg(feature = "allocation-tracking")]
        crate::ALLOC.note_allocation(ptr, size);
        size
    }

    /// Memory allocation APIs compatible with libc
    pub mod libc_compat {
        pub use tikv_jemalloc_sys::{free, malloc, realloc};
    }
}

#[cfg(sanderling_memory_enabled)]
mod platform {
    use std::os::raw::c_void;

    pub use sanderling_memory::Allocator;

    /// Get the size of a heap block, or 0 if it was not allocated by this allocator.
    ///
    /// # Safety
    ///
    /// None is needed: any address may be asked for.
    pub unsafe extern "C" fn usable_size(ptr: *const c_void) -> usize {
        let size = sanderling_memory::size_of_block(ptr.addr());
        #[cfg(feature = "allocation-tracking")]
        if size > 0 {
            crate::ALLOC.note_allocation(ptr, size);
        }
        size
    }

    #[cfg(not(windows))]
    pub mod libc_compat {
        pub use sanderling_memory::{c_free as free, malloc, realloc};
    }

    /// Sanderling: keep the heap small. Call this first thing in `main`.
    ///
    /// On Linux, the system may use huge pages, which keep a lot of memory that is never used.
    ///
    /// The decoders of films and the graphics driver use the C library's allocator there. It gives
    /// large blocks back when they are freed, but only until the first one is: then it takes blocks of
    /// that size for common, and keeps them for the thread. Each film has threads of its own, so the
    /// pictures of every film that was ever played stayed, about 30 MB for one in full HD. With a
    /// limit that is set, it does not learn.
    pub fn save_memory() {
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        // SAFETY: no preconditions.
        unsafe {
            libc::mallopt(libc::M_MMAP_THRESHOLD, 256 << 10);
            libc::mallopt(libc::M_TRIM_THRESHOLD, 1 << 20);
        }
        #[cfg(target_os = "linux")]
        unsafe {
            libc::prctl(libc::PR_SET_THP_DISABLE, 1, 0, 0, 0);
        }
    }

    /// Sanderling: gives freed memory back to the system, also that of threads which have ended.
    /// Takes some milliseconds, so call it only after a page has loaded or something
    /// large has closed. It does not reach memory that other running threads allocated.
    pub fn release_memory() {
        sanderling_memory::collect();
        // Libraries of the system, such as graphics drivers, use its own allocator.
        // SAFETY: These can be called at any time.
        unsafe {
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            libc::malloc_trim(0);
            #[cfg(windows)]
            _heapmin();
        }
    }

    /// Sanderling: tells the system that this process will need hardly any of its memory soon.
    /// Windows then uses the room for others, and brings back what is touched. Other systems find
    /// that out by themselves.
    pub fn set_memory_aside() {
        #[cfg(windows)]
        sanderling_memory::set_aside();
    }

    #[cfg(windows)]
    unsafe extern "C" {
        fn _heapmin() -> std::os::raw::c_int;
    }

    pub fn heap_reports() -> Vec<crate::HeapReport> {
        Vec::new()
    }
}

#[cfg(all(not(windows), not(jemalloc_enabled), not(sanderling_memory_enabled)))]
mod platform {
    pub use std::alloc::System as Allocator;
    use std::os::raw::c_void;

    /// Get the size of a heap block.
    ///
    /// # Safety
    ///
    /// Passing a non-heap allocated pointer to this function results in undefined behavior.
    pub unsafe extern "C" fn usable_size(ptr: *const c_void) -> usize {
        #[cfg(target_vendor = "apple")]
        unsafe {
            let size = libc::malloc_size(ptr);
            #[cfg(feature = "allocation-tracking")]
            crate::ALLOC.note_allocation(ptr, size);
            size
        }

        #[cfg(not(target_vendor = "apple"))]
        unsafe {
            let size = libc::malloc_usable_size(ptr as *mut _);
            #[cfg(feature = "allocation-tracking")]
            crate::ALLOC.note_allocation(ptr, size);
            size
        }
    }

    pub mod libc_compat {
        pub use libc::{free, malloc, realloc};
    }

    pub fn heap_reports() -> Vec<crate::HeapReport> {
        Vec::new()
    }
}

#[cfg(all(windows, not(sanderling_memory_enabled)))]
mod platform {
    pub use std::alloc::System as Allocator;
    use std::os::raw::c_void;

    use windows_sys::Win32::Foundation::FALSE;
    use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapSize, HeapValidate};

    /// Get the size of a heap block.
    ///
    /// # Safety
    ///
    /// Passing a non-heap allocated pointer to this function results in undefined behavior.
    pub unsafe extern "C" fn usable_size(mut ptr: *const c_void) -> usize {
        unsafe {
            let heap = GetProcessHeap();

            if HeapValidate(heap, 0, ptr) == FALSE {
                ptr = *(ptr as *const *const c_void).offset(-1)
            }

            let size = HeapSize(heap, 0, ptr) as usize;
            #[cfg(feature = "allocation-tracking")]
            crate::ALLOC.note_allocation(ptr, size);
            size
        }
    }

    pub fn heap_reports() -> Vec<crate::HeapReport> {
        Vec::new()
    }
}
