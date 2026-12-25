use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;
use core::ops::ControlFlow;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering, fence};
use core::task::Waker;

use j8lockfree::{Chain, PushList, Roster};

/// Run once a full collection asked for from another thread has run (see [`Termination::request_reclaim`]); dropped unrun when the isolate goes away
/// first.
pub type Answer = Box<dyn FnOnce() + Send>;

/// Called when a termination is asked for while the isolate's thread waits on something of the host's (see [`IsolateHandle::waiting`]).
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// A wait on the isolate's thread that a termination cuts short.
struct Wait {
    wake: Wake,
    over: AtomicBool,
}

#[derive(Default)]
pub struct Termination {
    state: AtomicU8,
    full: AtomicBool,
    /// Sealed when the isolate goes away.
    reclaims: PushList<Answer>,
    waits: Roster<Wait>,
    exited: Chain<Waker>,
}

impl fmt::Debug for Termination {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Termination").field("state", &self.state).field("full", &self.full).field("waits", &self.waits).finish_non_exhaustive()
    }
}

/// The time a [`Wait`] lasts.
pub(crate) struct Blocked<'a> {
    stop: &'a Termination,
    wait: Arc<Wait>,
}

impl Drop for Blocked<'_> {
    fn drop(&mut self) {
        self.wait.over.store(true, Ordering::SeqCst);
        self.stop.waits.prune(true, |w| w.over.load(Ordering::SeqCst));
    }
}

const REQUESTED: u8 = 1;
const UNWINDING: u8 = 2;
const TERMINATE: u8 = REQUESTED | UNWINDING;
const INTERRUPT: u8 = 4;
const COLLECT: u8 = 8;
const RECLAIM: u8 = 16;
const EXIT: u8 = 32;

/// The state once a termination is over: none is asked for, unless the agent has exited, which asks for the next one at once.
fn rearmed(s: u8) -> u8 {
    if s & EXIT == 0 { s & !TERMINATE } else { s & !TERMINATE | REQUESTED }
}

impl Termination {
    /// The calling thread parks until the guard goes: a termination asked for from now on unparks it.
    pub(crate) fn blocked_wait(&self) -> Blocked<'_> {
        let thread = std::thread::current();
        self.wait_for(Arc::new(move || thread.unpark()))
    }

    /// Either the caller, checking after this, sees a termination, or who asks for it sees the wait.
    fn wait_for(&self, wake: Wake) -> Blocked<'_> {
        let wait = Arc::new(Wait { wake, over: AtomicBool::new(false) });
        self.waits.push(Arc::clone(&wait));
        fence(Ordering::SeqCst);
        Blocked { stop: self, wait }
    }

    pub fn request(&self) {
        if self.state.try_update(Ordering::SeqCst, Ordering::SeqCst, |s| (s & TERMINATE == 0).then_some(s | REQUESTED)).is_ok() {
            fence(Ordering::SeqCst);
            let mut wakes: Vec<Wake> = Vec::new();
            self.waits.walk(|w| {
                if !w.over.load(Ordering::SeqCst) {
                    wakes.push(Arc::clone(&w.wake));
                }
                ControlFlow::Continue(())
            });
            for wake in wakes {
                wake();
            }
        }
    }

    /// Has every termination asked for from now on call `wake`.
    pub fn on_request(&self, wake: Wake) {
        self.waits.push(Arc::new(Wait { wake, over: AtomicBool::new(false) }));
    }

    pub fn cancel(&self) {
        let _ = self.state.try_update(Ordering::SeqCst, Ordering::SeqCst, |s| Some(rearmed(s)));
    }

    /// The agent exits, as `process.exit` does: what runs unwinds, whatever runs on it later unwinds too, and its event
    /// loop stops waiting for work still out (timers, host jobs) and returns at once.
    pub fn exit(&self) {
        self.state.fetch_or(EXIT, Ordering::SeqCst);
        self.request();
        fence(Ordering::SeqCst);
        for waker in self.exited.iter() {
            waker.wake_by_ref();
        }
    }

    pub fn has_exited(&self) -> bool {
        self.state.load(Ordering::Acquire) & EXIT != 0
    }

    /// Wake `waker`, besides those given before, when the agent exits, at once when it already has.
    pub fn on_exit(&self, waker: Waker) {
        let waker = self.exited.push(waker);
        fence(Ordering::SeqCst);
        if self.has_exited() {
            waker.wake_by_ref();
        }
    }

    #[inline]
    pub fn is_set(&self) -> bool {
        self.state.load(Ordering::Relaxed) & !RECLAIM != 0
    }

    pub fn is_terminating(&self) -> bool {
        self.state.load(Ordering::Relaxed) & TERMINATE != 0
    }

    /// The bits of the byte at `as_ptr` that running code is to stop for: a termination or an interrupt.
    pub const HALTS: u8 = TERMINATE | INTERRUPT;

    /// Whether code that cannot collect has to stop (`HALTS`).
    #[inline]
    pub fn halts(&self) -> bool {
        self.state.load(Ordering::Relaxed) & Self::HALTS != 0
    }

    /// A collection or a termination is waiting: what a native call may have made due. An interrupt is not: it is
    /// served at the next back edge or call, as it would be without the native call.
    #[inline]
    pub fn is_urgent(&self) -> bool {
        self.state.load(Ordering::Relaxed) & !(RECLAIM | INTERRUPT) != 0
    }

    pub fn observe(&self) -> bool {
        if !self.is_set() {
            return false;
        }
        let _ = self.state.try_update(Ordering::SeqCst, Ordering::SeqCst, |s| (s & TERMINATE == REQUESTED).then_some(s & !TERMINATE | UNWINDING));
        self.is_terminating()
    }

    pub fn finish(&self) {
        let _ = self.state.try_update(Ordering::SeqCst, Ordering::SeqCst, |s| (s & TERMINATE == UNWINDING).then_some(rearmed(s)));
    }

    pub fn interrupt(&self) {
        self.state.fetch_or(INTERRUPT, Ordering::SeqCst);
    }

    pub fn has_interrupt(&self) -> bool {
        self.state.load(Ordering::Relaxed) & INTERRUPT != 0
    }

    pub fn take_interrupt(&self) -> bool {
        self.state.fetch_and(!INTERRUPT, Ordering::SeqCst) & INTERRUPT != 0
    }

    pub fn request_collect(&self) {
        self.state.fetch_or(COLLECT, Ordering::SeqCst);
    }

    pub fn request_full_collect(&self) {
        self.full.store(true, Ordering::SeqCst);
        self.request_collect();
    }

    pub fn take_full_collect(&self) -> bool {
        self.full.swap(false, Ordering::SeqCst)
    }

    pub fn take_collect(&self) -> bool {
        self.state.fetch_and(!COLLECT, Ordering::SeqCst) & COLLECT != 0
    }

    /// Ask, from any thread, for a full collection at the isolate's next safe point, run as soon as running code reaches one and, for an isolate
    /// with an event loop, also when that loop is idle (see `Reclaimer`). `answer` runs on the isolate's thread once the collection has run and
    /// the buffer room it left unused has been given back. Returns false, dropping `answer` at once, when the isolate is gone.
    pub fn request_reclaim(&self, answer: Answer) -> bool {
        // Before the flag: who takes the flag finds the answer. Taken with an earlier flag, it is still before that collection
        if self.reclaims.push(answer).is_err() {
            return false;
        }
        self.state.fetch_or(COLLECT | RECLAIM, Ordering::SeqCst);
        true
    }

    pub(crate) fn wants_reclaim(&self) -> bool {
        self.state.load(Ordering::Relaxed) & RECLAIM != 0
    }

    /// The answers to the full collections asked for so far, when any was: the caller runs the collection and then the answers.
    pub fn take_reclaim(&self) -> Option<Vec<Answer>> {
        if self.state.fetch_and(!RECLAIM, Ordering::SeqCst) & RECLAIM == 0 {
            return None;
        }
        let mut answers: Vec<Answer> = self.reclaims.take().collect();
        answers.reverse();
        Some(answers)
    }

    /// The isolate is going away: drop the answers waiting for a collection, and every one asked for from now on.
    pub(crate) fn close_reclaims(&self) {
        let answers = self.reclaims.seal();
        self.state.fetch_and(!RECLAIM, Ordering::SeqCst);
        drop(answers);
    }
}

#[derive(Clone, Debug)]
pub struct IsolateHandle(pub Arc<Termination>);

impl IsolateHandle {
    /// Has the running script, or the next one, call the executor's interrupt hook soon.
    pub fn interrupt(&self) {
        self.0.interrupt();
    }

    pub fn terminate(&self) {
        self.0.request();
    }

    pub fn cancel_terminate(&self) {
        self.0.cancel();
    }

    pub fn is_terminating(&self) -> bool {
        self.0.is_terminating()
    }

    /// End the agent for good (see [`Termination::exit`]).
    pub fn exit(&self) {
        self.0.exit();
    }

    pub fn has_exited(&self) -> bool {
        self.0.has_exited()
    }

    /// Run `wait`, a wait of the host's on the isolate's own thread (in a heap callback), so that a termination asked for meanwhile calls `wake` to
    /// cut it short; `wait` checks [`IsolateHandle::is_terminating`] when woken.
    pub fn waiting<R>(&self, wake: Wake, wait: impl FnOnce() -> R) -> R {
        let _blocked = self.0.wait_for(wake);
        wait()
    }
}
