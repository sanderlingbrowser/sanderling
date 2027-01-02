//! Doing something again and again.

use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::Problem;

/// A thread that does something at a steady pace until this is dropped.
pub struct Repeat {
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Repeat {
    /// Until `action` returns false. It gets the number of the turn, which jumps if the computer
    /// is too slow.
    pub fn new(
        name: &str,
        rate: f64,
        mut action: impl FnMut(u64) -> bool + Send + 'static,
    ) -> Result<Self, Problem> {
        let (stop, stopped) = channel();
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let start = Instant::now();
                let mut turn = 0;
                loop {
                    let until = start + Duration::from_secs_f64(turn as f64 / rate);
                    let time = until.saturating_duration_since(Instant::now());
                    if stopped.recv_timeout(time) != Err(RecvTimeoutError::Timeout) || !action(turn)
                    {
                        return;
                    }
                    turn = (turn + 1).max((start.elapsed().as_secs_f64() * rate) as u64);
                }
            })
            .map_err(crate::failed)?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}

impl Drop for Repeat {
    fn drop(&mut self) {
        self.stop = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
