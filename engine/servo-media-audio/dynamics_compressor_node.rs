/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: the compressor, which Servo leaves out.

use std::f32::consts::FRAC_PI_2;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use malloc_size_of_derive::MallocSizeOf;

use crate::audio_node::{AudioNodeEngine, AudioNodeType, BlockInfo, ChannelInfo};
use crate::block::{Block, Chunk, FRAMES_PER_BLOCK_USIZE, Tick};
use crate::param::{Param, ParamType};

/// How far the sound is delayed, so that the gain falls before a loud part begins.
const LOOK_AHEAD: f32 = 0.006;
/// How long the level detector takes to forget a loud part.
const DETECTOR_RELEASE: f32 = 0.0025;
/// How much the gain recovers in the time that `release` gives.
const RELEASE_DECIBELS: f32 = 5.;

#[derive(Clone, Debug, MallocSizeOf)]
pub struct DynamicsCompressorNodeOptions {
    pub threshold: f32,
    pub knee: f32,
    pub ratio: f32,
    pub attack: f32,
    pub release: f32,
    /// The bits of the `f32` that `reduction` shows, in decibels.
    #[ignore_malloc_size_of = "Shared with the script thread"]
    pub reduction: Arc<AtomicU32>,
}

/// The curve from the level that comes in to the level that goes out.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Curve {
    threshold: f32,
    knee: f32,
    ratio: f32,
    linear_threshold: f32,
    linear_knee_end: f32,
    /// The level that goes out at the end of the knee, in decibels.
    knee_end_out: f32,
    /// How sharply the knee bends.
    k: f32,
    makeup: f32,
}

fn decibels(linear: f32) -> f32 {
    if linear > 0. {
        20. * linear.log10()
    } else {
        -1000.
    }
}

fn linear(decibels: f32) -> f32 {
    10_f32.powf(0.05 * decibels)
}

impl Curve {
    fn new(threshold: f32, knee: f32, ratio: f32) -> Curve {
        let mut curve = Curve {
            threshold,
            knee,
            ratio,
            linear_threshold: linear(threshold),
            linear_knee_end: linear(threshold + knee),
            knee_end_out: 0.,
            k: 5.,
            makeup: 1.,
        };
        // The knee has to end with the slope that follows it, 1 / ratio.
        let (mut low, mut high) = (0.1_f32, 10000_f32);
        for _ in 0..15 {
            curve.k = (low * high).sqrt();
            if curve.slope(curve.linear_knee_end) < 1. / ratio {
                high = curve.k;
            } else {
                low = curve.k;
            }
        }
        curve.knee_end_out = decibels(curve.knee_out(curve.linear_knee_end));
        // <https://webaudio.github.io/web-audio-api/#computing-the-makeup-gain>
        curve.makeup = (1. / curve.out(1.)).powf(0.6);
        curve
    }

    fn knee_out(&self, level: f32) -> f32 {
        if level < self.linear_threshold {
            level
        } else {
            self.linear_threshold +
                (1. - (-self.k * (level - self.linear_threshold)).exp()) / self.k
        }
    }

    /// The slope of the knee, in decibels out for each decibel in.
    fn slope(&self, level: f32) -> f32 {
        if level < self.linear_threshold {
            return 1.;
        }
        let step = 1.001;
        (decibels(self.knee_out(level * step)) - decibels(self.knee_out(level))) / decibels(step)
    }

    fn out(&self, level: f32) -> f32 {
        if level < self.linear_knee_end {
            self.knee_out(level)
        } else {
            linear(
                self.knee_end_out + (decibels(level) - self.threshold - self.knee) / self.ratio,
            )
        }
    }
}

/// <https://webaudio.github.io/web-audio-api/#DynamicsCompressorNode>
#[derive(AudioNodeCommon)]
pub(crate) struct DynamicsCompressorNode {
    channel_info: ChannelInfo,
    threshold: Param,
    knee: Param,
    ratio: Param,
    attack: Param,
    release: Param,
    reduction: Arc<AtomicU32>,
    curve: Curve,
    /// The sound that is still to come out, for each channel.
    delayed: Vec<Vec<f32>>,
    position: usize,
    /// How many blocks of silence have come in since the last sound.
    silent_blocks: usize,
    detector: f32,
    gain: f32,
}

impl DynamicsCompressorNode {
    pub fn new(options: DynamicsCompressorNodeOptions, channel_info: ChannelInfo) -> Self {
        Self {
            channel_info,
            threshold: Param::new_krate(options.threshold),
            knee: Param::new_krate(options.knee),
            ratio: Param::new_krate(options.ratio),
            attack: Param::new_krate(options.attack),
            release: Param::new_krate(options.release),
            reduction: options.reduction,
            curve: Curve::new(
                options.threshold.clamp(-100., 0.),
                options.knee.clamp(0., 40.),
                options.ratio.clamp(1., 20.),
            ),
            delayed: vec![],
            position: 0,
            silent_blocks: usize::MAX,
            detector: 1.,
            gain: 1.,
        }
    }

    fn update_parameters(&mut self, info: &BlockInfo) {
        for param in [
            &mut self.threshold,
            &mut self.knee,
            &mut self.ratio,
            &mut self.attack,
            &mut self.release,
        ] {
            param.update(info, Tick(0));
        }
        let (threshold, knee, ratio) = (
            self.threshold.value().clamp(-100., 0.),
            self.knee.value().clamp(0., 40.),
            self.ratio.value().clamp(1., 20.),
        );
        if (threshold, knee, ratio) != (self.curve.threshold, self.curve.knee, self.curve.ratio) {
            self.curve = Curve::new(threshold, knee, ratio);
        }
    }
}

impl AudioNodeEngine for DynamicsCompressorNode {
    fn node_type(&self) -> AudioNodeType {
        AudioNodeType::DynamicsCompressionNode
    }

    fn process(&mut self, mut inputs: Chunk, info: &BlockInfo) -> Chunk {
        debug_assert!(inputs.len() == 1);
        self.update_parameters(info);

        let rate = info.sample_rate;
        let delay = ((LOOK_AHEAD * rate) as usize).max(1);
        let block = &mut inputs.blocks[0];
        if block.is_silence() {
            // Once all sound has come out and the gain is back, nothing is left to do.
            let settled = delay.div_ceil(FRAMES_PER_BLOCK_USIZE);
            if self.silent_blocks >= settled && self.gain >= 0.999 && self.detector >= 0.999 {
                self.gain = 1.;
                self.detector = 1.;
                self.reduction.store(0_f32.to_bits(), Ordering::Relaxed);
                return inputs;
            }
            self.silent_blocks = self.silent_blocks.saturating_add(1);
            let channels = self.delayed.len().max(1) as u8;
            *block = Block::for_channels_explicit(channels);
        } else {
            self.silent_blocks = 0;
            block.explicit_repeat();
        }

        let channels = block.chan_count() as usize;
        if self.delayed.len() != channels || self.delayed[0].len() != delay {
            self.delayed.resize_with(channels, Vec::new);
            for delayed in &mut self.delayed {
                delayed.resize(delay, 0.);
            }
            self.position %= delay;
        }

        let attack_frames = self.attack.value().clamp(0.001, 1.) * rate;
        let release_frames = self.release.value().clamp(0.001, 1.) * rate;
        let release_rate = linear(RELEASE_DECIBELS / release_frames);
        let detector_frames = DETECTOR_RELEASE * rate;

        let data = block.data_mut();
        for frame in 0..FRAMES_PER_BLOCK_USIZE {
            let mut level = 0_f32;
            for channel in 0..channels {
                level = level.max(data[channel * FRAMES_PER_BLOCK_USIZE + frame].abs());
            }
            if !level.is_finite() {
                level = 0.;
            }

            // <https://webaudio.github.io/web-audio-api/#compute-the-detector-average>
            let attenuation = if level <= 0.0001 {
                1.
            } else {
                self.curve.out(level) / level
            };
            let detector_rate = if attenuation > self.detector {
                let decibels_per_frame = (-decibels(attenuation)).max(2.) / detector_frames;
                linear(decibels_per_frame) - 1.
            } else {
                1.
            };
            self.detector = (self.detector + (attenuation - self.detector) * detector_rate).min(1.);

            // <https://webaudio.github.io/web-audio-api/#compute-the-compressor-gain>
            // The gain is bent by a sine below, so aim at what gives the wanted gain after that.
            let target = self.detector.clamp(0., 1.).asin() / FRAC_PI_2;
            if self.gain < target {
                self.gain = (self.gain * release_rate).max(0.0001).min(target);
            } else {
                let distance = decibels(self.gain / target.max(0.0001)).max(0.5);
                let attack_rate = 1. - (0.25 / distance).powf(1. / attack_frames);
                self.gain += (target - self.gain) * attack_rate;
            }
            let gain = (FRAC_PI_2 * self.gain).sin() * self.curve.makeup;

            for (channel, delayed) in self.delayed.iter_mut().enumerate() {
                let sample = &mut data[channel * FRAMES_PER_BLOCK_USIZE + frame];
                *sample = std::mem::replace(&mut delayed[self.position], *sample) * gain;
            }
            self.position = (self.position + 1) % delay;
        }

        let reduction = decibels((FRAC_PI_2 * self.gain).sin()).min(0.);
        self.reduction.store(reduction.to_bits(), Ordering::Relaxed);
        inputs
    }

    fn get_param(&mut self, id: ParamType) -> &mut Param {
        match id {
            ParamType::Threshold => &mut self.threshold,
            ParamType::Knee => &mut self.knee,
            ParamType::Ratio => &mut self.ratio,
            ParamType::Attack => &mut self.attack,
            ParamType::Release => &mut self.release,
            _ => panic!("Unknown param {:?} for DynamicsCompressorNode", id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The level that comes out of the default compressor after a second of a steady tone.
    fn settle(level: f32) -> (f32, f32) {
        let reduction = Arc::new(AtomicU32::new(0));
        let mut node = DynamicsCompressorNode::new(
            DynamicsCompressorNodeOptions {
                threshold: -24.,
                knee: 30.,
                ratio: 12.,
                attack: 0.003,
                release: 0.25,
                reduction: reduction.clone(),
            },
            ChannelInfo::default(),
        );
        let mut peak = 0_f32;
        for number in 0..375_u64 {
            let samples = (0..FRAMES_PER_BLOCK_USIZE)
                .map(|frame| {
                    let time = (number as usize * FRAMES_PER_BLOCK_USIZE + frame) as f32 / 48000.;
                    level * (time * 440. * 4. * FRAC_PI_2).sin()
                })
                .collect();
            let info = BlockInfo {
                sample_rate: 48000.,
                frame: Tick(number * 128),
                time: 0.,
            };
            let mut out = node.process(Chunk::new(Block::for_vec(samples)), &info);
            if number > 300 {
                peak = out.blocks[0]
                    .data_mut()
                    .iter()
                    .fold(peak, |peak, sample| peak.max(sample.abs()));
            }
        }
        (peak, f32::from_bits(reduction.load(Ordering::Relaxed)))
    }

    /// The levels are what Chromium's compressor gives for the same tones.
    #[test]
    fn levels_are_as_in_chromium() {
        for (level, expected) in [(0.01, 0.01524), (0.1, 0.15061), (0.3, 0.38825), (1., 0.76757)] {
            let (peak, _) = settle(level);
            assert!(
                (peak / expected - 1.).abs() < 0.01,
                "{level} gives {peak}, not {expected}"
            );
        }
    }

    #[test]
    fn reduction_shows_how_much_loud_sound_is_reduced() {
        assert!(settle(0.01).1 > -0.1);
        assert!(settle(1.).1 < -5.);
    }

    #[test]
    fn the_curve_never_falls() {
        for (threshold, knee, ratio) in [(-24., 30., 12.), (-9., 6., 8.), (-50., 0., 20.), (0., 0., 1.)] {
            let curve = Curve::new(threshold, knee, ratio);
            let mut last = 0.;
            for step in 1..200 {
                let out = curve.out(step as f32 / 100.);
                assert!(out >= last && out.is_finite(), "{curve:?} at {step}: {out} after {last}");
                last = out;
            }
        }
    }
}
