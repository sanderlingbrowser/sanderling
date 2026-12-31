//! Scoped threads as [`std::thread::scope`] has them, but on threads that stay a while for the next scope.
//!
//! A page has dozens of scripts that are worth some threads. A new one starts with cold memory for each, and leaves the allocator pages behind that are mostly
//! empty but for the little that outlives it.

use core::any::Any;
use core::marker::PhantomData;
use core::time::Duration;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::Builder;

use crate::js::{STACK_BASE, STACK_PER_LEVEL};

/// The stack of the threads that stay. What needs a larger one gets a thread of its own.
const STACK: usize = STACK_BASE + 1000 * STACK_PER_LEVEL;

/// How many stay at most.
const MOST: usize = 6;

/// For how long.
const STAY: Duration = Duration::from_secs(5);

struct Job {
    run: Box<dyn FnOnce() + Send>,
    open: Arc<Open>,
}

/// The jobs of a scope that have not ended.
#[derive(Default)]
struct Open {
    jobs: Mutex<Jobs>,
    ended: Condvar,
}

#[derive(Default)]
struct Jobs {
    count: usize,
    /// What one of them panicked with.
    panic: Option<Box<dyn Any + Send>>,
}

impl Open {
    fn jobs(&self) -> MutexGuard<'_, Jobs> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn end(&self) {
        self.jobs().count -= 1;
        self.ended.notify_all();
    }

    fn wait(&self) -> Option<Box<dyn Any + Send>> {
        let mut jobs = self.jobs();
        while jobs.count > 0 {
            jobs = self.ended.wait(jobs).unwrap_or_else(PoisonError::into_inner);
        }
        jobs.panic.take()
    }
}

/// The threads without a job, by number, the one that had one last at the end.
struct Idle {
    threads: Vec<(u64, Sender<Job>)>,
    made: u64,
}

static IDLE: Mutex<Idle> = Mutex::new(Idle { threads: Vec::new(), made: 0 });

impl Idle {
    fn get() -> MutexGuard<'static, Self> {
        IDLE.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start(stack: usize, job: Job) -> std::io::Result<()> {
        if stack > STACK {
            return Builder::new().stack_size(stack).spawn(move || {
                (job.run)();
                job.open.end();
            }).map(drop);
        }
        let mut job = job;
        let me = {
            let mut idle = Self::get();
            while let Some((_, thread)) = idle.threads.pop() {
                match thread.send(job) {
                    Ok(()) => return Ok(()),
                    Err(back) => job = back.0,
                }
            }
            idle.made += 1;
            idle.made
        };
        Builder::new().name("Compiler".into()).stack_size(STACK).spawn(move || Self::serve(me, job)).map(drop)
    }

    /// Does `job`, and those that come soon after it.
    fn serve(me: u64, mut job: Job) {
        let (door, jobs) = channel();
        loop {
            (job.run)();
            let stays = {
                let mut idle = Self::get();
                let stays = idle.threads.len() < MOST;
                if stays {
                    idle.threads.push((me, door.clone()));
                }
                stays
            };
            // Only now, so that who waits for it finds this thread for the next job.
            job.open.end();
            if !stays {
                return;
            }
            let Some(next) = Self::next(me, &jobs) else { return };
            job = next;
        }
    }

    fn next(me: u64, jobs: &Receiver<Job>) -> Option<Job> {
        match jobs.recv_timeout(STAY) {
            Ok(job) => Some(job),
            Err(RecvTimeoutError::Disconnected) => None,
            Err(RecvTimeoutError::Timeout) => {
                let mut idle = Self::get();
                if let Some(at) = idle.threads.iter().position(|(n, _)| *n == me) {
                    idle.threads.remove(at);
                    return None;
                }
                // Someone took this thread for a job, which is on its way.
                drop(idle);
                jobs.recv().ok()
            }
        }
    }
}

/// Lets go of `thing` on one of the threads, without waiting for it: of what is large, that takes the system milliseconds.
pub fn drop_later(thing: impl Send + 'static) {
    let open = Arc::new(Open { jobs: Mutex::new(Jobs { count: 1, panic: None }), ended: Condvar::new() });
    // Without a thread it goes here.
    _ = Idle::start(0, Job { run: Box::new(move || drop(thing)), open });
}

/// Where threads can be started that borrow from `'env`.
pub struct Scope<'scope, 'env: 'scope> {
    open: Arc<Open>,
    scope: PhantomData<&'scope mut &'scope ()>,
    env: PhantomData<&'env mut &'env ()>,
}

/// Runs `f`, and returns when the jobs it started have ended. Panics if one of them did.
pub fn scope<'env, R>(f: impl for<'scope> FnOnce(&'scope Scope<'scope, 'env>) -> R) -> R {
    let scope = Scope { open: Arc::default(), scope: PhantomData, env: PhantomData };
    let r = catch_unwind(AssertUnwindSafe(|| f(&scope)));
    let panic = scope.open.wait();
    match (r, panic) {
        (Ok(r), None) => r,
        (Err(panic), _) | (_, Some(panic)) => resume_unwind(panic),
    }
}

impl<'scope> Scope<'scope, '_> {
    /// Runs `f` on another thread, with at least `stack` bytes of native stack.
    pub fn spawn(&'scope self, stack: usize, f: impl FnOnce() + Send + 'scope) -> std::io::Result<()> {
        let open = Arc::clone(&self.open);
        let run: Box<dyn FnOnce() + Send + 'scope> = Box::new(move || {
            if let Err(panic) = catch_unwind(AssertUnwindSafe(f)) {
                open.jobs().panic = Some(panic);
            }
        });
        // SAFETY: only makes it last longer in name. `scope` does not return before the job has ended, and with it what the closure borrows is let go.
        let run = unsafe { core::mem::transmute::<Box<dyn FnOnce() + Send + 'scope>, Box<dyn FnOnce() + Send + 'static>>(run) };
        self.open.jobs().count += 1;
        let started = Idle::start(stack, Job { run, open: Arc::clone(&self.open) });
        if started.is_err() {
            self.open.end();
        }
        started
    }
}

/// Runs `f` on another thread, with at least `stack` bytes of native stack, and waits for it.
pub fn on_stack<R: Send>(stack: usize, f: impl FnOnce() -> R + Send) -> std::io::Result<R> {
    let mut r = None;
    scope(|s| s.spawn(stack, || r = Some(f())))?;
    Ok(r.expect("the job has ended"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn jobs_end_before_their_scope() {
        for _ in 0..200 {
            let done = AtomicUsize::new(0);
            scope(|s| {
                for _ in 0..2 * MOST {
                    s.spawn(1, || _ = done.fetch_add(1, Ordering::Relaxed)).expect("a thread");
                }
            });
            assert_eq!(done.into_inner(), 2 * MOST);
        }
        assert!(Idle::get().threads.len() <= MOST);
    }

    #[test]
    fn stacks_are_as_large_as_asked_for() {
        fn deep(n: usize) -> usize {
            let room = core::hint::black_box([n; 1024]);
            if n == 0 { 0 } else { deep(n - 1) + room[n % 1024] - n + 1 }
        }
        let n = 2 * STACK / size_of::<[usize; 1024]>();
        assert_eq!(on_stack(5 * STACK, || deep(n)).expect("a thread"), n);
    }

    #[test]
    fn panics_come_back() {
        let r = catch_unwind(|| on_stack(1, || panic!("here")));
        assert_eq!(r.expect_err("a panic").downcast_ref(), Some(&"here"));
        assert_eq!(on_stack(1, || 7).expect("a thread"), 7);
    }
}
