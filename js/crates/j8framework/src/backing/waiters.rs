use alloc::sync::{Arc, Weak};
use core::ops::ControlFlow;
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering, fence};
use core::time::Duration;
use std::thread::{self, Thread};
use std::time::Instant;

use j8lockfree::{AtomicRefCell, OnceBox, Oneshot, Roster, Sender};

use super::wait_async::{AsyncRegistration, Inbox, Notification, WaitKey};
use crate::{Error, Termination};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitResult {
    NotEqual,
    TimedOut,
    Ok,
}

/// In the list, its value not compared yet.
const PENDING: u8 = 0;
/// Its value was the expected one: it waits.
const WAITING: u8 = 1;
/// Its value was another one: it never waited.
const NOT_EQUAL: u8 = 2;
/// Taken by a notify.
const NOTIFIED: u8 = 3;
/// Gone by itself: timed out, terminated or dropped.
const GONE: u8 = 4;

/// What a waiter waits for: `size` bytes at `at` that hold `expected`.
#[derive(Clone, Copy)]
pub(super) struct Place {
    pub(super) at: usize,
    pub(super) size: usize,
    pub(super) expected: u64,
}

enum Sleeper {
    Thread(Thread),
    Async { key: WaitKey, ready: AtomicRefCell<Option<Sender<()>>> },
}

/// One wait. Whoever moves `state` from `WAITING` has it, so a notify, a timeout and a termination never both do.
pub(super) struct Waiter {
    place: Place,
    state: AtomicU8,
    sleeper: Sleeper,
}

impl Waiter {
    fn new(place: Place, sleeper: Sleeper) -> Arc<Self> {
        Arc::new(Self { place, state: AtomicU8::new(PENDING), sleeper })
    }

    /// Compare the value, unless that is done. The waiter does it once it is in the list, and a notify that finds it before that does it in its
    /// place: either the waiter sees what was written before the notify, or the notify sees the waiter.
    fn settle(&self, read: impl Fn(usize) -> u64) -> bool {
        if self.state.load(Ordering::SeqCst) == PENDING {
            let to = if read(self.place.size) == self.place.expected { WAITING } else { NOT_EQUAL };
            let _ = self.state.compare_exchange(PENDING, to, Ordering::SeqCst, Ordering::SeqCst);
        }
        self.state.load(Ordering::SeqCst) != NOT_EQUAL
    }

    fn take(&self, to: u8) -> bool {
        self.state.compare_exchange(WAITING, to, Ordering::SeqCst, Ordering::SeqCst).is_ok()
    }

    fn is_over(&self) -> bool {
        !matches!(self.state.load(Ordering::SeqCst), PENDING | WAITING)
    }

    /// Leave by itself; the job to wake, when nobody else had this waiter.
    pub(super) fn leave(&self) -> Option<Sender<()>> {
        if !self.take(GONE) {
            return None;
        }
        match &self.sleeper {
            Sleeper::Async { ready, .. } => ready.borrow_mut().take(),
            Sleeper::Thread(_) => None,
        }
    }
}

#[derive(Default)]
struct Bucket {
    waiters: Roster<Waiter>,
    over: AtomicUsize,
}

impl Bucket {
    /// Take out what is over: at the front each time, everywhere once it may be half of the list, so that `n` waiters leaving in any order walk
    /// the list a few times and not `n` times.
    fn tidy(&self, over: usize) {
        let over = self.over.fetch_add(over, Ordering::Relaxed) + over;
        let all = over * 2 >= self.waiters.len();
        if all {
            self.over.store(0, Ordering::Relaxed);
        }
        self.waiters.prune(all, Waiter::is_over);
    }
}

const BUCKETS: usize = 64;

/// The waiters of one shared memory, by address, in the order they came. Without locks: see [`Waiter::settle`] and [`Roster`].
pub(super) struct WaitQueues([OnceBox<Bucket>; BUCKETS]);

impl Default for WaitQueues {
    fn default() -> Self {
        Self([const { OnceBox::new() }; BUCKETS])
    }
}

impl core::fmt::Debug for WaitQueues {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("WaitQueues")
    }
}

impl WaitQueues {
    fn bucket(&self, at: usize) -> &OnceBox<Bucket> {
        &self.0[(at >> 2) % BUCKETS]
    }

    pub(super) fn tidy(&self, at: usize) {
        if let Some(bucket) = self.bucket(at).get() {
            bucket.tidy(1);
        }
    }

    fn enlist(&self, waiter: &Arc<Waiter>, read: impl Fn(usize) -> u64) -> bool {
        let bucket = self.bucket(waiter.place.at).get_or_init(Bucket::default);
        bucket.waiters.push(Arc::clone(waiter));
        // Pairs with the fence of `notify`, for a value written by a plain store
        fence(Ordering::SeqCst);
        let waits = waiter.settle(read);
        if !waits {
            bucket.tidy(1);
        }
        waits
    }

    pub(super) fn wait(&self, place: Place, read: impl Fn(usize) -> u64, timeout: Option<Duration>, stop: &Termination, serve: &mut dyn FnMut()) -> Result<WaitResult, Error> {
        if read(place.size) != place.expected {
            return Ok(WaitResult::NotEqual);
        }
        if timeout == Some(Duration::ZERO) {
            return Ok(WaitResult::TimedOut);
        }
        let waiter = Waiter::new(place, Sleeper::Thread(thread::current()));
        if !self.enlist(&waiter, read) {
            return Ok(WaitResult::NotEqual);
        }
        let _blocked = stop.blocked_wait();
        let start = Instant::now();
        let result = loop {
            if stop.has_interrupt() {
                serve();
            }
            if stop.observe() {
                break Err(Error::Terminated);
            }
            if waiter.is_over() {
                return Ok(WaitResult::Ok);
            }
            // An unpark that comes between the checks above and here makes the park return at once
            let Some(timeout) = timeout else {
                thread::park();
                continue;
            };
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                break Ok(WaitResult::TimedOut);
            }
            thread::park_timeout(remaining);
        };
        if waiter.take(GONE) {
            self.tidy(place.at);
            return result;
        }
        // Notified at the last moment: the notify counted this waiter
        result.map(|_| WaitResult::Ok)
    }

    pub(super) fn register_async(self: &Arc<Self>, place: Place, read: impl Fn(usize) -> u64, timeout: Option<Duration>, key: WaitKey) -> Result<AsyncRegistration, WaitResult> {
        if read(place.size) != place.expected {
            return Err(WaitResult::NotEqual);
        }
        if timeout == Some(Duration::ZERO) {
            return Err(WaitResult::TimedOut);
        }
        let (send, ready) = Oneshot::new();
        let waiter = Waiter::new(place, Sleeper::Async { key, ready: AtomicRefCell::new(Some(send)) });
        if !self.enlist(&waiter, read) {
            return Err(WaitResult::NotEqual);
        }
        Ok(AsyncRegistration::new(Ticket { queues: Arc::downgrade(self), waiter }, ready))
    }

    pub(super) fn notify(&self, at: usize, limit: usize, local: Option<&Arc<Inbox>>, read: impl Fn(usize) -> u64) -> Notification {
        let mut notification = Notification::default();
        fence(Ordering::SeqCst);
        let Some(bucket) = self.bucket(at).get().filter(|_| limit > 0) else { return notification };
        bucket.waiters.walk(|waiter| {
            if waiter.place.at != at || !waiter.settle(&read) || !waiter.take(NOTIFIED) {
                return ControlFlow::Continue(());
            }
            notification.count += 1;
            match &waiter.sleeper {
                Sleeper::Thread(thread) => thread.unpark(),
                Sleeper::Async { key, ready } => {
                    if local.is_some_and(|local| key.is_of(local)) {
                        notification.local.push(key.id);
                    } else {
                        // Publish in the order of the list; wake the destination after the walk.
                        key.post(WaitResult::Ok);
                        if !notification.posted.iter().any(|inbox| key.is_of(inbox)) {
                            notification.posted.push(Arc::clone(&key.inbox));
                        }
                    }
                    notification.wakes.extend(ready.borrow_mut().take());
                }
            }
            if notification.count == limit { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
        });
        if notification.count > 0 {
            bucket.tidy(notification.count);
        }
        notification
    }

    #[cfg(test)]
    fn waiting(&self, at: usize) -> usize {
        let mut waiting = 0;
        if let Some(bucket) = self.bucket(at).get() {
            bucket.waiters.walk(|w| {
                if w.place.at == at && w.state.load(Ordering::SeqCst) == WAITING {
                    waiting += 1;
                }
                ControlFlow::Continue(())
            });
        }
        waiting
    }
}

/// The means of an async wait to leave its queue.
#[derive(Clone)]
pub(super) struct Ticket {
    queues: Weak<WaitQueues>,
    waiter: Arc<Waiter>,
}

impl Ticket {
    /// The job to wake, when neither a notify nor another holder of the ticket had the waiter.
    pub(super) fn take(&self) -> Option<Sender<()>> {
        let ready = self.waiter.leave()?;
        if let Some(queues) = self.queues.upgrade() {
            queues.tidy(self.waiter.place.at);
        }
        Some(ready)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SharedMemory;
    use alloc::vec::Vec;
    use std::sync::mpsc;
    use std::thread;

    fn await_entry(mem: &SharedMemory, expected: usize) {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if mem.waiters.get().is_some_and(|queues| queues.waiting(0) == expected) {
                return;
            }
            assert!(Instant::now() < until, "waiters did not register");
            thread::yield_now();
        }
    }

    #[test]
    fn notify_selects_waiters_in_registration_order() {
        let memory = SharedMemory::new(8, None).unwrap();
        let timeout = Some(Duration::from_secs(5));
        thread::scope(|scope| {
            let (send, results) = mpsc::channel();
            for index in 0..3 {
                let send = send.clone();
                let memory = &memory;
                scope.spawn(move || {
                    let result = memory.wait(0, 4, 0, timeout, &Termination::default());
                    send.send((index, result.unwrap())).unwrap();
                });
                await_entry(memory, index + 1);
            }

            assert_eq!(memory.notify(4, usize::MAX), 0);
            for index in 0..3 {
                assert_eq!(memory.notify(0, 1), 1);
                assert_eq!(results.recv_timeout(Duration::from_secs(1)).unwrap(), (index, WaitResult::Ok));
            }
            assert_eq!(memory.notify(0, usize::MAX), 0);
            assert_eq!(memory.waiters.get().unwrap().waiting(0), 0);
        });
    }

    #[test]
    fn timeout_and_notify_claim_a_waiter_only_once() {
        let memory = SharedMemory::new(8, None).unwrap();
        for i in 0..48 {
            let start = std::sync::Barrier::new(2);
            thread::scope(|scope| {
                let shared = &memory;
                let start = &start;
                // A thread joining after the notifier is legal. A notification that removes
                // an actual waiter must be paired with exactly one successful wait.
                let join = scope.spawn(move || {
                    start.wait();
                    shared.wait(0, 4, 0, Some(Duration::from_millis(2)), &Termination::default()).unwrap()
                });
                start.wait();
                if i % 2 == 0 {
                    thread::sleep(Duration::from_millis(2));
                } else {
                    thread::yield_now();
                }
                let count = memory.notify(0, 1);
                let outcome = join.join().unwrap();
                assert_eq!(outcome, if count == 0 { WaitResult::TimedOut } else { WaitResult::Ok });
                assert_eq!(memory.notify(0, 1), 0);
            });
        }
    }

    #[test]
    fn termination_removes_an_indefinite_waiter() {
        let memory = SharedMemory::new(8, None).unwrap();
        let stop = Arc::new(Termination::default());
        let (send, result) = mpsc::channel();
        let (shared, termination) = (Arc::clone(&memory), Arc::clone(&stop));
        let job = thread::spawn(move || send.send(shared.wait(0, 8, 0, None, &termination)).unwrap());
        await_entry(&memory, 1);
        stop.request();
        assert!(matches!(result.recv_timeout(Duration::from_secs(1)), Ok(Err(Error::Terminated))));
        job.join().unwrap();
        assert_eq!(memory.notify(0, usize::MAX), 0);
    }

    #[test]
    fn a_wait_racing_with_a_store_and_a_notify_is_never_lost() {
        const ROUNDS: usize = if cfg!(miri) { 20 } else { 2_000 };
        for _ in 0..ROUNDS {
            let memory = SharedMemory::new(8, None).unwrap();
            let start = std::sync::Barrier::new(2);
            thread::scope(|scope| {
                let waiter = scope.spawn(|| {
                    start.wait();
                    memory.wait(0, 4, 0, Some(Duration::from_secs(10)), &Termination::default()).unwrap()
                });
                start.wait();
                memory.update(0, 4, |_| Some(1));
                let count = memory.notify(0, usize::MAX);
                let outcome = waiter.join().unwrap();
                assert_eq!(outcome, if count == 1 { WaitResult::Ok } else { WaitResult::NotEqual }, "count {count}");
            });
        }
    }

    #[test]
    fn notifies_share_the_waiters_of_their_address_only() {
        const WAITERS: usize = 8;
        let memory = SharedMemory::new(1024, None).unwrap();
        // 0 and 256 fall in one bucket
        thread::scope(|scope| {
            let waits: Vec<_> = (0..WAITERS * 2)
                .map(|i| {
                    let memory = &memory;
                    scope.spawn(move || memory.wait(i % 2 * 256, 4, 0, Some(Duration::from_secs(10)), &Termination::default()).unwrap())
                })
                .collect();
            await_entry(&memory, WAITERS);
            while memory.waiters.get().unwrap().waiting(256) < WAITERS {
                thread::yield_now();
            }
            assert_eq!(memory.notify(512, usize::MAX), 0, "nobody waits there");
            let counts: Vec<_> = (0..4).map(|_| scope.spawn(|| memory.notify(0, 3))).collect();
            assert_eq!(counts.into_iter().map(|c| c.join().unwrap()).sum::<usize>(), WAITERS, "each waiter is counted once");
            assert_eq!(memory.waiters.get().unwrap().waiting(256), WAITERS, "the other address still waits");
            assert_eq!(memory.notify(256, usize::MAX), WAITERS);
            for w in waits {
                assert_eq!(w.join().unwrap(), WaitResult::Ok);
            }
        });
    }

    #[test]
    fn a_termination_racing_with_a_wait_is_never_lost() {
        const ROUNDS: usize = if cfg!(miri) { 20 } else { 2_000 };
        let memory = SharedMemory::new(8, None).unwrap();
        for _ in 0..ROUNDS {
            let stop = Termination::default();
            let start = std::sync::Barrier::new(2);
            thread::scope(|scope| {
                let waiter = scope.spawn(|| {
                    start.wait();
                    memory.wait(0, 4, 0, Some(Duration::from_secs(10)), &stop)
                });
                start.wait();
                stop.request();
                assert!(matches!(waiter.join().unwrap(), Err(Error::Terminated)));
            });
            assert_eq!(memory.notify(0, usize::MAX), 0);
        }
    }
}
