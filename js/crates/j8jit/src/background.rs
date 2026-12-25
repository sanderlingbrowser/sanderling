//! Compiling away from the script: a function's graph goes to a thread of a pool and its machine code comes back when it
//! is ready, while the interpreter goes on with the function.
//!
//! The graph is built, and the code installed, on the isolate's thread: both read and write its heap and tables. What
//! lies between, by far the most of the time, needs only the graph and some addresses.

use alloc::boxed::Box;
use core::num::NonZeroUsize;
use core::panic::AssertUnwindSafe;
use std::sync::Mutex;
use std::sync::mpsc;

use functable::Executor;
use j8codegen::NativeBackend;
use j8lockfree::{Oneshot, Receiver};
use moremath::ThreadMulti;

/// Compiles one thing after another.
#[derive(Default)]
pub struct Worker {
    backend: Option<NativeBackend>,
    done: usize,
}

impl Worker {
    /// After how many jobs the back end is made anew: it keeps every constant, type and name it has seen.
    const RENEW: usize = 1000;

    pub fn run<T>(&mut self, job: impl FnOnce(&NativeBackend) -> T) -> T {
        if self.done == Self::RENEW {
            *self = Self::default();
        }
        self.done += 1;
        job(self.backend.get_or_insert_with(NativeBackend::default))
    }

    /// Runs what `jobs` gives until nobody can send any more.
    fn serve(mut self, jobs: &Mutex<mpsc::Receiver<Job>>) {
        loop {
            let Ok(next) = jobs.lock().map(|j| j.recv()) else { return };
            let Ok(job) = next else { return };
            job(&mut self);
        }
    }
}

type Job = Box<dyn FnOnce(&mut Worker) + Send>;

/// Where the result of a job appears: `None` when the compiler panicked.
pub type Answer<T> = Receiver<Option<T>>;

/// The threads that compile.
pub struct Background(mpsc::Sender<Job>);

impl Background {
    /// The most threads that compile at once.
    const THREADS: usize = 4;
    const STACK: usize = 256 << 20;

    /// Starts the threads: half of the processor's, at most `THREADS`. They end once this is dropped, each after the job it
    /// is at; nobody waits for them.
    pub fn start() -> Option<Self> {
        let half = std::thread::available_parallelism().map_or(1, |n| n.get() / 2);
        let n = NonZeroUsize::new(half.clamp(1, Self::THREADS))?;
        let (send, receive) = mpsc::channel::<Job>();
        let serve = move || {
            let jobs = Mutex::new(receive);
            ThreadMulti::from(n).execute((0..n.get()).map(|_| || Worker::default().serve(&jobs)).collect());
        };
        std::thread::Builder::new().name("j8jit".into()).stack_size(Self::STACK).spawn(serve).ok()?;
        Some(Self(send))
    }

    /// Has `job` run; `None` when no thread is left to.
    pub fn submit<T: Send + 'static>(&self, job: impl FnOnce(&NativeBackend) -> T + Send + 'static) -> Option<Answer<T>> {
        let (send, answer) = Oneshot::new();
        let job: Job = Box::new(move |worker| {
            let made = std::panic::catch_unwind(AssertUnwindSafe(|| worker.run(job))).ok();
            if made.is_none() {
                *worker = Worker::default();
            }
            send.send(made);
        });
        self.0.send(job).ok()?;
        Some(answer)
    }
}
