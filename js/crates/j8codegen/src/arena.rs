//! Executable memory: the arena machine code is placed in, and the jump stubs calls go through.

use alloc::vec::Vec;

#[derive(Default)]
pub struct Arena {
    chunks: Vec<(Mapped, Mapped)>,
    used: usize,
}

impl Arena {
    const CHUNK: usize = 1 << 20;
    const ALIGN: usize = 16;

    #[cfg(target_os = "linux")]
    fn chunk(len: usize) -> Option<(Mapped, Mapped)> {
        unsafe {
            let fd = libc::memfd_create(c"j8jit".as_ptr(), libc::MFD_CLOEXEC);
            if fd < 0 {
                return None;
            }
            let ok = libc::ftruncate(fd, libc::off_t::try_from(len).ok()?) == 0;
            let map = |prot| libc::mmap(core::ptr::null_mut(), len, prot, libc::MAP_SHARED, fd, 0);
            let (w, x) = if ok { (map(libc::PROT_READ | libc::PROT_WRITE), map(libc::PROT_READ | libc::PROT_EXEC)) } else { (libc::MAP_FAILED, libc::MAP_FAILED) };
            libc::close(fd);
            if w == libc::MAP_FAILED || x == libc::MAP_FAILED {
                return None;
            }
            Some((Mapped { at: w.cast(), len }, Mapped { at: x.cast(), len }))
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn chunk(len: usize) -> Option<(Mapped, Mapped)> {
        let mut mem = region::alloc(len, region::Protection::READ_WRITE_EXECUTE).ok()?;
        let at = mem.as_mut_ptr::<u8>();
        let len = mem.len();
        core::mem::forget(mem);
        Some((Mapped { at, len }, Mapped { at, len }))
    }

    pub fn place(&mut self, bytes: &[u8]) -> Option<usize> {
        let len = bytes.len().max(1);
        let at = self.used.next_multiple_of(Self::ALIGN);
        if self.chunks.last().is_none_or(|(w, _)| at + len > w.len) {
            self.chunks.push(Self::chunk(len.next_multiple_of(Self::CHUNK))?);
            self.used = 0;
            return self.place(bytes);
        }
        let (w, x) = self.chunks.last()?;
        let buf = unsafe { core::slice::from_raw_parts_mut(w.at.add(at), len) };
        let addr = x.at as usize + at;
        Code::writable(|| {
            buf[..bytes.len()].copy_from_slice(bytes);
        });
        Code::sync(addr, len);
        self.used = at + len;
        Some(addr)
    }
}

pub struct Mapped {
    pub at: *mut u8,
    pub len: usize,
}

pub struct Trampolines {
    mem: region::Allocation,
    used: usize,
}

impl Trampolines {
    const PAGE: usize = 4096;
    const STUB: usize = 8;
    pub const PER_PAGE: usize = Self::PAGE / Self::STUB;

    pub fn new() -> Option<Self> {
        let mut mem = region::alloc(2 * Self::PAGE, Code::STUBS).ok()?;
        let at = mem.as_mut_ptr::<u8>();
        Code::writable(|| unsafe {
            for i in 0..Self::PER_PAGE {
                let stub = at.add(i * Self::STUB);
                let cell = at.add(Self::PAGE + i * 8);
                let code = Code::jump_through(stub as usize, cell as usize);
                core::ptr::copy_nonoverlapping(code.as_ptr(), stub, Self::STUB);
            }
        });
        if Code::STUBS != region::Protection::READ_WRITE_EXECUTE && unsafe { region::protect(at, Self::PAGE, region::Protection::READ_EXECUTE) }.is_err() {
            return None;
        }
        Code::sync(at as usize, Self::PAGE);
        Some(Trampolines { mem, used: 0 })
    }

    fn base(&self) -> *mut u8 {
        self.mem.as_ptr::<u8>().cast_mut()
    }

    pub fn take(&mut self, target: usize) -> Option<usize> {
        if self.used == Self::PER_PAGE {
            return None;
        }
        let i = self.used;
        self.used += 1;
        self.set(i, target);
        Some(self.base() as usize + i * Self::STUB)
    }

    pub fn set_at(&self, stub: usize, target: usize) {
        let i = (stub - self.base() as usize) / Self::STUB;
        self.set(i, target);
    }

    #[expect(clippy::cast_ptr_alignment, reason = "the table starts on a page and holds words")]
    fn set(&self, i: usize, target: usize) {
        Code::writable(|| unsafe { core::ptr::write_volatile(self.base().add(Self::PAGE + i * 8).cast::<usize>(), target) });
    }

    pub fn owns(&self, stub: usize) -> bool {
        stub >= self.base() as usize && stub < self.base() as usize + Self::PAGE
    }
}

struct Code;

impl Code {
    #[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
    const STUBS: region::Protection = region::Protection::READ_WRITE_EXECUTE;
    #[cfg(not(all(target_vendor = "apple", target_arch = "aarch64")))]
    const STUBS: region::Protection = region::Protection::READ_WRITE;

    #[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
    fn writable<T>(f: impl FnOnce() -> T) -> T {
        const WRITE: libc::c_int = 0;
        const EXECUTE: libc::c_int = 1;
        unsafe { libc::pthread_jit_write_protect_np(WRITE) };
        let r = f();
        unsafe { libc::pthread_jit_write_protect_np(EXECUTE) };
        r
    }

    #[cfg(not(all(target_vendor = "apple", target_arch = "aarch64")))]
    fn writable<T>(f: impl FnOnce() -> T) -> T {
        f()
    }

    fn sync(run: usize, len: usize) {
        let start = run as *const u8;
        unsafe { clear_cache::clear_cache(start, start.wrapping_add(len)) };
    }
}

#[cfg(not(target_arch = "aarch64"))]
impl Code {
    fn jump_through(stub: usize, cell: usize) -> [u8; Trampolines::STUB] {
        let disp = i32::try_from(cell.wrapping_sub(stub + 6).cast_signed()).unwrap_or(0);
        let mut code = [0xff, 0x25, 0, 0, 0, 0, 0xcc, 0xcc];
        code[2..6].copy_from_slice(&disp.to_le_bytes());
        code
    }
}

#[cfg(target_arch = "aarch64")]
impl Code {
    const LDR_X16: u32 = 0x5800_0010;
    const BR_X16: u32 = 0xD61F_0200;
    const WORD: usize = 4;

    fn jump_through(stub: usize, cell: usize) -> [u8; Trampolines::STUB] {
        let words = u32::try_from((cell - stub) / Self::WORD).unwrap_or(0);
        let mut code = [0; Trampolines::STUB];
        code[..4].copy_from_slice(&(Self::LDR_X16 | words << 5).to_le_bytes());
        code[4..].copy_from_slice(&Self::BR_X16.to_le_bytes());
        code
    }
}
