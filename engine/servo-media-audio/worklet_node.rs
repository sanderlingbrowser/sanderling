/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: a node whose sound a script makes in a thread of its own, block by block, while
//! the thread for sound waits for it.

use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, sync_channel};
use std::time::Duration;

use crate::audio_node::{AudioNodeEngine, AudioNodeType, BlockInfo, ChannelInfo};
use crate::block::{Block, Chunk, FRAMES_PER_BLOCK, FRAMES_PER_BLOCK_USIZE, Tick};
use crate::param::{Param, ParamRate, ParamType};

/// What the script gets for a block of 128 samples.
pub struct WorkletBlock {
    /// For each input the samples of its channels, none if nothing is connected.
    pub inputs: Vec<Vec<Vec<f32>>>,
    /// For each output how many channels it has.
    pub outputs: Vec<u8>,
    /// For each parameter one value, or one for each sample.
    pub parameters: Vec<Vec<f32>>,
    pub frame: u64,
}

pub struct WorkletAnswer {
    /// For each output the samples of its channels, one after the other. An empty one is silent.
    pub outputs: Vec<Vec<f32>>,
    /// Whether the script wants to be asked without inputs too.
    pub goes_on: bool,
    /// The script has thrown, and is not asked again.
    pub has_failed: bool,
}

/// Gives a block to the script, which answers once.
pub type AskWorklet = Box<dyn Fn(WorkletBlock, SyncSender<WorkletAnswer>) + Send>;

pub struct WorkletParameter {
    pub value: f32,
    pub rate: ParamRate,
}

pub struct WorkletOptions {
    pub inputs: u32,
    /// `None`: one output with as many channels as the only input has.
    pub outputs: Option<Vec<u8>>,
    pub parameters: Vec<WorkletParameter>,
    /// How long to wait for an answer. Until it comes the node is silent.
    pub patience: Duration,
    pub ask: AskWorklet,
}

#[derive(AudioNodeCommon)]
pub(crate) struct WorkletNode {
    channel_info: ChannelInfo,
    options: WorkletOptions,
    parameters: Vec<Param>,
    connected: Vec<bool>,
    goes_on: bool,
    has_failed: bool,
    /// The script has not answered in time. Nothing else is asked until it does.
    late: Option<Receiver<WorkletAnswer>>,
}

impl WorkletNode {
    pub fn new(options: WorkletOptions, channel_info: ChannelInfo) -> Self {
        let parameters = options.parameters.iter().map(|parameter| match parameter.rate {
            ParamRate::ARate => Param::new(parameter.value),
            ParamRate::KRate => Param::new_krate(parameter.value),
        });
        Self {
            channel_info,
            parameters: parameters.collect(),
            connected: vec![false; options.inputs as usize],
            goes_on: true,
            has_failed: false,
            late: None,
            options,
        }
    }

    fn is_still_late(&mut self) -> bool {
        let Some(late) = &self.late else {
            return false;
        };
        match late.try_recv() {
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => self.has_failed = true,
            Ok(answer) => self.note(&answer),
        }
        self.late = None;
        false
    }

    fn note(&mut self, answer: &WorkletAnswer) {
        self.goes_on = answer.goes_on;
        self.has_failed |= answer.has_failed;
    }

    fn ask(&mut self, block: WorkletBlock) -> Option<WorkletAnswer> {
        let (sender, receiver) = sync_channel(1);
        (self.options.ask)(block, sender);
        match receiver.recv_timeout(self.options.patience) {
            Ok(answer) => {
                self.note(&answer);
                Some(answer)
            },
            Err(RecvTimeoutError::Timeout) => {
                self.late = Some(receiver);
                None
            },
            // The thread has ended.
            Err(RecvTimeoutError::Disconnected) => {
                self.has_failed = true;
                None
            },
        }
    }
}

/// The values of a parameter in this block: only one if they are all the same.
fn values_of(parameter: &mut Param, info: &BlockInfo) -> Vec<f32> {
    let mut values = Vec::with_capacity(FRAMES_PER_BLOCK_USIZE);
    for tick in 0..FRAMES_PER_BLOCK.0 {
        parameter.update(info, Tick(tick));
        values.push(parameter.value());
    }
    if values.iter().all(|value| *value == values[0]) {
        values.truncate(1);
    }
    values
}

impl AudioNodeEngine for WorkletNode {
    fn node_type(&self) -> AudioNodeType {
        AudioNodeType::AudioWorkletNode
    }

    fn input_count(&self) -> u32 {
        self.options.inputs
    }

    fn output_count(&self) -> u32 {
        self.options.outputs.as_ref().map_or(1, |outputs| outputs.len() as u32)
    }

    fn set_input_connected(&mut self, input: usize, is_connected: bool) {
        self.connected[input] = is_connected;
    }

    fn get_param(&mut self, id: ParamType) -> &mut Param {
        match id {
            ParamType::Worklet(number) => &mut self.parameters[number as usize],
            _ => panic!("Unknown param {id:?} for AudioWorkletNode"),
        }
    }

    fn process(&mut self, inputs: Chunk, info: &BlockInfo) -> Chunk {
        let mut chunk = Chunk::default();
        chunk.blocks.resize(self.output_count() as usize, Block::default());
        let parameters = self.parameters.iter_mut();
        let parameters = parameters.map(|parameter| values_of(parameter, info)).collect();
        if self.is_still_late() ||
            self.has_failed ||
            !(self.goes_on || self.connected.contains(&true))
        {
            return chunk;
        }
        let inputs: Vec<Vec<Vec<f32>>> = inputs
            .blocks
            .iter()
            .zip(&self.connected)
            .map(|(block, is_connected)| {
                let count = if *is_connected { block.chan_count() } else { 0 };
                (0..count).map(|channel| block.data_chan(channel).to_vec()).collect()
            })
            .collect();
        let counts = self.options.outputs.clone().unwrap_or_else(|| {
            vec![inputs.first().map_or(1, |input| input.len().max(1) as u8)]
        });
        let block = WorkletBlock {
            inputs,
            outputs: counts.clone(),
            parameters,
            frame: info.frame.0,
        };
        let Some(answer) = self.ask(block) else {
            return chunk;
        };
        for ((block, samples), count) in chunk.blocks.iter_mut().zip(answer.outputs).zip(counts) {
            if samples.len() == usize::from(count) * FRAMES_PER_BLOCK_USIZE {
                *block = Block::for_vec(samples);
            }
        }
        chunk
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(ask: AskWorklet) -> WorkletNode {
        let options = WorkletOptions {
            inputs: 1,
            outputs: None,
            parameters: vec![WorkletParameter { value: 0.5, rate: ParamRate::ARate }],
            patience: Duration::from_millis(50),
            ask,
        };
        WorkletNode::new(options, ChannelInfo::default())
    }

    fn input() -> Chunk {
        Chunk::new(Block::for_vec(vec![0.25; 2 * FRAMES_PER_BLOCK_USIZE]))
    }

    const INFO: BlockInfo = BlockInfo { sample_rate: 48000., frame: Tick(0), time: 0. };

    #[test]
    fn a_script_gets_the_sound_and_gives_it_back() {
        let mut node = node(Box::new(|block, answer| {
            assert_eq!(block.parameters, [[0.5]]);
            let outputs = vec![block.inputs[0].concat().iter().map(|one| one * 2.).collect()];
            let _ = answer.send(WorkletAnswer { outputs, goes_on: false, has_failed: false });
        }));
        node.set_input_connected(0, true);
        let out = node.process(input(), &INFO);
        assert_eq!(out.blocks[0].chan_count(), 2);
        assert_eq!(out.blocks[0].data_chan(1)[127], 0.5);
        // Without inputs it has said that it need not be asked.
        node.set_input_connected(0, false);
        assert!(node.process(input(), &INFO).blocks[0].is_silence());
    }

    #[test]
    fn a_late_script_is_silent_until_it_answers() {
        let (kept, late) = std::sync::mpsc::channel();
        let mut node = node(Box::new(move |_, answer| kept.send(answer).unwrap()));
        assert!(node.process(input(), &INFO).blocks[0].is_silence());
        let first = late.recv().unwrap();
        assert!(node.process(input(), &INFO).blocks[0].is_silence());
        assert!(late.try_recv().is_err(), "asked again before the answer");
        let answer = WorkletAnswer { outputs: Vec::new(), goes_on: true, has_failed: false };
        first.send(answer).unwrap();
        node.process(input(), &INFO);
        drop(late.recv().unwrap());
    }
}
