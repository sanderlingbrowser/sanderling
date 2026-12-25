//! What Rust code may hold that waits on the native stack while a script runs: every word of the stack and of the registers, and of the memory that these point to.
//!
//! The collector cannot see the values in the variables of a native function. With this it can still run beneath one: it keeps what any of the words is an address
//! of, and leaves it where it is. That is too much rather than too little, as the words may be anything.

use std::cell::Cell;
use std::collections::HashSet;
use std::ffi::c_void;

use libmimalloc_sys::{mi_is_in_heap_region, mi_usable_size};

const WORD: usize = size_of::<usize>();

/// The bits of an address. Above them a value has its tag.
const ADDRESS: usize = (1 << 48) - 1;

/// No address is lower.
const LOWEST: usize = 1 << 16;

/// Blocks up to this size may be structures that hold lists.
const STRUCTURE: usize = 1 << 10;

/// How many blocks lie one behind the other at the most: what the stack points to, and what that does.
const DEPTH: usize = 3;

/// See [`Held::words`].
pub struct Held;

struct Search<'a> {
    /// Whether the memory at an address is the collector's own.
    is_heap: &'a dyn Fn(usize) -> bool,
    words: Vec<usize>,
    /// Where the blocks begin that are still to be read, or somewhere in them, with their sizes.
    blocks: Vec<(usize, usize)>,
    seen: HashSet<usize>,
    /// The pages of large blocks that have been read. Many words may point into one such block, each somewhere else.
    pages: HashSet<usize>,
}

impl Held {
    /// All the words; none if this program or system does not let them be found. `is_heap` says whether the memory at an address is the collector's own.
    #[inline(never)]
    pub fn words(is_heap: &dyn Fn(usize) -> bool) -> Option<Vec<usize>> {
        let stack = Stack::here().filter(|_| Search::is_allocator())?;
        let mut registers = [0usize; Registers::COUNT];
        // SAFETY: there is room for all of them.
        unsafe { Registers::save(registers.as_mut_ptr()) };
        // Some systems do not let a program read this way. Nothing would be found then, though there may be much.
        let mut probe = [0usize];
        if Memory::read(registers.as_ptr().addr(), &mut probe) != 1 {
            return None;
        }
        let mut held = Search { is_heap, words: Vec::new(), blocks: Vec::new(), seen: HashSet::new(), pages: HashSet::new() };
        let mut at = core::hint::black_box(registers.as_ptr());
        if !(stack.lowest..stack.top).contains(&at.addr()) {
            return None;
        }
        while at.addr() < stack.top {
            // SAFETY: from here to the top the stack is there. What it holds may be anything, also nothing yet.
            held.add(unsafe { at.read_volatile() });
            at = at.wrapping_add(1);
        }
        for depth in 1..=DEPTH {
            for (address, size) in core::mem::take(&mut held.blocks) {
                held.read(address, size, depth < DEPTH && size <= STRUCTURE);
            }
        }
        held.words.sort_unstable();
        held.words.dedup();
        Some(held.words)
    }
}

impl Search<'_> {
    /// Whether what this program allocates comes from mimalloc, which can be asked about any address.
    fn is_allocator() -> bool {
        thread_local!(static IS: Cell<Option<bool>> = const { Cell::new(None) });
        IS.get().unwrap_or_else(|| {
            let any = Box::new(0u64);
            // SAFETY: any address may be asked for.
            let is = unsafe { mi_is_in_heap_region((&raw const *any).cast::<c_void>()) };
            IS.set(Some(is));
            is
        })
    }

    fn add(&mut self, word: usize) {
        let address = word & ADDRESS;
        if address < LOWEST {
            return;
        }
        if !self.add_heap(address) {
            self.blocks.extend(Self::block(address));
        }
    }

    /// Adds `address` if it is in the collector's memory, or right behind it.
    fn add_heap(&mut self, address: usize) -> bool {
        let is = (self.is_heap)(address);
        if is || (self.is_heap)(address - 1) {
            self.words.push(address);
        }
        is
    }

    /// The size of the block that `address` is in, if the allocator gave it out.
    fn block(address: usize) -> Option<(usize, usize)> {
        let p = core::ptr::with_exposed_provenance::<c_void>(address);
        // SAFETY: any address may be asked for, and one in a page of the allocator for the size of its blocks.
        unsafe { mi_is_in_heap_region(p).then(|| (address, mi_usable_size(p))) }
    }

    /// Reads the block that `address` is in. It may be in the middle, as with the tables of hash maps, so as much is read before it as after it.
    fn read(&mut self, address: usize, size: usize, follow: bool) {
        const PAGE: usize = 4 << 10;
        let address = address & !(WORD - 1);
        if !self.seen.insert(address) {
            return;
        }
        let end = address + size.next_multiple_of(WORD);
        let mut at = address.saturating_sub(size) & !(WORD - 1);
        let mut buffer = [0usize; PAGE / WORD];
        while at < end {
            // To the end of the page: the next may not be there.
            let bytes = ((at + PAGE) & !(PAGE - 1)).min(end) - at;
            if bytes == PAGE && !follow && !self.pages.insert(at) {
                at += bytes;
                continue;
            }
            let read = Memory::read(at, &mut buffer[..bytes / WORD]);
            for &word in &buffer[..read] {
                if follow {
                    self.add(word);
                } else if word & ADDRESS >= LOWEST {
                    self.add_heap(word & ADDRESS);
                }
            }
            at += bytes;
        }
    }
}

/// Memory that may be given back or not be there: what points to it may be old.
struct Memory;

impl Memory {
    /// Reads words from `address` on, and returns how many.
    #[cfg(target_os = "linux")]
    fn read(address: usize, to: &mut [usize]) -> usize {
        let bytes = size_of_val(to);
        let local = libc::iovec { iov_base: to.as_mut_ptr().cast(), iov_len: bytes };
        let remote = libc::iovec { iov_base: core::ptr::with_exposed_provenance_mut(address), iov_len: bytes };
        // SAFETY: `to` has the room. The system checks the other address.
        let read = unsafe { libc::process_vm_readv(libc::getpid(), &raw const local, 1, &raw const remote, 1, 0) };
        usize::try_from(read).map_or(0, |read| read / WORD)
    }

    #[cfg(windows)]
    fn read(address: usize, to: &mut [usize]) -> usize {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut c_void;
            fn ReadProcessMemory(process: *mut c_void, address: *const c_void, to: *mut c_void, bytes: usize, read: *mut usize) -> i32;
        }
        let mut read = 0;
        // SAFETY: `to` has the room. The system checks the other address.
        unsafe { ReadProcessMemory(GetCurrentProcess(), core::ptr::with_exposed_provenance(address), to.as_mut_ptr().cast(), size_of_val(to), &raw mut read) };
        read / WORD
    }

    #[cfg(target_os = "macos")]
    fn read(address: usize, to: &mut [usize]) -> usize {
        // Part of the system's library, which every program is linked with.
        unsafe extern "C" {
            static mach_task_self_: u32;
            fn mach_vm_read_overwrite(task: u32, address: u64, bytes: u64, to: u64, read: *mut u64) -> i32;
        }
        let mut read = 0;
        // SAFETY: `to` has the room. The system checks the other address.
        let result = unsafe { mach_vm_read_overwrite(mach_task_self_, address as u64, size_of_val(to) as u64, to.as_mut_ptr().expose_provenance() as u64, &raw mut read) };
        if result == 0 { usize::try_from(read).map_or(0, |read| read / WORD) } else { 0 }
    }
}

/// The addresses of the stack of a thread. It begins at the top.
#[derive(Clone, Copy)]
struct Stack {
    lowest: usize,
    top: usize,
}

impl Stack {
    /// That of this thread.
    fn here() -> Option<Self> {
        thread_local!(static HERE: Cell<Option<Stack>> = const { Cell::new(None) });
        if HERE.get().is_none() {
            HERE.set(Self::find());
        }
        HERE.get()
    }

    #[cfg(target_os = "linux")]
    fn find() -> Option<Self> {
        let mut attributes = core::mem::MaybeUninit::<libc::pthread_attr_t>::uninit();
        let (mut lowest, mut size) = (core::ptr::null_mut(), 0);
        // SAFETY: the attributes are filled in before they are used, and freed once.
        unsafe {
            if libc::pthread_getattr_np(libc::pthread_self(), attributes.as_mut_ptr()) != 0 {
                return None;
            }
            let found = libc::pthread_attr_getstack(attributes.as_ptr(), &raw mut lowest, &raw mut size) == 0;
            libc::pthread_attr_destroy(attributes.as_mut_ptr());
            found.then(|| Self { lowest: lowest.addr(), top: lowest.addr() + size })
        }
    }

    #[cfg(target_os = "macos")]
    #[expect(clippy::unnecessary_wraps, reason = "elsewhere it can fail")]
    fn find() -> Option<Self> {
        // SAFETY: any thread may ask for its own stack, which grows down from the address.
        let (top, size) = unsafe {
            let thread = libc::pthread_self();
            (libc::pthread_get_stackaddr_np(thread).addr(), libc::pthread_get_stacksize_np(thread))
        };
        Some(Self { lowest: top - size, top })
    }

    #[cfg(windows)]
    #[expect(clippy::unnecessary_wraps, reason = "elsewhere it can fail")]
    fn find() -> Option<Self> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
        }
        let (mut lowest, mut top) = (0, 0);
        // SAFETY: it writes both.
        unsafe { GetCurrentThreadStackLimits(&raw mut lowest, &raw mut top) };
        Some(Self { lowest, top })
    }
}

/// The registers that a function leaves as they were, so that its callers may have something in them that is nowhere else.
struct Registers;

impl Registers {
    const COUNT: usize = 32;

    /// # Safety
    /// `to` has room for [`Self::COUNT`] words.
    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    unsafe fn save(to: *mut usize) {
        // SAFETY: the caller's. Those of Windows are saved elsewhere too.
        unsafe {
            core::arch::asm!(
                "mov [{to}], rbx",
                "mov [{to} + 8], rbp",
                "mov [{to} + 16], r12",
                "mov [{to} + 24], r13",
                "mov [{to} + 32], r14",
                "mov [{to} + 40], r15",
                "mov [{to} + 48], rdi",
                "mov [{to} + 56], rsi",
                "movups [{to} + 64], xmm6",
                "movups [{to} + 80], xmm7",
                "movups [{to} + 96], xmm8",
                "movups [{to} + 112], xmm9",
                "movups [{to} + 128], xmm10",
                "movups [{to} + 144], xmm11",
                "movups [{to} + 160], xmm12",
                "movups [{to} + 176], xmm13",
                "movups [{to} + 192], xmm14",
                "movups [{to} + 208], xmm15",
                to = in(reg) to,
                options(nostack, preserves_flags),
            );
        }
    }

    /// # Safety
    /// `to` has room for [`Self::COUNT`] words.
    #[cfg(target_arch = "aarch64")]
    #[inline(always)]
    unsafe fn save(to: *mut usize) {
        // SAFETY: the caller's.
        unsafe {
            core::arch::asm!(
                "stp x19, x20, [{to}]",
                "stp x21, x22, [{to}, 16]",
                "stp x23, x24, [{to}, 32]",
                "stp x25, x26, [{to}, 48]",
                "stp x27, x28, [{to}, 64]",
                "str x29, [{to}, 80]",
                "stp d8, d9, [{to}, 96]",
                "stp d10, d11, [{to}, 112]",
                "stp d12, d13, [{to}, 128]",
                "stp d14, d15, [{to}, 144]",
                to = in(reg) to,
                options(nostack, preserves_flags),
            );
        }
    }
}
