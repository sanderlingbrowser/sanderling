//! Sound that comes as it is made, in uneven pieces, and goes out at an even pace: to a device, an
//! `AudioContext` or a recording. The two clocks are never the same, so what waits grows or shrinks
//! over the minutes. Playing one percent faster or slower brings it back, which nobody hears.

use std::f64::consts::PI;

use crate::stretch::Frame;

/// The rate of all sound of a [`crate::StreamTrack`].
pub const RATE: u32 = 48_000;

/// How many samples on each side go into a new one, at the lower of the two rates.
const REACH: usize = 16;
/// Between two samples there are this many places with their own weights. What is between those is
/// mixed.
const PLACES: usize = 128;

/// Changes the rate of sound that has no end, with a windowed sinc filter.
pub struct Resampler {
    step: f64,
    width: usize,
    /// For each place and the one after the last, as many as `width`.
    weights: Vec<f32>,
    input: Vec<Frame>,
    /// Where in `input` the samples for the next new one begin.
    at: f64,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        let (from, to) = (f64::from(from.max(1)), f64::from(to.max(1)));
        // Frequencies that the new rate cannot have are left out.
        let cutoff = (to / from).clamp(0.01, 1.0);
        let reach = (REACH as f64 / cutoff).ceil() as usize;
        let width = 2 * reach;
        let weight = |distance: f64| {
            let x = distance * cutoff;
            if x.abs() >= REACH as f64 {
                return 0.0;
            }
            let sinc = if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) };
            sinc * (0.5 + 0.5 * (PI * x / REACH as f64).cos())
        };
        let weights = (0..=PLACES)
            .flat_map(|place| {
                let part = place as f64 / PLACES as f64;
                let weights: Vec<f64> =
                    (0..width).map(|tap| weight(tap as f64 + 1.0 - reach as f64 - part)).collect();
                let sum: f64 = weights.iter().sum();
                weights.into_iter().map(move |weight| (weight / sum) as f32)
            })
            .collect();
        let mut new = Self { step: from / to, width, weights, input: Vec::new(), at: 0.0 };
        new.clear();
        new
    }

    pub fn clear(&mut self) {
        self.input.clear();
        self.input.resize(self.width / 2 - 1, [0.0; 2]);
        self.at = 0.0;
    }

    pub fn push(&mut self, frames: &[Frame]) {
        self.input.extend_from_slice(frames);
    }

    /// How many frames of the old rate are there to go on with.
    pub fn waiting(&self) -> usize {
        self.input.len().saturating_sub(self.at as usize + self.width - 1)
    }

    /// The next frame, with which it goes on this much faster than usual. None if some are missing.
    pub fn next(&mut self, speed: f64) -> Option<Frame> {
        let start = self.at as usize;
        let samples = self.input.get(start..start + self.width)?;
        let place = self.at.fract() * PLACES as f64;
        let (row, part) = (place as usize, place.fract() as f32);
        let weights = &self.weights[row * self.width..][..2 * self.width];
        let (these, next) = weights.split_at(self.width);
        let mut frame = [0.0; 2];
        for ((sample, this), next) in samples.iter().zip(these).zip(next) {
            let weight = this + (next - this) * part;
            frame[0] += sample[0] * weight;
            frame[1] += sample[1] * weight;
        }
        self.at += self.step * speed;
        if self.at >= 8192.0 {
            let gone = (self.at as usize).min(self.input.len());
            self.input.drain(..gone);
            self.at -= gone as f64;
        }
        Some(frame)
    }

    /// Leaves out so many frames, and fades from one place to the other.
    fn skip(&mut self, count: usize) {
        const FADE: usize = 240;
        let start = self.at as usize;
        let count = count.min(self.waiting().saturating_sub(FADE + self.width));
        for index in start..start + if count > 0 { FADE + self.width } else { 0 } {
            let new_part = ((index - start) as f32 / FADE as f32).min(1.0);
            let (old, new) = (self.input[index], self.input[index + count]);
            self.input[index + count] =
                [0, 1].map(|side| old[side] * (1.0 - new_part) + new[side] * new_part);
        }
        self.input.drain(start..start + count);
    }
}

const fn frames(milliseconds: usize) -> usize {
    RATE as usize * milliseconds / 1000
}

/// How much should wait, on average. It grows when it was too little.
const WANTED: usize = frames(40);
const MOST_WANTED: usize = frames(120);
const GROWTH: usize = frames(10);
/// How much more than wanted is played faster, and does not have to be left out.
const TOO_MUCH: usize = frames(120);
/// The most that speed changes.
const DRIFT: f64 = 0.01;
/// After so many seconds without a gap, it tries with less again.
const CALM: f64 = 20.0;

/// Keeps a little of the sound of a track ready.
pub struct Jitter {
    sound: Resampler,
    /// Seconds that a new frame takes.
    frame: f64,
    wanted: usize,
    /// How much waits, on average.
    level: f64,
    /// Whether it waits until enough is there.
    filling: bool,
    ended: bool,
    calm: f64,
    /// From 0 to 1, so that it neither begins nor stops with a click.
    loudness: f32,
    last: Frame,
}

impl Jitter {
    /// Gives sound with this rate.
    pub fn new(rate: u32) -> Self {
        Self {
            sound: Resampler::new(RATE, rate),
            frame: 1.0 / f64::from(rate.max(1)),
            wanted: WANTED,
            level: 0.0,
            filling: true,
            ended: false,
            calm: 0.0,
            loudness: 0.0,
            last: [0.0; 2],
        }
    }

    pub fn push(&mut self, frames: &[Frame]) {
        // Nobody may have taken any for a long time.
        let frames = &frames[frames.len().saturating_sub(RATE as usize)..];
        self.sound.push(frames);
        let waiting = self.sound.waiting();
        if waiting > self.wanted + TOO_MUCH {
            self.sound.skip(waiting - self.wanted);
            self.level = self.wanted as f64;
        }
    }

    /// Nothing follows: what is there is played to the end.
    pub fn end(&mut self) {
        self.ended = true;
    }

    /// Adds the next frames to those in `out`. Without any it is silent.
    pub fn mix(&mut self, out: &mut [Frame]) {
        const FADE: f32 = 1.0 / 240.0;
        let waiting = self.sound.waiting();
        if self.filling && (waiting >= self.wanted || self.ended && waiting > 0) {
            self.filling = false;
            self.level = waiting as f64;
        }
        let time = out.len() as f64 * self.frame;
        self.level += (waiting as f64 - self.level) * time.min(1.0);
        let off = self.level / self.wanted as f64 - 1.0;
        // A little off is as it should be.
        let speed = 1.0 + (off.abs() - 0.1).max(0.0).copysign(off).clamp(-1.0, 1.0) * DRIFT;
        for frame in out {
            let next = if self.filling { None } else { self.sound.next(speed) };
            if let Some(next) = next {
                self.last = next;
                self.loudness = (self.loudness + FADE).min(1.0);
            } else {
                if !self.filling {
                    self.filling = true;
                    self.calm = 0.0;
                    if !self.ended {
                        self.wanted = (self.wanted + GROWTH).min(MOST_WANTED);
                    }
                }
                self.loudness = (self.loudness - FADE).max(0.0);
            }
            for (sum, value) in frame.iter_mut().zip(self.last) {
                *sum += value * self.loudness;
            }
        }
        self.calm += time;
        if self.calm > CALM {
            self.calm = 0.0;
            self.wanted = (self.wanted - GROWTH).max(WANTED);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, start: usize, count: usize) -> Vec<Frame> {
        (start..start + count)
            .map(|at| [(at as f64 * 2.0 * PI * 440.0 / f64::from(rate)).sin() as f32 * 0.5; 2])
            .collect()
    }

    #[test]
    fn other_rates() {
        for (from, to) in [(48_000, 48_000), (44_100, 48_000), (48_000, 44_100), (48_000, 16_000)] {
            let mut resampler = Resampler::new(from, to);
            let mut new = Vec::new();
            for piece in tone(from, 0, from as usize).chunks(441) {
                resampler.push(piece);
                while let Some(frame) = resampler.next(1.0) {
                    new.push(frame);
                }
            }
            assert!(new.len().abs_diff(to as usize) < 40, "{} of {to}", new.len());
            let off = (new.iter().zip(tone(to, 0, to as usize)).skip(100))
                .map(|(new, wanted)| (new[0] - wanted[0]).abs())
                .fold(0.0, f32::max);
            assert!(off < 0.002, "{from} to {to}: off by {off}");
        }
        // Nothing is left of what the new rate cannot have.
        let mut resampler = Resampler::new(48_000, 16_000);
        let high: Vec<Frame> = (0..48_000)
            .map(|at| [(f64::from(at) * 2.0 * PI * 11_000.0 / 48_000.0).sin() as f32; 2])
            .collect();
        resampler.push(&high);
        let loudest = std::iter::from_fn(|| resampler.next(1.0))
            .skip(100)
            .fold(0.0, |most: f32, frame| most.max(frame[0].abs()));
        assert!(loudest < 0.01, "{loudest}");
    }

    /// Takes 10 ms at a time while the source is this much faster, and returns what came out and
    /// how much waited each time.
    fn play(jitter: &mut Jitter, faster: f64, rounds: usize) -> (Vec<Frame>, Vec<usize>) {
        let (mut made, mut heard, mut waiting) = (0, Vec::new(), Vec::new());
        for round in 1..=rounds {
            let until = (round as f64 * 480.0 * faster) as usize;
            // Comes in pieces of uneven size.
            if round % 3 != 0 {
                jitter.push(&tone(RATE, made, until - made));
                made = until;
            }
            waiting.push(jitter.sound.waiting());
            let mut out = [[0.0; 2]; 480];
            jitter.mix(&mut out);
            heard.extend(out);
        }
        (heard, waiting)
    }

    #[test]
    fn follows_another_clock() {
        for faster in [0.997, 1.0, 1.003] {
            let mut jitter = Jitter::new(RATE);
            let (heard, waiting) = play(&mut jitter, faster, 6000);
            // Without help it would be 180 ms more or less after this minute.
            let end = &waiting[4000..];
            let average = end.iter().sum::<usize>() / end.len();
            assert!((frames(20)..frames(70)).contains(&average), "{faster}: {average} wait");
            // No clicks and no holes: a tone of this height moves by at most 0.03 a sample.
            let steps = heard.windows(2).skip(4800).map(|two| (two[1][0] - two[0][0]).abs());
            let largest = steps.fold(0.0, f32::max);
            assert!(largest < 0.035, "{faster}: {largest}");
            let loud = heard[4800..].chunks(480).all(|part| part.iter().any(|f| f[0] > 0.4));
            assert!(loud, "{faster}: silence");
        }
    }

    #[test]
    fn catches_up() {
        let mut jitter = Jitter::new(RATE);
        play(&mut jitter, 1.0, 100);
        // The computer slept, and then everything comes at once.
        jitter.push(&tone(RATE, 0, RATE as usize * 5));
        assert!(jitter.sound.waiting() <= jitter.wanted, "{}", jitter.sound.waiting());
        let mut out = vec![[0.0; 2]; 9600];
        jitter.mix(&mut out);
        let step = out.windows(2).map(|two| (two[1][0] - two[0][0]).abs()).fold(0.0, f32::max);
        assert!(step < 0.035, "{step}");
        assert_eq!(out.last(), Some(&[0.0; 2]), "it is empty then");
        assert!(jitter.wanted > WANTED);
        jitter.push(&tone(RATE, 0, 480));
        jitter.end();
        let mut out = [[0.0; 2]; 480];
        jitter.mix(&mut out);
        assert!(out.iter().any(|frame| frame[0] > 0.3), "the rest is played");
    }
}
