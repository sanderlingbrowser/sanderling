//! Changes the rate of sound with a windowed sinc filter.

use std::f64::consts::PI;

use crate::web_audio::Frame;

/// How many samples on each side go into a new one.
const REACH: usize = 16;

/// How each new sample is made of the old ones.
struct Filters {
    /// After so many new samples, so many old ones are used up.
    phases: usize,
    step: usize,
    /// How many old samples go into a new one. Half of them, and one, lie before it.
    width: usize,
    /// `width` weights for each phase.
    weights: Vec<f32>,
}

impl Filters {
    /// Neither rate can be 0.
    fn new(from: u32, to: u32) -> Self {
        let divisor = {
            let (mut a, mut b) = (from, to);
            while b != 0 {
                (a, b) = (b, a % b);
            }
            a
        };
        let (step, phases) = ((from / divisor) as usize, (to / divisor) as usize);
        // Frequencies that the new rate cannot have are left out.
        let cutoff = (f64::from(to) / f64::from(from)).min(1.0);
        let reach = (REACH as f64 / cutoff).ceil() as usize;
        let weight = |distance: f64| {
            let x = distance * cutoff;
            if x.abs() >= REACH as f64 {
                return 0.0;
            }
            let sinc = if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) };
            let window = 0.5 + 0.5 * (PI * x / REACH as f64).cos();
            sinc * window * cutoff
        };
        let width = 2 * reach;
        let weights = (0..phases)
            .flat_map(|phase| {
                let part = phase as f64 / phases as f64;
                let weights: Vec<f64> =
                    (0..width).map(|tap| weight(tap as f64 + 1.0 - reach as f64 - part)).collect();
                let sum: f64 = weights.iter().sum();
                weights.into_iter().map(move |weight| (weight / sum) as f32)
            })
            .collect();
        Self { phases, step, width, weights }
    }

    fn of_phase(&self, phase: usize) -> &[f32] {
        &self.weights[phase * self.width..][..self.width]
    }
}

/// For a whole sound.
pub(crate) fn resample(samples: Vec<f32>, from: u32, to: u32) -> Vec<f32> {
    if from == to || to == 0 || from == 0 {
        return samples;
    }
    let filters = Filters::new(from, to);
    let reach = filters.width / 2;
    let count = (samples.len() as u64 * u64::from(to)).div_ceil(u64::from(from)) as usize;
    let mut padded = vec![0.0; reach - 1];
    padded.extend_from_slice(&samples);
    padded.resize(padded.len() + reach + 1, 0.0);
    (0..count)
        .map(|number| {
            let position = number * filters.step;
            let (at, phase) = (position / filters.phases, position % filters.phases);
            let weights = filters.of_phase(phase);
            padded[at..].iter().zip(weights).map(|(sample, weight)| sample * weight).sum()
        })
        .collect()
}

/// For sound that comes bit by bit.
pub(crate) struct Resampler {
    /// None if there is nothing to change.
    filters: Option<Filters>,
    /// Old frames that are still needed.
    kept: Vec<Frame>,
    phase: usize,
}

impl Resampler {
    /// Neither rate can be 0.
    pub(crate) fn new(from: u32, to: u32) -> Self {
        let filters = (from != to).then(|| Filters::new(from, to));
        let before = filters.as_ref().map_or(0, |filters| filters.width / 2 - 1);
        Self { filters, kept: vec![[0.0; 2]; before], phase: 0 }
    }

    pub(crate) fn push(&mut self, frames: &[Frame], out: &mut impl Extend<Frame>) {
        let Some(filters) = &self.filters else {
            return out.extend(frames.iter().copied());
        };
        self.kept.extend_from_slice(frames);
        let mut at = 0;
        while let Some(old) = self.kept.get(at..at + filters.width) {
            let mut new = [0.0; 2];
            for (frame, weight) in old.iter().zip(filters.of_phase(self.phase)) {
                new[0] += frame[0] * weight;
                new[1] += frame[1] * weight;
            }
            out.extend([new]);
            self.phase += filters.step;
            at += self.phase / filters.phases;
            self.phase %= filters.phases;
        }
        self.kept.drain(..at.min(self.kept.len()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn tone(rate: u32, count: usize) -> Vec<f32> {
        (0..count)
            .map(|at| (at as f64 * 2.0 * PI * 440.0 / f64::from(rate)).sin() as f32 * 0.5)
            .collect()
    }

    #[test]
    fn other_rates() {
        for (from, to) in [(44100, 48000), (48000, 44100), (8000, 48000), (48000, 16000)] {
            let new = resample(tone(from, from as usize), from, to);
            assert_eq!(new.len(), to as usize);
            let wanted = tone(to, to as usize);
            let inside = 500..new.len() - 500;
            let most = new[inside.clone()]
                .iter()
                .zip(&wanted[inside])
                .map(|(new, wanted)| (new - wanted).abs())
                .fold(0.0, f32::max);
            assert!(most < 0.002, "{from} to {to}: off by {most}");
        }
    }

    #[test]
    fn bit_by_bit_is_the_same() {
        for (from, to) in [(44100, 48000), (96000, 48000), (48000, 48000)] {
            let old = tone(from, from as usize / 4);
            let whole = resample(old.clone(), from, to);
            let frames: Vec<Frame> = old.iter().map(|sample| [*sample, -sample]).collect();
            let mut resampler = Resampler::new(from, to);
            let mut new = Vec::new();
            for (number, part) in frames.chunks(331).enumerate() {
                let (first, second) = part.split_at(number % part.len());
                resampler.push(first, &mut new);
                resampler.push(second, &mut new);
            }
            assert!(new.len() <= whole.len() && new.len() + 64 > whole.len(), "{}", new.len());
            for (new, whole) in new.iter().zip(&whole) {
                assert!((new[0] - whole).abs() < 1e-5 && new[0] == -new[1]);
            }
        }
    }
}
