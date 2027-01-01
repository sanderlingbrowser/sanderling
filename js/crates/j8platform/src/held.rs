//! What Rust code may hold that waits on the native stack while a script runs: every word of the stack and of the registers, and of the memory that these point to.
//!
//! The collector cannot see the values in the variables of a native function. With this it can still run beneath one: it keeps what any of the words is an address
//! of, and leaves it where it is. That is too much rather than too little, as the words may be anything.

use std::cell::Cell;
use std::collections::HashSet;
use std::ffi::c_void;

use j8framework::paragc::Words;
use sanderling_memory::{block_info, is_ours};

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
    words: Words,
    /// Where the blocks begin that are still to be read, with their sizes.
    blocks: Vec<(usize, usize)>,
    seen: HashSet<usize>,
    /// The 4 KiB pages that have been read: `at` for scanned (`follow == false`), `at | 1` for
    /// scanned with `follow == true`.
    pages: HashSet<usize>,
}

impl Held {
    /// All the words; none if this program or system does not let them be found. `is_heap` says whether the memory at an address is the collector's own.
    #[inline(never)]
    pub fn words(is_heap: &dyn Fn(usize) -> bool) -> Option<Words> {
        let stack = Stack::here().filter(|_| Search::is_allocator())?;
        // The allocator is asked about blocks that this thread does not own.
        let _kept = j8framework::keep_buffers();
        let mut registers = [0usize; Registers::COUNT];
        // SAFETY: there is room for all of them.
        unsafe { Registers::save(registers.as_mut_ptr()) };
        // Some systems do not let a program read this way. Nothing would be found then, though there may be much.
        let mut probe = [0usize];
        if Memory::read(registers.as_ptr().addr(), &mut probe) != 1 {
            return None;
        }
        let mut held = Search { is_heap, words: Words::default(), blocks: Vec::new(), seen: HashSet::new(), pages: HashSet::new() };
        let mut at = core::hint::black_box(registers.as_ptr());
        if !(stack.lowest..stack.top).contains(&at.addr()) {
            return None;
        }
        while at.addr() < stack.top {
            // SAFETY: from here to the top the stack is there. What it holds may be anything, also nothing yet.
            let addr = unsafe { at.read_volatile() } & ADDRESS;
            if addr >= LOWEST {
                held.add(addr);
            }
            at = at.wrapping_add(1);
        }
        for depth in 1..=DEPTH {
            for (address, size) in core::mem::take(&mut held.blocks) {
                held.read(address, size, depth < DEPTH && size <= STRUCTURE);
            }
        }
        held.words.settle();
        Some(held.words)
    }
}

impl Search<'_> {
    /// Whether what this program allocates comes from Sanderling's allocator, which can be asked about any address.
    fn is_allocator() -> bool {
        thread_local!(static IS: Cell<Option<bool>> = const { Cell::new(None) });
        IS.get().unwrap_or_else(|| {
            let any = Box::new(0u64);
            let is = is_ours((&raw const *any).addr());
            IS.set(Some(is));
            is
        })
    }

    #[inline]
    fn add(&mut self, address: usize) {
        if !self.add_heap(address)
            && let Some(block) = Self::block(address)
        {
            self.blocks.push(block);
        }
    }

    /// Adds `address` if it is in the collector's memory, or right behind it.
    #[inline]
    fn add_heap(&mut self, address: usize) -> bool {
        let is = (self.is_heap)(address);
        // Sanderling: every GC block (`32 KiB`), large object (`LINE = 256`-rounded), and
        // handle/root table segment in `Places` starts and ends on a 256-byte boundary, so
        // `address - 1` can only fall inside the heap when `address` is 256-byte aligned.
        if is || (address & 255 == 0 && (self.is_heap)(address - 1)) {
            self.words.push(address);
        }
        is
    }

    /// The exact start and size of the block that `address` is in, if the allocator gave it out.
    #[inline]
    fn block(address: usize) -> Option<(usize, usize)> {
        // Sanderling: use `block_info` to get exact `[block_start, block_start + size)` so we scan
        // 2x less memory than `[address - size, address + size)` and deduplicate by `block_start`.
        block_info(address).map(|(start, size, _)| (start, size))
    }

    /// Reads the exact allocator block `[block_start, block_start + size)`.
    fn read(&mut self, block_start: usize, size: usize, follow: bool) {
        const PAGE: usize = 4 << 10;
        let start = block_start & !(WORD - 1);
        if !self.seen.insert(start) {
            return;
        }
        // Sanderling: skip blocks belonging to the GC heap or its root/handle tables up front
        // instead of reading them and calling `(self.is_heap)` on every word.
        if (self.is_heap)(start) {
            return;
        }
        let end = start.saturating_add(size.next_multiple_of(WORD));
        let mut at = start;
        let mut buffer = [0usize; PAGE / WORD];
        while at < end {
            // To the end of the page: the next may not be there if another thread owns it.
            let bytes = ((at + PAGE) & !(PAGE - 1)).min(end) - at;
            // Sanderling: deduplicate full 4 KiB pages across all depths (encoding `follow` in
            // bit 0 of the 4 KiB-aligned page address so pages already scanned with `follow = true`
            // are never re-read at any depth).
            if bytes == PAGE {
                if self.pages.contains(&(at | 1)) || (!follow && !self.pages.insert(at)) {
                    at += bytes;
                    continue;
                }
                if follow {
                    self.pages.insert(at | 1);
                }
            }
            // Sanderling: check `(self.is_heap)(at)` once per 4 KiB page rather than per word.
            if at != start && (self.is_heap)(at) {
                at += bytes;
                continue;
            }
            let words = bytes / WORD;
            // Sanderling: re-check `block_info(at)` immediately before copying (after any
            // `seen`/`pages` allocations above, with zero allocations before the copy). When the
            // chunk lies in a committed, whole page owned exclusively by this thread's heap, read
            // directly from user-space memory instead of invoking `ReadProcessMemory` /
            // `process_vm_readv` (`ZwReadVirtualMemory` syscall).
            let read = match block_info(at) {
                Some((info_start, info_size, true))
                    if at >= info_start
                        && info_start
                            .checked_add(info_size)
                            .is_some_and(|info_end| at.checked_add(bytes).is_some_and(|chunk_end| chunk_end <= info_end)) =>
                {
                    let src = core::ptr::with_exposed_provenance::<usize>(at);
                    for (i, dst) in buffer[..words].iter_mut().enumerate() {
                        // SAFETY: `block_info(at)` verified `[info_start, info_start + info_size)`
                        // is in a committed, whole (`given == 0`) page owned exclusively by this
                        // thread's heap, no allocator calls ran since that check, and `at` is
                        // `WORD`-aligned.
                        *dst = unsafe { src.add(i).read_volatile() };
                    }
                    words
                }
                _ => Memory::read(at, &mut buffer[..words]),
            };
            for &word in &buffer[..read] {
                let addr = word & ADDRESS;
                if addr < LOWEST {
                    continue;
                }
                if follow {
                    self.add(addr);
                } else {
                    self.add_heap(addr);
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
