//! Lets the echo of what pages play be taken out of what microphones hear.

use std::sync::atomic::{AtomicUsize, Ordering};

use sanderling_capture::Played;

/// Of what [`Played`] takes.
const RATE: f64 = 48_000.0;

/// How many microphones want it.
static COUNT: AtomicUsize = AtomicUsize::new(0);

/// There while a microphone wants it. Costs nothing otherwise.
pub struct Listening;

impl Listening {
    pub fn new() -> Self {
        COUNT.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        COUNT.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Call this before the first page.
pub fn prepare() {
    sanderling_media::listen_to_outputs(
        || COUNT.load(Ordering::Relaxed) > 0,
        |rate| {
            let mut played = Played::new();
            let mut stretch = Stretch::new(rate);
            Box::new(move |frames, delay| played.add(&stretch.add(frames), delay))
        },
    );
}

/// Brings sound to 48 kHz. Echo needs no better quality than lines between the values.
struct Stretch {
    /// How far one frame of the result is in the sound.
    step: f64,
    /// Where the next one is, after `last`.
    place: f64,
    last: [f32; 2],
}

impl Stretch {
    fn new(rate: u32) -> Self {
        Self {
            step: f64::from(rate) / RATE,
            place: 0.0,
            last: [0.0; 2],
        }
    }

    fn add(&mut self, frames: &[[f32; 2]]) -> Vec<[f32; 2]> {
        if self.step == 1.0 {
            return frames.to_vec();
        }
        let mut out = Vec::with_capacity((frames.len() as f64 / self.step) as usize + 1);
        for frame in frames {
            while self.place < 1.0 {
                let part = self.place as f32;
                out.push([0, 1].map(|side| self.last[side] * (1.0 - part) + frame[side] * part));
                self.place += self.step;
            }
            self.place -= 1.0;
            self.last = *frame;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_rates() {
        for rate in [8_000, 44_100, 48_000, 96_000, 192_000] {
            let mut stretch = Stretch::new(rate);
            let tone = |at: f64| (at * 100.0 * std::f64::consts::TAU).sin() as f32;
            let sound: Vec<_> = (0..rate).map(|at| [tone(f64::from(at) / f64::from(rate)); 2]).collect();
            // In uneven pieces.
            let out: Vec<_> = sound.chunks(777).flat_map(|part| stretch.add(part)).collect();
            assert!(out.len().abs_diff(48_000) <= 7, "{rate}: {}", out.len());
            for (at, [left, right]) in out.iter().enumerate().skip(10) {
                // It is one frame of the slower sound late.
                let late = if rate == 48_000 { 0.0 } else { 1.0 / f64::from(rate) };
                let wanted = tone(at as f64 / RATE - late);
                assert!((left - wanted).abs() < 0.01 && left == right, "{rate}, {at}");
            }
        }
    }
}
