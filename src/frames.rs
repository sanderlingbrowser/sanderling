//! Tells Servo when the monitor shows a new picture, for scrolling and animations. Servo's own
//! timer does not know about the monitor.

use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

use servo::RefreshDriver;
use windows_sys::Win32::Graphics::Dwm::DwmFlush;

/// No monitor is faster than this. When nothing is shown, Windows may not wait at all.
const SHORTEST: Duration = Duration::from_millis(2);
const FALLBACK: Duration = Duration::from_millis(8);

type Callback = Box<dyn Fn() + Send>;

pub struct Frames {
    /// The thread ends when this is dropped.
    waiting: Sender<Callback>,
}

impl Frames {
    pub fn new() -> std::io::Result<Self> {
        let (waiting, callbacks) = mpsc::channel::<Callback>();
        thread::Builder::new()
            .name("Frames".into())
            .spawn(move || {
                let mut last = Instant::now();
                while let Ok(callback) = callbacks.recv() {
                    // SAFETY: this only waits.
                    let result = unsafe { DwmFlush() };
                    if result < 0 || last.elapsed() < SHORTEST {
                        thread::sleep(FALLBACK);
                    }
                    last = Instant::now();
                    callback();
                    for callback in callbacks.try_iter() {
                        callback();
                    }
                }
            })?;
        Ok(Self { waiting })
    }
}

impl RefreshDriver for Frames {
    fn observe_next_frame(&self, callback: Callback) {
        // This fails only if the thread has crashed. Without it, nothing would move any more.
        if let Err(error) = self.waiting.send(callback) {
            (error.0)();
        }
    }
}
