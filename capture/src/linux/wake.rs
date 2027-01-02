//! Waiting for a file of the system, but not when it is time to stop.

use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::thread::JoinHandle;
use std::time::Duration;

use crate::Problem;

/// What the thread has.
pub struct Sleeper(UnixStream);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Woken {
    /// There is something to read, or an error to get.
    Ready,
    TimedOut,
    Stopped,
}

impl Sleeper {
    pub fn wait(&self, file: RawFd, time: Option<Duration>) -> Woken {
        let mut files = [file, self.0.as_raw_fd()].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        let time = time.map_or(-1, |time| time.as_millis().min(1 << 30) as i32);
        loop {
            // SAFETY: there are two.
            let count = unsafe { libc::poll(files.as_mut_ptr(), 2, time) };
            if count < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return match (count, files[1].revents) {
                (0, _) => Woken::TimedOut,
                (_, 0) if count > 0 => Woken::Ready,
                _ => Woken::Stopped,
            };
        }
    }
}

/// A thread that ends when this is dropped, and before that returns.
pub struct Thread {
    wake: Option<UnixStream>,
    thread: Option<JoinHandle<()>>,
}

impl Thread {
    pub fn new(name: &str, run: impl FnOnce(Sleeper) + Send + 'static) -> Result<Self, Problem> {
        let (wake, sleeper) = UnixStream::pair().map_err(crate::failed)?;
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || run(Sleeper(sleeper)))
            .map_err(crate::failed)?;
        Ok(Self {
            wake: Some(wake),
            thread: Some(thread),
        })
    }
}

impl Drop for Thread {
    fn drop(&mut self) {
        // The other end sees that this one is gone.
        self.wake = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
