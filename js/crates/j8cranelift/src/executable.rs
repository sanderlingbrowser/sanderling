//! Memory for machine code, which nobody can write any more once it is there to run. On a Mac with Apple's processor a thread could, by asking the system.
//!
//! Functions get whole pages, one after the other in large pieces of memory: the system's smallest piece would do for each, but on Windows these begin 64 KiB
//! apart, and what lies so in memory has the same few places in the processor's caches.

use std::sync::{Mutex, PoisonError};

/// A piece of memory, and which of its pages are taken. Those that are not cannot be run.
struct Piece {
    memory: Memory,
    taken: Vec<bool>,
}

impl Piece {
    /// The first of so many pages in a row that are not taken.
    fn find(&self, pages: usize) -> Option<usize> {
        let mut free = 0;
        for (i, &taken) in self.taken.iter().enumerate() {
            free = if taken { 0 } else { free + 1 };
            if free == pages {
                return Some(i + 1 - pages);
            }
        }
        None
    }
}

// SAFETY: it is only memory, which any thread may give back.
unsafe impl Send for Piece {}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
type Memory = region::Allocation;

/// On a Mac with Intel's processor `region` does not ask for memory for machine code in the way that a signed program has to.
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
struct Memory {
    start: *mut u8,
    size: usize,
}

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
impl Memory {
    /// So many bytes, a multiple of the page size, that can be read and written. Their pages may be made to run later.
    fn new(size: usize) -> Option<Self> {
        // SAFETY: a new mapping touches nothing that is there.
        let start = unsafe {
            // The system wants all three rights at first. Nothing else knows the address yet.
            let all = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;
            libc::mmap(core::ptr::null_mut(), size, all, libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT, -1, 0)
        };
        if start == libc::MAP_FAILED {
            return None;
        }
        let this = Self { start: start.cast(), size };
        // SAFETY: it is this one's, and nobody uses it yet.
        unsafe { region::protect(this.start, size, region::Protection::READ_WRITE) }.ok()?;
        Some(this)
    }

    fn as_ptr<T>(&self) -> *const T {
        self.start.cast_const().cast()
    }

    fn len(&self) -> usize {
        self.size
    }
}

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: as with memory of `region`, nobody runs or reads it any more.
        unsafe { libc::munmap(self.start.cast(), self.size) };
    }
}

struct Pieces {
    all: Vec<Piece>,
    /// How many were asked for.
    count: usize,
}

static PIECES: Mutex<Pieces> = Mutex::new(Pieces { all: Vec::new(), count: 0 });

pub struct Executable {
    base: usize,
    size: usize,
}

impl Executable {
    pub const ALIGN: usize = 64;
    /// The size of a piece, unless one function takes more.
    const PIECE: usize = 1 << 20;

    /// Whether each thread for itself changes between writing and running, not the memory.
    const JIT: bool = cfg!(all(target_os = "macos", target_arch = "aarch64"));

    /// The pieces of code one after the other, each at a multiple of [`Self::ALIGN`].
    pub fn new(codes: &[&[u8]]) -> Option<Self> {
        let page = region::page::size();
        let size: usize = codes.iter().map(|c| c.len().next_multiple_of(Self::ALIGN)).sum();
        let base = {
            let mut pieces = PIECES.lock().unwrap_or_else(PoisonError::into_inner);
            // Not all begin with a page, or what runs first in each would share the same places in the cache.
            pieces.count = pieces.count.wrapping_add(1);
            let shift = pieces.count.wrapping_mul(11 * Self::ALIGN) % page;
            let pages = (shift + size.max(1)).div_ceil(page);
            let found = pieces.all.iter().enumerate().find_map(|(i, piece)| Some((i, piece.find(pages)?)));
            let (i, first) = match found {
                Some(found) => found,
                None => {
                    let memory = Self::memory((pages * page).max(Self::PIECE))?;
                    let taken = vec![false; memory.len() / page];
                    pieces.all.push(Piece { memory, taken });
                    (pieces.all.len() - 1, 0)
                }
            };
            let piece = &mut pieces.all[i];
            piece.taken[first..first + pages].fill(true);
            piece.memory.as_ptr::<u8>().expose_provenance() + first * page + shift
        };
        // From here on the pages are given back if anything fails.
        let this = Self { base, size };
        let mut at = core::ptr::with_exposed_provenance_mut::<u8>(base);
        Self::writable(true);
        for code in codes {
            // SAFETY: the pages are only this one's, can be written, and have room for all.
            unsafe {
                core::ptr::copy_nonoverlapping(code.as_ptr(), at, code.len());
                at = at.add(code.len().next_multiple_of(Self::ALIGN));
            }
        }
        Self::writable(false);
        let start = core::ptr::with_exposed_provenance::<u8>(base);
        // SAFETY: these pages have nothing else in them, and from here on they are code.
        unsafe {
            if !Self::JIT {
                region::protect(start, size.max(1), region::Protection::READ_EXECUTE).ok()?;
            }
            clear_cache::clear_cache(start, start.add(size));
        }
        Some(this)
    }

    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    fn memory(size: usize) -> Option<Memory> {
        Memory::new(size)
    }

    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    fn memory(size: usize) -> Option<Memory> {
        // A signed program on a Mac may only run memory that was meant for machine code from the start.
        let rights = if Self::JIT { region::Protection::READ_WRITE_EXECUTE } else { region::Protection::READ_WRITE };
        region::alloc(size, rights).ok()
    }

    /// Whether this thread is to write such memory. Until then it cannot run any.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn writable(yes: bool) {
        // SAFETY: nothing in between runs machine code.
        unsafe { libc::pthread_jit_write_protect_np(libc::c_int::from(!yes)) };
    }

    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    fn writable(_: bool) {}

    pub fn bytes(&self) -> &[u8] {
        // SAFETY: all of it is there to read, as long as this is.
        unsafe { core::slice::from_raw_parts(core::ptr::with_exposed_provenance(self.base), self.size) }
    }

    pub fn base(&self) -> usize {
        self.base
    }
}

impl Drop for Executable {
    fn drop(&mut self) {
        let page = region::page::size();
        let mut pieces = PIECES.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(i) = pieces.all.iter().position(|piece| {
            let start = piece.memory.as_ptr::<u8>().addr();
            (start..start + piece.memory.len()).contains(&self.base)
        }) else {
            return;
        };
        let start = pieces.all[i].memory.as_ptr::<u8>().addr();
        let (first, end) = ((self.base - start) / page, (self.base + self.size.max(1) - start).div_ceil(page));
        // SAFETY: nobody runs or reads it any more.
        if !Self::JIT && unsafe { region::protect(core::ptr::with_exposed_provenance::<u8>(self.base), self.size.max(1), region::Protection::READ_WRITE) }.is_err() {
            // Then nobody gets these pages again.
            return;
        }
        pieces.all[i].taken[first..end].fill(false);
        if pieces.all[i].taken.iter().all(|&taken| !taken) {
            pieces.all.swap_remove(i);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives back 42.
    #[cfg(target_arch = "x86_64")]
    const CODE: &[u8] = &[0xb8, 42, 0, 0, 0, 0xc3];
    #[cfg(target_arch = "aarch64")]
    const CODE: &[u8] = &[0x40, 0x05, 0x80, 0x52, 0xc0, 0x03, 0x5f, 0xd6];

    /// On a Mac this says more in a program that is signed with the system's checks turned on, see mac.yml.
    #[test]
    fn runs_while_other_code_comes_and_goes() {
        let run = |code: &Executable| {
            // SAFETY: it is a whole function that takes nothing and changes nothing else.
            let function: extern "C" fn() -> i32 = unsafe { core::mem::transmute(core::ptr::with_exposed_provenance::<u8>(code.base())) };
            function()
        };
        let first = Executable::new(&[CODE]).expect("memory");
        for _ in 0..1000 {
            let other = Executable::new(&[CODE, CODE]).expect("memory");
            assert_eq!((run(&first), run(&other)), (42, 42));
        }
    }
}
