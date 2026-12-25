//! Memory straight from the system.
//!
//! An allocator puts things of one size next to each other, and has a page back only when all of them are gone. What is large, or
//! goes together, is better in pages of its own: they are gone at once, and can go and come back without a change of address.

#![no_std]
extern crate alloc;

use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;

/// Bytes in pages of their own, from the start of a page on. They are 0 at first.
pub struct Pages {
    start: NonNull<u8>,
    len: usize,
}

// SAFETY: it owns the bytes, as a `Box` does.
unsafe impl Send for Pages {}
// SAFETY: as above.
unsafe impl Sync for Pages {}

impl Pages {
    /// # Panics
    /// If `len` is 0.
    pub fn new(len: usize) -> Self {
        assert!(len > 0, "no pages are nowhere");
        let start = system::take(len).unwrap_or_else(|| Self::refused(len));
        Self { start, len }
    }

    fn refused(len: usize) -> ! {
        alloc::alloc::handle_alloc_error(core::alloc::Layout::array::<u8>(len).expect("less than there are addresses"))
    }

    pub fn start(&self) -> NonNull<u8> {
        self.start
    }

    /// Gives the memory back to the system, and keeps only its addresses.
    ///
    /// # Safety
    /// Nobody looks at the bytes until [`Self::refill`], after which they are any.
    pub unsafe fn empty(&self) {
        // SAFETY: from `take`, and the caller's.
        unsafe { system::empty(self.start, self.len) };
    }

    /// Makes room again after [`Self::empty`].
    pub fn refill(&self) {
        // SAFETY: from `take`.
        if !unsafe { system::fill(self.start, self.len) } {
            Self::refused(self.len);
        }
    }

    /// For [`Self::from_start`].
    pub fn into_start(self) -> NonNull<u8> {
        let start = self.start;
        core::mem::forget(self);
        start
    }

    /// # Safety
    /// `start` is from [`Self::into_start`] of pages with this `len`, and used for this only once.
    pub unsafe fn from_start(start: NonNull<u8>, len: usize) -> Self {
        Self { start, len }
    }
}

impl From<&[u8]> for Pages {
    fn from(bytes: &[u8]) -> Self {
        let mut pages = Self::new(bytes.len());
        pages.copy_from_slice(bytes);
        pages
    }
}

impl Deref for Pages {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: it owns them.
        unsafe { core::slice::from_raw_parts(self.start.as_ptr(), self.len) }
    }
}

impl DerefMut for Pages {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above.
        unsafe { core::slice::from_raw_parts_mut(self.start.as_ptr(), self.len) }
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        // SAFETY: from `take`, and nobody has them any more.
        unsafe { system::give(self.start, self.len) };
    }
}

#[cfg(all(unix, not(miri)))]
mod system {
    use core::ptr::{NonNull, null_mut};

    pub fn take(len: usize) -> Option<NonNull<u8>> {
        // SAFETY: new memory.
        let start = unsafe { libc::mmap(null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0) };
        (start != libc::MAP_FAILED).then(|| NonNull::new(start.cast()).expect("not at address 0"))
    }

    pub unsafe fn empty(start: NonNull<u8>, len: usize) {
        // SAFETY: the caller's. New pages take the place of the old ones, which works alike on all systems.
        let new = unsafe { libc::mmap(start.as_ptr().cast(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED, -1, 0) };
        assert_ne!(new, libc::MAP_FAILED, "no memory for less than there was");
    }

    pub unsafe fn fill(_: NonNull<u8>, _: usize) -> bool {
        true
    }

    pub unsafe fn give(start: NonNull<u8>, len: usize) {
        // SAFETY: the caller's.
        unsafe { libc::munmap(start.as_ptr().cast(), len) };
    }
}

#[cfg(all(windows, not(miri)))]
mod system {
    use core::ffi::c_void;
    use core::ptr::{NonNull, null_mut};

    const COMMIT: u32 = 0x1000;
    const RESERVE: u32 = 0x2000;
    const DECOMMIT: u32 = 0x4000;
    const RELEASE: u32 = 0x8000;
    const READ_WRITE: u32 = 4;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(address: *mut c_void, size: usize, what: u32, protection: u32) -> *mut c_void;
        fn VirtualFree(address: *mut c_void, size: usize, what: u32) -> i32;
    }

    pub fn take(len: usize) -> Option<NonNull<u8>> {
        // SAFETY: new memory.
        NonNull::new(unsafe { VirtualAlloc(null_mut(), len, RESERVE | COMMIT, READ_WRITE) }.cast())
    }

    pub unsafe fn empty(start: NonNull<u8>, len: usize) {
        // SAFETY: the caller's.
        unsafe { VirtualFree(start.as_ptr().cast(), len, DECOMMIT) };
    }

    pub unsafe fn fill(start: NonNull<u8>, len: usize) -> bool {
        // SAFETY: the caller's.
        !unsafe { VirtualAlloc(start.as_ptr().cast(), len, COMMIT, READ_WRITE) }.is_null()
    }

    pub unsafe fn give(start: NonNull<u8>, _: usize) {
        // SAFETY: the caller's.
        unsafe { VirtualFree(start.as_ptr().cast(), 0, RELEASE) };
    }
}

/// From the allocator, for good.
#[cfg(any(not(any(unix, windows)), miri))]
mod system {
    use core::alloc::Layout;
    use core::ptr::NonNull;

    fn layout(len: usize) -> Layout {
        Layout::from_size_align(len, 4096).expect("less than there are addresses")
    }

    pub fn take(len: usize) -> Option<NonNull<u8>> {
        // SAFETY: `len` is not 0.
        NonNull::new(unsafe { alloc::alloc::alloc_zeroed(layout(len)) })
    }

    pub unsafe fn empty(_: NonNull<u8>, _: usize) {}

    pub unsafe fn fill(_: NonNull<u8>, _: usize) -> bool {
        true
    }

    pub unsafe fn give(start: NonNull<u8>, len: usize) {
        // SAFETY: the caller's.
        unsafe { alloc::alloc::dealloc(start.as_ptr(), layout(len)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_go_and_come_back() {
        for len in [1, 4095, 4096, 100_001] {
            let mut pages = Pages::new(len);
            assert!(pages.iter().all(|&b| b == 0) && pages.len() == len);
            pages.fill_with(|| 7);
            let start = pages.start();
            // SAFETY: nobody looks at them.
            unsafe { pages.empty() };
            pages.refill();
            pages.fill_with(|| 9);
            assert_eq!(pages.start(), start);
            // SAFETY: from there.
            let again = unsafe { Pages::from_start(pages.into_start(), len) };
            assert!(again.iter().all(|&b| b == 9));
        }
        assert_eq!(*Pages::from(&b"text"[..]), *b"text");
    }
}
