//! Sound from microphones: even blocks, and echo, noise and loudness where the system does
//! nothing about them.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use sonora::config::{
    AdaptiveDigital, EchoCanceller, GainController2, HighPassFilter, MaxProcessingRate,
    NoiseSuppression, Pipeline,
};
use sonora::{AudioProcessing, Config, StreamConfig};

use crate::now;

/// All sound here has this many frames a second.
pub const RATE: u32 = 48_000;
/// Frames in 10 ms.
pub const BLOCK: usize = RATE as usize / 100;

/// What is done to sound before it arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Effects {
    pub echo_cancellation: bool,
    pub noise_suppression: bool,
    pub auto_gain: bool,
}

impl Default for Effects {
    fn default() -> Self {
        Self {
            echo_cancellation: true,
            noise_suppression: true,
            auto_gain: true,
        }
    }
}

impl Effects {
    pub(crate) const NONE: Self = Self {
        echo_cancellation: false,
        noise_suppression: false,
        auto_gain: false,
    };
}

/// 10 ms at 48 kHz.
#[derive(Clone, Debug, PartialEq)]
pub struct Sound {
    /// One or two.
    pub channels: u16,
    /// From -1 to 1, 480 times as many as there are channels, which take turns.
    pub data: Vec<f32>,
    /// About when it began, on the clock of [`crate::now`].
    pub time: Duration,
}

/// Cuts what a device gives into blocks and passes them on.
pub struct Blocks {
    channels: u16,
    waiting: Vec<f32>,
    /// When the next block begins.
    next: Option<Duration>,
    cleaner: Option<Cleaner>,
    on_sound: Box<dyn FnMut(Sound) + Send>,
}

impl Blocks {
    /// `left` is what the system does not do, but has to be done.
    pub fn new(channels: u16, left: Effects, on_sound: Box<dyn FnMut(Sound) + Send>) -> Self {
        Self {
            channels,
            waiting: Vec::new(),
            next: None,
            cleaner: (left != Effects::NONE).then(|| Cleaner::new(channels, left)),
            on_sound,
        }
    }

    /// Takes sound that has just come.
    pub fn push(&mut self, data: &[f32]) {
        self.push_at(data, now());
    }

    fn push_at(&mut self, data: &[f32], now: Duration) {
        self.waiting.extend_from_slice(data);
        let length = BLOCK * usize::from(self.channels);
        let duration =
            |samples: usize| Duration::from_millis(10).mul_f64(samples as f64 / length as f64);
        // Devices come unevenly, but sound is even.
        let begin = now.saturating_sub(duration(self.waiting.len()));
        let mut next = match self.next {
            Some(next) if next.abs_diff(begin) < Duration::from_millis(60) => next,
            _ => begin,
        };
        let whole = self.waiting.len() / length * length;
        for data in self.waiting[..whole].chunks_exact(length) {
            let mut data: Vec<f32> = data
                .iter()
                .map(|value| {
                    if value.is_finite() {
                        value.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    }
                })
                .collect();
            if let Some(cleaner) = &mut self.cleaner {
                cleaner.clean(&mut data, next);
            }
            (self.on_sound)(Sound {
                channels: self.channels,
                data,
                time: next,
            });
            next += Duration::from_millis(10);
        }
        self.waiting.drain(..whole);
        self.next = Some(next);
    }
}

/// How far before a sound can come back as an echo it is shown to the canceller. It finds out
/// the rest by itself, but not if the echo is there first.
const AHEAD: u64 = RATE as u64 / 50;

struct Cleaner {
    processing: AudioProcessing,
    channels: usize,
    /// Which place of what is played comes next, if there is echo to take out.
    heard: Option<u64>,
}

impl Cleaner {
    fn new(channels: u16, effects: Effects) -> Self {
        let config = Config {
            pipeline: Pipeline {
                maximum_internal_processing_rate: MaxProcessingRate::Rate48kHz,
                ..Default::default()
            },
            high_pass_filter: Some(HighPassFilter::default()),
            echo_canceller: effects.echo_cancellation.then(EchoCanceller::default),
            noise_suppression: effects.noise_suppression.then(NoiseSuppression::default),
            gain_controller2: effects.auto_gain.then(|| GainController2 {
                adaptive_digital: Some(AdaptiveDigital::default()),
                ..Default::default()
            }),
            ..Default::default()
        };
        if effects.echo_cancellation {
            LISTENERS.fetch_add(1, Ordering::Relaxed);
        }
        Self {
            processing: AudioProcessing::builder()
                .config(config)
                .capture_config(StreamConfig::new(RATE, channels))
                .render_config(StreamConfig::new(RATE, 2))
                .build(),
            channels: channels.into(),
            heard: effects.echo_cancellation.then_some(0),
        }
    }

    fn clean(&mut self, data: &mut [f32], time: Duration) {
        if let Some(heard) = &mut self.heard {
            let wanted = place(time) + AHEAD;
            // Without gaps, unless sound was lost or came too late.
            if heard.abs_diff(wanted) > u64::from(RATE) / 10 {
                *heard = wanted;
            }
            let (mut left, mut right) = ([0.0; BLOCK], [0.0; BLOCK]);
            PLAYED.lock().unwrap().read(*heard, &mut left, &mut right);
            *heard += BLOCK as u64;
            let (mut a, mut b) = ([0.0; BLOCK], [0.0; BLOCK]);
            let result = self
                .processing
                .process_render_f32(&[&left, &right], &mut [&mut a, &mut b]);
            debug_assert!(result.is_ok());
            // Only a first guess.
            let _ = self.processing.set_stream_delay_ms(40);
        }
        let mut before = vec![[0.0; BLOCK]; self.channels];
        for (at, frame) in data.chunks_exact(self.channels).enumerate() {
            for (channel, value) in before.iter_mut().zip(frame) {
                channel[at] = *value;
            }
        }
        let mut after = before.clone();
        let from: Vec<&[f32]> = before.iter().map(|channel| &channel[..]).collect();
        let mut to: Vec<&mut [f32]> = after.iter_mut().map(|channel| &mut channel[..]).collect();
        if self.processing.process_capture_f32(&from, &mut to).is_err() {
            return;
        }
        for (at, frame) in data.chunks_exact_mut(self.channels).enumerate() {
            for (channel, value) in after.iter().zip(frame) {
                *value = channel[at].clamp(-1.0, 1.0);
            }
        }
    }
}

impl Drop for Cleaner {
    fn drop(&mut self) {
        if self.heard.is_some() && LISTENERS.fetch_sub(1, Ordering::Relaxed) == 1 {
            PLAYED.lock().unwrap().frames = VecDeque::new();
        }
    }
}

/// How many microphones want to know what is played.
static LISTENERS: AtomicUsize = AtomicUsize::new(0);
static PLAYED: Mutex<Heard> = Mutex::new(Heard {
    first: 0,
    frames: VecDeque::new(),
});

fn place(time: Duration) -> u64 {
    (time.as_secs_f64() * f64::from(RATE)) as u64
}

/// All sound that is played, added up, by when it is heard.
struct Heard {
    /// The place of the first frame.
    first: u64,
    frames: VecDeque<[f32; 2]>,
}

impl Heard {
    /// Sound is played this long ahead at most, and forgotten after as long.
    const LONGEST: u64 = RATE as u64;

    fn add(&mut self, frames: &[[f32; 2]], start: u64, now: u64) {
        let oldest = now.saturating_sub(Self::LONGEST);
        if self.frames.is_empty() {
            self.first = oldest;
        }
        let old = oldest.saturating_sub(self.first);
        self.frames.drain(..(old as usize).min(self.frames.len()));
        self.first += old;
        for (at, frame) in frames.iter().enumerate() {
            let place = start + at as u64;
            if place < self.first || place > now + Self::LONGEST {
                continue;
            }
            let at = (place - self.first) as usize;
            if at >= self.frames.len() {
                self.frames.resize(at + 1, [0.0; 2]);
            }
            for (sum, value) in self.frames[at].iter_mut().zip(frame) {
                if value.is_finite() {
                    *sum = (*sum + value.clamp(-1.0, 1.0)).clamp(-1.0, 1.0);
                }
            }
        }
    }

    fn read(&self, start: u64, left: &mut [f32], right: &mut [f32]) {
        for (at, (left, right)) in left.iter_mut().zip(right).enumerate() {
            let frame = (start + at as u64)
                .checked_sub(self.first)
                .and_then(|at| self.frames.get(at as usize));
            [*left, *right] = frame.copied().unwrap_or_default();
        }
    }
}

/// Tells microphones what the browser plays, so that they can take it out again. Each output has
/// one of these. It costs next to nothing while no microphone wants to know, which is also so
/// where the system takes the echo out.
#[derive(Debug, Default)]
pub struct Played {
    /// Where the next frame belongs.
    next: Option<u64>,
}

impl Played {
    pub fn new() -> Self {
        Self::default()
    }

    /// `frames` have 48 kHz and are given to the system just now. The first of them is heard after
    /// `delay`, as `Output::delay` says before writing them.
    pub fn add(&mut self, frames: &[[f32; 2]], delay: Duration) {
        if LISTENERS.load(Ordering::Relaxed) == 0 {
            self.next = None;
            return;
        }
        let now = now();
        let start = place(now + delay);
        // The delay is only known roughly, and without gaps the echo is found better.
        let start = match self.next {
            Some(next) if next.abs_diff(start) < u64::from(RATE) / 25 => next,
            _ => start,
        };
        PLAYED.lock().unwrap().add(frames, start, place(now));
        self.next = Some(start + frames.len() as u64);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn collect(channels: u16, left: Effects) -> (Blocks, Arc<Mutex<Vec<Sound>>>) {
        let sounds = Arc::new(Mutex::new(Vec::new()));
        let other = sounds.clone();
        let blocks = Blocks::new(
            channels,
            left,
            Box::new(move |sound| other.lock().unwrap().push(sound)),
        );
        (blocks, sounds)
    }

    #[test]
    fn blocks() {
        let (mut blocks, sounds) = collect(2, Effects::NONE);
        let data: Vec<f32> = (0..4 * 960).map(|at| at as f32 / 4000.0).collect();
        let mut now = Duration::from_secs(5);
        for (at, part) in data.chunks(700).enumerate() {
            now += Duration::from_secs_f64(part.len() as f64 / 96_000.0);
            blocks.push_at(part, now + Duration::from_millis(at as u64 % 3 * 4));
        }
        let sounds = sounds.lock().unwrap();
        assert_eq!(sounds.len(), 4);
        for (at, sound) in sounds.iter().enumerate() {
            assert_eq!(sound.data, data[at * 960..][..960]);
            let wanted = Duration::from_millis(5000 + at as u64 * 10);
            assert_eq!(sound.time.as_millis(), wanted.as_millis());
        }
    }

    #[test]
    fn strange_numbers() {
        let (mut blocks, sounds) = collect(1, Effects::default());
        blocks.push(&[f32::NAN, f32::INFINITY, 1e30, -5.0].repeat(1000));
        let sounds = sounds.lock().unwrap();
        assert_eq!(sounds.len(), 8);
        for sound in sounds.iter() {
            assert!(sound.data.iter().all(|value| value.abs() <= 1.0));
        }
    }

    #[test]
    fn heard_adds_up() {
        let mut heard = Heard {
            first: 0,
            frames: VecDeque::new(),
        };
        let now = 1_000_000;
        heard.add(&[[0.25, 0.5]; 10], now + 5, now);
        heard.add(&[[0.25, -0.5]; 10], now + 10, now);
        // Far too late and far too early.
        heard.add(&[[1.0; 2]; 10], 5, now);
        heard.add(&[[1.0; 2]; 10], now * 3, now);
        let (mut left, mut right) = ([0.0; 20], [0.0; 20]);
        heard.read(now, &mut left, &mut right);
        let wanted: Vec<f32> = (0..20)
            .map(|at| match at {
                5..10 | 15..20 => 0.25,
                10..15 => 0.5,
                _ => 0.0,
            })
            .collect();
        assert_eq!(left[..], wanted);
        assert_eq!((right[7], right[12], right[17]), (0.5, 0.0, -0.5));
        heard.add(&[[1.0; 2]; 1], now * 2, now * 2);
        assert!(heard.frames.len() <= Heard::LONGEST as usize + 1);
        heard.read(now, &mut left, &mut right);
        assert_eq!(left, [0.0; 20]);
    }

    fn loudness(sounds: &[Sound]) -> f32 {
        let values = sounds.iter().flat_map(|sound| &sound.data);
        let count = values.clone().count() as f32;
        (values.map(|value| value * value).sum::<f32>() / count).sqrt()
    }

    /// Like speech in that it comes and goes and has all pitches, and always the same.
    fn noise(seed: u32, count: usize) -> Vec<f32> {
        let (mut state, mut smooth) = (seed, 0.0);
        (0..count)
            .map(|at| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let value = (state >> 16) as f32 / 32_768.0 - 1.0;
                smooth += (value - smooth) * 0.3;
                let loud = (at as f32 / 48_000.0 * 9.0).sin().max(0.0);
                smooth * loud * 0.6
            })
            .collect()
    }

    /// What a speaker plays comes back 60 ms later. A canceller has to take it out, and leave what
    /// somebody says.
    #[test]
    fn echo() {
        const SECONDS: usize = 8;
        let count = SECONDS * RATE as usize;
        let far = noise(1, count);
        let near = noise(99, count);
        let effects = Effects {
            echo_cancellation: true,
            ..Effects::NONE
        };
        let (mut blocks, sounds) = collect(1, effects);
        // Other tests do not use this clock's times.
        let begin = Duration::from_secs(100_000);
        for block in 0..count / BLOCK {
            let time = begin + Duration::from_millis(10) * block as u32;
            let at = block * BLOCK;
            // Played 200 ms ahead, as the browser does.
            let ahead = at + RATE as usize / 5;
            if let Some(frames) = far.get(ahead..ahead + BLOCK) {
                let frames: Vec<_> = frames.iter().map(|value| [*value; 2]).collect();
                let start = place(begin) + ahead as u64;
                PLAYED.lock().unwrap().add(&frames, start, place(time));
            }
            let heard: Vec<f32> = (at..at + BLOCK)
                .map(|at| {
                    let echo = at.checked_sub(2880).map_or(0.0, |at| far[at] * 0.5);
                    // Only in the last seconds somebody speaks here.
                    let speech = if at >= 6 * RATE as usize {
                        near[at]
                    } else {
                        0.0
                    };
                    echo + speech
                })
                .collect();
            blocks.push_at(&heard, time + Duration::from_millis(10));
        }
        let sounds = sounds.lock().unwrap();
        let echo_before =
            0.5 * (far.iter().map(|value| value * value).sum::<f32>() / count as f32).sqrt();
        let echo_after = loudness(&sounds[400..590]);
        let speech = loudness(&sounds[610..]);
        println!("echo {echo_before} became {echo_after}, speech {speech}");
        assert!(echo_after < echo_before / 20.0);
        assert!(speech > echo_before / 2.0);
    }
}
