/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: the commands of a pass, one after the other in a list of bytes. They are most of what
//! a page sends, and only a few bytes each, where a request takes several hundred.

use std::fmt;

use log::warn;
use serde::de::{DeserializeOwned, Error, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::id::{ComputePassEncoderId, RenderBundleEncoderId, RenderPassEncoderId};
use crate::{ComputePassEncoderCommand, RenderBundleEncoderCommand, RenderPassEncoderCommand};

/// What commands are for. This also says which ones there are.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Pass {
    Render(RenderPassEncoderId),
    Compute(ComputePassEncoderId),
    Bundle(RenderBundleEncoderId),
}

pub trait TakesCommands: Into<Pass> {
    type Command: Serialize + DeserializeOwned;
}

macro_rules! takes {
    ($($id:ident, $kind:ident, $command:ident;)*) => {
        $(
            impl From<$id> for Pass {
                fn from(id: $id) -> Self {
                    Self::$kind(id)
                }
            }

            impl TakesCommands for $id {
                type Command = $command;
            }
        )*
    };
}

takes! {
    RenderPassEncoderId, Render, RenderPassEncoderCommand;
    ComputePassEncoderId, Compute, ComputePassEncoderCommand;
    RenderBundleEncoderId, Bundle, RenderBundleEncoderCommand;
}

/// Commands for one pass, in the format that messages between processes have anyway.
#[derive(Default)]
pub struct Commands(Vec<u8>);

impl Commands {
    /// Returns how many bytes it takes.
    pub(crate) fn push(&mut self, command: &impl Serialize) -> usize {
        let before = self.0.len();
        // All but those with long texts or data fit in here.
        let mut few = [0; 128];
        if let Ok(bytes) = postcard::to_slice(command, &mut few) {
            self.0.extend_from_slice(bytes);
        } else {
            match postcard::to_stdvec(command) {
                Ok(bytes) => self.0.extend_from_slice(&bytes),
                Err(error) => warn!("Could not write a command for WebGPU: {error}"),
            }
        }
        self.0.len() - before
    }

    /// Reads them again, with the same checks as for other messages. False if something makes no sense. Nothing after that is read.
    #[must_use]
    pub fn for_each<Command: DeserializeOwned>(&self, mut work: impl FnMut(Command)) -> bool {
        let mut rest = &self.0[..];
        while !rest.is_empty() {
            match postcard::take_from_bytes(rest) {
                Ok((command, after)) if after.len() < rest.len() => {
                    work(command);
                    rest = after;
                },
                _ => {
                    warn!("Could not read a command for WebGPU");
                    return false;
                },
            }
        }
        true
    }
}

impl fmt::Debug for Commands {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Commands({} bytes)", self.0.len())
    }
}

impl Serialize for Commands {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(&self.0)
    }
}

impl<'de> Deserialize<'de> for Commands {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Bytes;

        impl Visitor<'_> for Bytes {
            type Value = Commands;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("commands")
            }

            fn visit_bytes<E: Error>(self, bytes: &[u8]) -> Result<Commands, E> {
                Ok(Commands(bytes.to_vec()))
            }
        }

        deserializer.deserialize_bytes(Bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::{BindGroupId, RenderPipelineId};
    use crate::{BindingCommand, DebugCommand, RenderCommand};

    /// What can be read, and whether that is all.
    fn all(commands: &Commands) -> (Vec<String>, bool) {
        let mut all = Vec::new();
        let is_whole =
            commands.for_each(|command: RenderPassEncoderCommand| all.push(format!("{command:?}")));
        (all, is_whole)
    }

    #[test]
    fn commands_arrive_as_they_were_sent() {
        let sent = [
            RenderPassEncoderCommand::RenderCommand(RenderCommand::SetPipeline(RenderPipelineId(
                u64::MAX,
            ))),
            RenderPassEncoderCommand::BindingCommand(BindingCommand::SetBindGroup {
                index: 3,
                bind_group: Some(BindGroupId(300)),
                dynamic_offsets: (0..100).map(|i| u32::MAX - i).collect(),
            }),
            RenderPassEncoderCommand::EndOcclusionQuery,
            RenderPassEncoderCommand::DebugCommand(DebugCommand::PushDebugGroup("é".repeat(5000))),
            RenderPassEncoderCommand::SetStencilReference(7),
        ];
        let mut commands = Commands::default();
        for command in &sent {
            commands.push(command);
        }
        let bytes = postcard::to_stdvec(&commands).unwrap();
        let there: Commands = postcard::from_bytes(&bytes).unwrap();
        let sent = sent.map(|command| format!("{command:?}"));
        assert_eq!(all(&there), (sent.to_vec(), true));
    }

    #[test]
    fn lists_that_are_cut_off_end_there() {
        let mut commands = Commands::default();
        commands.push(&RenderPassEncoderCommand::SetStencilReference(1));
        let first = commands.0.len();
        commands.push(&RenderPassEncoderCommand::BindingCommand(BindingCommand::SetImmediates {
            range_offset: 1000,
            data: vec![1; 300],
        }));
        for length in (first + 1..commands.0.len()).rev() {
            commands.0.truncate(length);
            let (read, is_whole) = all(&commands);
            assert!(read.len() == 1 && !is_whole, "{length}");
        }
        commands.0.truncate(first);
        assert!(all(&commands).1);
    }

    #[test]
    fn lengths_that_lie_take_no_memory() {
        let mut commands = Commands::default();
        commands.push(&RenderPassEncoderCommand::ExecuteBundles(Vec::new()));
        // The length is the last byte. Now it is as large as it can be.
        commands.0.pop();
        commands.0.extend([0xff; 9]);
        commands.0.push(1);
        commands.0.extend([1; 20]);
        assert_eq!(all(&commands), (Vec::new(), false));
    }

    #[test]
    fn random_bytes_do_no_harm() {
        let mut random = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = || {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            random
        };
        for _ in 0..50_000 {
            let length = next() % 64;
            // Small numbers are more often the beginning of something.
            let commands = Commands((0..length).map(|_| (next() >> (next() % 8)) as u8).collect());
            let mut count = 0;
            _ = commands.for_each(|_: RenderPassEncoderCommand| count += 1);
            _ = commands.for_each(|_: ComputePassEncoderCommand| count += 1);
            _ = commands.for_each(|_: RenderBundleEncoderCommand| count += 1);
            assert!(count <= 3 * length);
        }
    }
}
