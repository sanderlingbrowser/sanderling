//! Where the sound goes.

#[cfg(not(any(windows, target_os = "macos")))]
mod alsa;
#[cfg(target_os = "macos")]
mod coreaudio;
#[cfg(not(any(windows, target_os = "macos")))]
mod pulse;
#[cfg(windows)]
mod wasapi;

use std::time::{Duration, Instant};

use crate::remote;

/// Takes two channels of `f32`.
pub trait Output {
    /// How many frames can be written now.
    fn room(&mut self) -> Result<usize, Lost>;
    fn write(&mut self, frames: &[[f32; 2]]) -> Result<(), Lost>;
    /// How long it takes until what is written now is heard.
    fn delay(&mut self) -> Duration;
    fn start(&mut self);
    fn stop(&mut self);
    /// Drops what has not been heard.
    fn clear(&mut self);
}

/// The device is gone, for example because headphones were unplugged.
#[derive(Debug)]
pub struct Lost;

/// How much is written ahead.
pub const BUFFER: Duration = Duration::from_millis(200);

pub fn open(rate: u32) -> Box<dyn Output> {
    match remote::host() {
        Some(host) => host.output(rate).unwrap_or_else(|| Box::new(Silent::new(rate))),
        None => open_here(rate),
    }
}

/// The same in this process.
pub fn open_here(rate: u32) -> Box<dyn Output> {
    #[cfg(windows)]
    if let Some(output) = wasapi::open(rate) {
        return Box::new(output);
    }
    #[cfg(target_os = "macos")]
    if let Some(output) = coreaudio::open(rate) {
        return Box::new(output);
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    match pulse::open(rate) {
        Ok(output) => return Box::new(output),
        // ALSA would only lead to the same server, and waits for it for ever.
        Err(pulse::Missing::Device) => {},
        Err(pulse::Missing::Server) => {
            if let Some(output) = alsa::open(rate) {
                return Box::new(output);
            }
        },
    }
    Box::new(Silent::new(rate))
}

/// Takes sound at the right speed, for computers without a device for it.
struct Silent {
    rate: u32,
    /// Frames that are left, counted at a time.
    left: f64,
    counted: Instant,
    running: bool,
}

impl Silent {
    fn new(rate: u32) -> Self {
        Self { rate, left: 0.0, counted: Instant::now(), running: false }
    }

    fn count(&mut self) -> f64 {
        let now = Instant::now();
        if self.running {
            let played = (now - self.counted).as_secs_f64() * f64::from(self.rate);
            self.left = (self.left - played).max(0.0);
        }
        self.counted = now;
        self.left
    }
}

impl Output for Silent {
    fn room(&mut self) -> Result<usize, Lost> {
        let size = BUFFER.as_secs_f64() * f64::from(self.rate);
        Ok((size - self.count()).max(0.0) as usize)
    }

    fn write(&mut self, frames: &[[f32; 2]]) -> Result<(), Lost> {
        self.count();
        self.left += frames.len() as f64;
        Ok(())
    }

    fn delay(&mut self) -> Duration {
        Duration::from_secs_f64(self.count() / f64::from(self.rate))
    }

    fn start(&mut self) {
        self.count();
        self.running = true;
    }

    fn stop(&mut self) {
        self.count();
        self.running = false;
    }

    fn clear(&mut self) {
        self.left = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Condvar, Mutex};
    use std::thread::sleep;

    use super::*;
    use crate::timer::Precise;

    /// With the device of this computer, or none. It plays silence.
    /// Says how punctual this computer is, for reading the results of other tests:
    /// `cargo test --release -p sanderling-media --lib timings -- --ignored --nocapture`
    #[test]
    #[ignore = "only prints"]
    fn timings() {
        let waits = |name: &str| {
            for wanted in [10, 13, 40, 200] {
                let (lock, never) = (Mutex::new(()), Condvar::new());
                let mut times: Vec<f64> = (0..2000 / wanted)
                    .map(|_| {
                        let start = Instant::now();
                        drop(never.wait_timeout(lock.lock().unwrap(), Duration::from_millis(wanted)));
                        start.elapsed().as_secs_f64() * 1000.0
                    })
                    .collect();
                times.sort_by(f64::total_cmp);
                let (middle, most) = (times[times.len() / 2], times[times.len() - 1]);
                println!("{name}, {wanted} ms: mostly {middle:.1}, at most {most:.1}");
            }
        };
        waits("waits as usual");
        let _precise = Precise::new();
        waits("precise waits");

        const RATE: u32 = 48_000;
        for name in ["first", "second"] {
            let start = Instant::now();
            let mut output = open(RATE);
            println!("{name} device opened after {:?}", start.elapsed());
            let room = output.room().unwrap();
            output.write(&vec![[0.0; 2]; room]).unwrap();
            let start = Instant::now();
            output.start();
            let mut before = output.room().unwrap();
            let mut taken = Vec::new();
            while start.elapsed() < Duration::from_millis(1500) {
                let room = output.room().unwrap();
                if room != before {
                    let delay = output.delay().as_secs_f64() * 1000.0;
                    let time = start.elapsed().as_secs_f64() * 1000.0;
                    taken.push(format!("{time:.0}: {} ({delay:.0})", room as i64 - before as i64));
                }
                before = room;
                // Keeps it going for a while.
                if room > RATE as usize / 10 && start.elapsed() < Duration::from_millis(1200) {
                    output.write(&vec![[0.0; 2]; room]).unwrap();
                    before = output.room().unwrap();
                }
                sleep(Duration::from_millis(1));
            }
            println!("ms: frames taken (delay in ms), of {}: {}", taken.len(), taken[..taken.len().min(60)].join(", "));
        }
    }

    #[test]
    fn goes_at_the_right_speed() {
        const RATE: u32 = 48_000;
        let mut output = open(RATE);
        let mut written = 0;
        let mut started = None;
        while started.is_none_or(|start: Instant| start.elapsed() < Duration::from_millis(1500)) {
            let room = output.room().unwrap();
            output.write(&vec![[0.0; 2]; room]).unwrap();
            written += room;
            if started.is_none() {
                output.start();
                started = Some(Instant::now());
            }
            sleep(Duration::from_millis(20));
        }
        let heard = written as f64 / f64::from(RATE) - output.delay().as_secs_f64();
        let time = started.unwrap().elapsed().as_secs_f64();
        assert!((heard - time).abs() < 0.3, "{heard} s of sound in {time} s");

        output.stop();
        sleep(Duration::from_millis(100));
        let delay = output.delay();
        sleep(Duration::from_millis(300));
        let later = output.delay();
        assert!(delay.abs_diff(later) < Duration::from_millis(50), "{delay:?}, then {later:?}");
        output.clear();
        sleep(Duration::from_millis(100));
        assert!(output.room().unwrap() > RATE as usize / 10);
    }
}
