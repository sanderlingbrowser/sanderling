/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: a node whose sound a script of the page makes, in the page's own thread.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::audio_node::{
    AudioNodeEngine, AudioNodeType, BlockInfo, ChannelInfo, ChannelInterpretation,
};
use crate::block::{Block, Chunk, FRAMES_PER_BLOCK_USIZE};

/// The samples of each channel.
pub type Channels = Vec<Vec<f32>>;
type Ask = Box<dyn Fn(Channels, f64) + Send>;

/// How many pieces the page can be behind with. All that come in the meantime are left out.
const MOST_WAITING: usize = 4;
/// How many answers wait to be played.
const MOST_READY: usize = 2;

/// Between the page and the thread that makes the sound.
#[derive(Default)]
pub struct ScriptLink {
    /// Gets the sound that comes in, and when the answer to it will be heard.
    ask: Mutex<Option<Ask>>,
    waiting: AtomicUsize,
    ready: Mutex<VecDeque<Channels>>,
}

impl ScriptLink {
    pub fn set_page(&self, ask: Ask) {
        *self.ask.lock().unwrap_or_else(|error| error.into_inner()) = Some(ask);
    }

    /// The page must call this once for each piece that it gets.
    pub fn answer(&self, channels: Channels) {
        self.waiting.fetch_sub(1, Ordering::AcqRel);
        let mut ready = self.ready.lock().unwrap_or_else(|error| error.into_inner());
        ready.push_back(channels);
        if ready.len() > MOST_READY {
            ready.pop_front();
        }
    }
}

pub struct ScriptProcessorOptions {
    /// How many samples a piece has. A multiple of those in a block.
    pub size: usize,
    pub inputs: u8,
    pub outputs: u8,
    pub link: Arc<ScriptLink>,
}

#[derive(AudioNodeCommon)]
pub(crate) struct ScriptProcessorNode {
    channel_info: ChannelInfo,
    options: ScriptProcessorOptions,
    collected: Channels,
    playing: Channels,
    played: usize,
}

impl ScriptProcessorNode {
    pub fn new(options: ScriptProcessorOptions, channel_info: ChannelInfo) -> Self {
        Self {
            channel_info,
            collected: vec![Vec::with_capacity(options.size); options.inputs.into()],
            playing: Vec::new(),
            played: 0,
            options,
        }
    }

    fn collect(&mut self, block: Option<&mut Block>, info: &BlockInfo) {
        let Self { options, collected, .. } = self;
        let mut length = 0;
        match block {
            Some(block) if options.inputs > 0 && !block.is_silence() => {
                block.mix(options.inputs, ChannelInterpretation::Speakers);
                for (number, channel) in collected.iter_mut().enumerate() {
                    channel.extend_from_slice(block.data_chan(number as u8));
                    length = channel.len();
                }
            },
            _ => {
                for channel in collected.iter_mut() {
                    channel.resize(channel.len() + FRAMES_PER_BLOCK_USIZE, 0.);
                    length = channel.len();
                }
            },
        }
        // Without inputs, only the time counts.
        let blocks = (options.size / FRAMES_PER_BLOCK_USIZE) as u64;
        let is_full = if options.inputs > 0 {
            length >= options.size
        } else {
            (info.frame.0 / FRAMES_PER_BLOCK_USIZE as u64 + 1).is_multiple_of(blocks)
        };
        if !is_full {
            return;
        }
        let piece = collected.iter_mut().map(|channel| {
            std::mem::replace(channel, Vec::with_capacity(options.size))
        });
        let piece = piece.collect();
        let link = &options.link;
        let ask = link.ask.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(ask) = &*ask &&
            link.waiting.load(Ordering::Acquire) < MOST_WAITING
        {
            link.waiting.fetch_add(1, Ordering::AcqRel);
            let length = options.size as f64 / f64::from(info.sample_rate);
            ask(piece, info.time + length);
        }
    }

    fn play(&mut self) -> Block {
        if self.playing.is_empty() {
            let mut ready = (self.options.link.ready.lock()).unwrap_or_else(|error| error.into_inner());
            self.playing = ready.pop_front().unwrap_or_default();
            self.played = 0;
        }
        let range = self.played..self.played + FRAMES_PER_BLOCK_USIZE;
        let mut samples = Vec::with_capacity(self.playing.len() * FRAMES_PER_BLOCK_USIZE);
        for channel in &self.playing {
            let Some(part) = channel.get(range.clone()) else {
                // The page has given back less than it got.
                self.playing.clear();
                return Block::default();
            };
            samples.extend_from_slice(part);
        }
        self.played = range.end;
        if self.played >= self.options.size {
            self.playing.clear();
        }
        if samples.is_empty() {
            Block::default()
        } else {
            Block::for_vec(samples)
        }
    }
}

impl AudioNodeEngine for ScriptProcessorNode {
    fn node_type(&self) -> AudioNodeType {
        AudioNodeType::ScriptProcessorNode
    }

    fn process(&mut self, mut inputs: Chunk, info: &BlockInfo) -> Chunk {
        self.collect(inputs.blocks.first_mut(), info);
        Chunk::new(self.play())
    }
}
