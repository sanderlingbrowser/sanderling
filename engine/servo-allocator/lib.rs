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
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let mut pages = statm.split_whitespace().skip(1).map(str::parse::<usize>);
    let (resident, shared) = (pages.next()?.ok()?, pages.next()?.ok()?);
    // SAFETY: This only reads a constant of the system.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    Some(resident.saturating_sub(shared) * usize::try_from(page_size).ok()?)
}

/// Sanderling: how much memory belongs to this process alone, in bytes. That is all of it, also
/// what the JavaScript engine and the graphics driver claimed. Takes some microseconds.
#[cfg(all(windows, mimalloc_enabled))]
pub fn process_memory() -> Option<usize> {
    use std::ptr::null_mut;

    let mut committed = 0;
    // SAFETY: mimalloc skips the values with null pointers. On Windows it asks the system for this
    // one, so it is not only about its own memory.
    unsafe {
        libmimalloc_sys::mi_process_info(
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut committed,
            null_mut(),
            null_mut(),
        )
    };
    (committed > 0).then_some(committed)
}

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
    all(windows, mimalloc_enabled)
)))]
pub fn process_memory() -> Option<usize> {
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

#[cfg(mimalloc_enabled)]
mod platform {
    use std::os::raw::c_void;

    use libmimalloc_sys::{
        mi_collect, mi_is_in_heap_region, mi_option_set, mi_option_t, mi_usable_size,
    };
    pub use mimalloc::MiMalloc as Allocator;

    /// Get the size of a heap block, or 0 if it was not allocated by this allocator.
    ///
    /// # Safety
    ///
    /// Passing a pointer to freed memory to this function results in undefined behavior.
    pub unsafe extern "C" fn usable_size(ptr: *const c_void) -> usize {
        unsafe {
            if !mi_is_in_heap_region(ptr) {
                return 0;
            }
            let size = mi_usable_size(ptr);
            #[cfg(feature = "allocation-tracking")]
            crate::ALLOC.note_allocation(ptr, size);
            size
        }
    }

    #[cfg(not(windows))]
    pub mod libc_compat {
        pub use libmimalloc_sys::{mi_free as free, mi_malloc as malloc, mi_realloc as realloc};
    }

    /// From mimalloc.h. `libmimalloc-sys` leaves it out.
    #[expect(non_upper_case_globals)]
    const mi_option_purge_delay: mi_option_t = 15;
    #[cfg(windows)]
    #[expect(non_upper_case_globals)]
    const mi_option_page_commit_on_demand: mi_option_t = 40;

    /// Sanderling: keep the heap small. Call this first thing in `main`.
    ///
    /// On Linux, mimalloc asks for huge pages, which keep a lot of memory that is never used.
    /// Its own option for this is read before `main`, so this has to tell the kernel directly.
    /// It then gives freed memory back after a second. Doing so at once costs little time.
    pub fn save_memory() {
        #[cfg(target_os = "linux")]
        unsafe {
            libc::prctl(libc::PR_SET_THP_DISABLE, 1, 0, 0, 0);
        }
        unsafe { mi_option_set(mi_option_purge_delay, 0) };
        // Windows sets memory aside as soon as a program claims it, used or not. mimalloc claims
        // blocks of up to 4 MiB for every size and thread, so let it do so bit by bit.
        #[cfg(windows)]
        unsafe {
            mi_option_set(mi_option_page_commit_on_demand, 1)
        };
    }

    /// Sanderling: gives freed memory back to the system, also that of threads which have ended.
    /// Takes some milliseconds, so call it only after a page has loaded or something
    /// large has closed. It does not reach memory that other running threads allocated.
    pub fn release_memory() {
        // SAFETY: These can be called at any time.
        unsafe {
            mi_collect(true);
            // The JavaScript engine does not use mimalloc but the system's allocator.
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            libc::malloc_trim(0);
            #[cfg(windows)]
            _heapmin();
        }
    }

    #[cfg(windows)]
    unsafe extern "C" {
        fn _heapmin() -> std::os::raw::c_int;
    }

    pub fn heap_reports() -> Vec<crate::HeapReport> {
        Vec::new()
    }
}

#[cfg(all(not(windows), not(jemalloc_enabled), not(mimalloc_enabled)))]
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

#[cfg(all(windows, not(mimalloc_enabled)))]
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
