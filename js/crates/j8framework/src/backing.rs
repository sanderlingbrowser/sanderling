use alloc::alloc::{Layout, alloc_zeroed};
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use core::fmt;
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use core::time::Duration;

mod alarms;
pub(crate) mod wait_async;
pub(crate) mod waiters;
pub use waiters::WaitResult;

use j8lockfree::OnceBox;

use crate::{Error, Termination};

pub enum Backing {
    Owned(Vec<u8>),
    External(External),
    Shared(SharedBytes),
}

/// The bytes of a `SharedArrayBuffer`.
#[derive(Clone)]
pub struct SharedBytes {
    memory: Arc<SharedMemory>,
    /// How many of the memory's bytes these are. A WebAssembly memory has a new buffer after it has grown, and the old one keeps its length.
    len: usize,
}

impl SharedBytes {
    /// The bytes that `memory` has now, also after it has grown.
    pub fn now(memory: Arc<SharedMemory>) -> Self {
        let len = memory.len();
        Self { memory, len }
    }

    /// The length of what gets all bytes that the memory gets.
    const ALL: usize = usize::MAX;

    fn is_fixed(&self) -> bool {
        self.len != Self::ALL
    }

    pub fn len(&self) -> usize {
        if self.is_fixed() { self.len } else { self.memory.len() }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Bytes of at least this many go back to the system when they are freed, which takes the system long for each of them.
const LARGE: usize = 1 << 18;

/// At most this many bytes wait for the thread that frees them, beside one buffer of any size. A page that makes buffers faster than they go
/// would need more and more memory otherwise.
const MOST_WAITING: usize = 1 << 26;

/// A thread that frees large buffers. A collection finds many at once, and the page would stand still for all of them.
struct Freeing;

/// Held while a buffer is freed.
static FREEING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Bytes sent to the thread and not freed yet.
static WAITING: AtomicUsize = AtomicUsize::new(0);

impl Freeing {
    fn send(bytes: Vec<u8>) {
        use std::sync::mpsc::{Sender, channel};
        static THREAD: std::sync::OnceLock<Option<Sender<Vec<u8>>>> = std::sync::OnceLock::new();
        let thread = THREAD.get_or_init(|| {
            let (sender, receiver) = channel::<Vec<u8>>();
            let free = move || {
                for bytes in receiver {
                    let size = bytes.capacity();
                    let _freeing = Self::wait();
                    drop(bytes);
                    WAITING.fetch_sub(size, Ordering::Relaxed);
                }
            };
            std::thread::Builder::new().name("free buffers".into()).stack_size(1 << 17).spawn(free).ok().map(|_| sender)
        });
        // Without the thread, or when it ended, what was to be sent is dropped here.
        let Some(thread) = thread else { return };
        let size = bytes.capacity();
        let before = WAITING.fetch_add(size, Ordering::Relaxed);
        if (before > 0 && before.saturating_add(size) > MOST_WAITING) || thread.send(bytes).is_err() {
            WAITING.fetch_sub(size, Ordering::Relaxed);
        }
    }

    fn wait() -> std::sync::MutexGuard<'static, ()> {
        FREEING.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Keeps large buffers from being freed on another thread for as long as the result lives: for reading memory that may hold anything.
pub fn keep_buffers() -> impl Sized {
    Freeing::wait()
}

impl Drop for Backing {
    fn drop(&mut self) {
        if let Self::Owned(bytes) = self
            && bytes.capacity() >= LARGE
        {
            Freeing::send(core::mem::take(bytes));
        }
    }
}

impl Backing {
    pub fn len(&self) -> usize {
        match self {
            Self::Owned(v) => v.len(),
            Self::External(e) => e.len,
            Self::Shared(s) => s.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Resize to `len` bytes, the new ones zero. False, and nothing changed, when it cannot: external bytes have a fixed length, a shared memory grows only
    /// up to its maximum, and owned bytes need memory for the new length.
    pub fn resize(&mut self, len: usize) -> bool {
        match self {
            Self::Owned(v) => {
                if len > v.len() && v.try_reserve_exact(len - v.len()).is_err() {
                    return false;
                }
                v.resize(len, 0);
                // What is no longer counted is given back.
                if v.capacity() / 2 > len.max(4096) {
                    v.shrink_to(len);
                }
                true
            }
            Self::External(e) => e.len == len,
            Self::Shared(s) => if s.is_fixed() { len == s.len() } else { s.memory.grow(len) },
        }
    }

    /// Make room to resize to `len` bytes without failing: true when [`Backing::resize`] to `len` will succeed.
    pub fn reserve(&mut self, len: usize) -> bool {
        match self {
            Self::Owned(v) => len <= v.len() || v.try_reserve_exact(len - v.len()).is_ok(),
            Self::External(e) => e.len == len,
            Self::Shared(s) => if s.is_fixed() { len == s.len() } else { len >= s.len() && len <= s.memory.cap && s.memory.commit(len) },
        }
    }

    /// `len` zero bytes, or None when there is no memory for them. Like `vec![0; len]` the memory comes zeroed from the allocator, so pages are taken only
    /// when written.
    pub fn zeroed(len: usize) -> Option<Self> {
        if len == 0 {
            return Some(Self::Owned(Vec::new()));
        }
        let layout = Layout::array::<u8>(len).ok()?;
        let ptr = unsafe { alloc_zeroed(layout) };
        if ptr.is_null() {
            return None;
        }
        Some(Self::Owned(unsafe { Box::from_raw(core::ptr::slice_from_raw_parts_mut(ptr, len)) }.into_vec()))
    }

    pub fn shared(&self) -> Option<&Arc<SharedMemory>> {
        match self {
            Self::Shared(s) => Some(&s.memory),
            _ => None,
        }
    }

    pub fn update(&mut self, at: usize, size: usize, f: impl Fn(u64) -> Option<u64>) -> u64 {
        if let Self::Shared(s) = self {
            assert!(at + size <= s.len(), "atomic access out of bounds");
            return s.memory.update(at, size, f);
        }
        let cell = &mut self[at..at + size];
        let mut x = [0u8; 8];
        x[..size].copy_from_slice(cell);
        let old = u64::from_le_bytes(x);
        if let Some(new) = f(old) {
            cell.copy_from_slice(&new.to_le_bytes()[..size]);
        }
        old
    }
}

impl Deref for Backing {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Self::Owned(v) => v,
            Self::External(e) => e,
            Self::Shared(s) => unsafe { core::slice::from_raw_parts(s.memory.ptr().as_ptr(), s.len()) },
        }
    }
}

impl DerefMut for Backing {
    fn deref_mut(&mut self) -> &mut [u8] {
        match self {
            Self::Owned(v) => v,
            Self::External(e) => e,
            Self::Shared(s) => unsafe { core::slice::from_raw_parts_mut(s.memory.ptr().as_ptr(), s.len()) },
        }
    }
}

impl From<Vec<u8>> for Backing {
    fn from(v: Vec<u8>) -> Self {
        Self::Owned(v)
    }
}

impl From<External> for Backing {
    fn from(e: External) -> Self {
        Self::External(e)
    }
}

impl From<Arc<SharedMemory>> for Backing {
    fn from(s: Arc<SharedMemory>) -> Self {
        Self::Shared(SharedBytes { memory: s, len: SharedBytes::ALL })
    }
}

impl From<SharedBytes> for Backing {
    fn from(s: SharedBytes) -> Self {
        Self::Shared(s)
    }
}

impl fmt::Debug for Backing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            Self::Owned(_) => "Owned",
            Self::External(_) => "External",
            Self::Shared(_) => "Shared",
        };
        write!(f, "{kind}({} bytes)", self.len())
    }
}

pub struct External {
    ptr: NonNull<u8>,
    len: usize,
    /// Dropped along with the buffer.
    owner: Box<dyn Any + Send>,
}

unsafe impl Send for External {}

unsafe impl Sync for External {}

impl External {
    pub fn new<T: AsMut<[u8]> + Send + 'static>(owner: T) -> Self {
        let mut owner = Box::new(owner);
        let bytes = (*owner).as_mut();
        let (ptr, len) = (NonNull::new(bytes.as_mut_ptr()).unwrap_or(NonNull::dangling()), bytes.len());
        Self { ptr, len, owner }
    }

    pub unsafe fn from_raw(ptr: *mut u8, len: usize, owner: Box<dyn Any + Send>) -> Self {
        Self { ptr: NonNull::new(ptr).unwrap_or(NonNull::dangling()), len, owner }
    }

    /// What the bytes belong to, if it is a `T`. For the embedder that knows how to get them back.
    pub fn owner_mut<T: 'static>(&mut self) -> Option<&mut T> {
        (*self.owner).downcast_mut()
    }
}

impl Deref for External {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl DerefMut for External {
    fn deref_mut(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

/// Memory that several threads read and write, each through its own `SharedArrayBuffer` or WebAssembly memory. It never moves and never gets shorter, so
/// whoever has found a place in it can go on using that.
pub struct SharedMemory {
    /// Up to `cap`, of which `len` bytes have memory. None if `cap` is 0.
    bytes: Option<j8pages::Reserved>,
    len: AtomicUsize,
    cap: usize,
    max: Option<usize>,
    waiters: OnceBox<Arc<waiters::WaitQueues>>,
}

unsafe impl Send for SharedMemory {}

unsafe impl Sync for SharedMemory {}

impl SharedMemory {
    pub fn new(len: usize, max: Option<usize>) -> Option<Arc<Self>> {
        let cap = max.unwrap_or(len).max(len);
        let bytes = if cap == 0 { None } else { Some(j8pages::Reserved::new(cap)?) };
        if bytes.as_ref().is_some_and(|bytes| !bytes.commit(len)) {
            return None;
        }
        Some(Arc::new(Self { bytes, len: AtomicUsize::new(len), cap, max, waiters: OnceBox::new() }))
    }

    pub fn len(&self) -> usize {
        self.len.load(Ordering::SeqCst)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn max(&self) -> Option<usize> {
        self.max
    }

    pub fn grow(&self, len: usize) -> bool {
        len <= self.cap && self.commit(len) && self.len.try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| (len >= cur).then_some(len)).is_ok()
    }

    /// Grows by `more` bytes, whatever other threads do meanwhile. The length before, or None, and nothing changed, if that is not possible.
    pub fn grow_by(&self, more: usize) -> Option<usize> {
        self.len.try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| cur.checked_add(more).filter(|&len| len <= self.cap && self.commit(len))).ok()
    }

    fn commit(&self, len: usize) -> bool {
        self.bytes.as_ref().is_none_or(|bytes| bytes.commit(len))
    }

    /// Where the first byte is.
    pub fn ptr(&self) -> NonNull<u8> {
        self.bytes.as_ref().map_or(NonNull::<u64>::dangling().cast(), j8pages::Reserved::start)
    }

    pub fn wait(&self, at: usize, size: usize, expected: u64, timeout: Option<Duration>, stop: &Termination) -> Result<WaitResult, Error> {
        self.wait_and_serve(at, size, expected, timeout, stop, &mut || {})
    }

    /// As [`Self::wait`], calling `serve` for each interrupt meanwhile.
    pub fn wait_and_serve(&self, at: usize, size: usize, expected: u64, timeout: Option<Duration>, stop: &Termination, serve: &mut dyn FnMut()) -> Result<WaitResult, Error> {
        self.waiters.get_or_init(Arc::default).wait(waiters::Place { at, size, expected }, |size| self.read(at, size), timeout, stop, serve)
    }

    pub fn notify(&self, at: usize, limit: usize) -> usize {
        let notice = self.notify_from(at, limit, None);
        let count = notice.count;
        notice.wake();
        count
    }

    fn notify_from(&self, at: usize, limit: usize, local: Option<&Arc<wait_async::Inbox>>) -> wait_async::Notification {
        self.waiters.get().map_or_default(|queues| queues.notify(at, limit, local, |size| self.read(at, size)))
    }

    fn read(&self, at: usize, size: usize) -> u64 {
        self.update(at, size, |_| None)
    }

    pub fn update(&self, at: usize, size: usize, f: impl Fn(u64) -> Option<u64>) -> u64 {
        assert!(at + size <= self.len() && at.is_multiple_of(size), "atomic access out of bounds or misaligned");
        let p = unsafe { self.ptr().as_ptr().add(at) };
        macro_rules! rmw {
            ($atomic:ty, $int:ty) => {{
                #[allow(clippy::cast_ptr_alignment, reason = "naturally aligned, checked above")]
                let cell = unsafe { <$atomic>::from_ptr(p.cast::<$int>()) };
                let mut old = cell.load(Ordering::SeqCst);
                loop {
                    let Some(new) = f(u64::from(<$int>::from_le(old))) else { return u64::from(<$int>::from_le(old)) };
                    #[allow(clippy::cast_possible_truncation, reason = "an element is only `size` bytes")]
                    let new = (new as $int).to_le();
                    match cell.compare_exchange_weak(old, new, Ordering::SeqCst, Ordering::SeqCst) {
                        Ok(_) => return u64::from(<$int>::from_le(old)),
                        Err(cur) => old = cur,
                    }
                }
            }};
        }
        match size {
            1 => rmw!(AtomicU8, u8),
            2 => rmw!(AtomicU16, u16),
            4 => rmw!(AtomicU32, u32),
            8 => rmw!(AtomicU64, u64),
            _ => unreachable!("integer elements are 1 / 2 / 4 / 8 bytes"),
        }
    }
}

impl fmt::Debug for SharedMemory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SharedMemory({} of {} bytes)", self.len(), self.cap)
    }
}
