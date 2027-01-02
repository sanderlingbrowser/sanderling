/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! This module contains implementations in script that are transferable as per
//! <https://html.spec.whatwg.org/multipage/#transferable-objects>. The implementations are here
//! instead of in script as they need to be passed through the Constellation.

use std::collections::VecDeque;

use malloc_size_of_derive::MallocSizeOf;
use serde::{Deserialize, Serialize};
use servo_base::id::MessagePortId;
use strum::EnumIter;
use webrender_api::ImageKey;

use crate::PortMessageTask;

#[derive(Debug, Deserialize, MallocSizeOf, Serialize)]
pub struct TransformStreamData {
    pub readable: (MessagePortId, MessagePortImpl),
    pub writable: (MessagePortId, MessagePortImpl),
}

/// All the DOM interfaces that can be transferred.
#[derive(Clone, Copy, Debug, EnumIter)]
pub enum Transferrable {
    /// The `ImageBitmap` interface.
    ImageBitmap,
    /// The `MessagePort` interface.
    MessagePort,
    /// The `OffscreenCanvas` interface.
    OffscreenCanvas,
    /// The `ReadableStream` interface.
    ReadableStream,
    /// The `WritableStream` interface.
    WritableStream,
    /// The `TransformStream` interface.
    TransformStream,
}

#[derive(Debug, Deserialize, MallocSizeOf, Serialize)]
enum MessagePortState {
    /// <https://html.spec.whatwg.org/multipage/#detached>
    Detached,
    /// <https://html.spec.whatwg.org/multipage/#port-message-queue>
    /// The message-queue of this port is enabled,
    /// the boolean represents awaiting completion of a transfer.
    Enabled(bool),
    /// <https://html.spec.whatwg.org/multipage/#port-message-queue>
    /// The message-queue of this port is disabled,
    /// the boolean represents awaiting completion of a transfer.
    Disabled(bool),
}

/// Sanderling: what a port has to hand on next, of what waited for it to be enabled.
#[derive(Debug)]
pub enum NextWaiting {
    Message(PortMessageTask),
    /// All of them have been handed on. From now on messages are dispatched as they come.
    WasLast,
    Nothing,
}

#[derive(Debug, Deserialize, MallocSizeOf, Serialize)]
/// The data and logic backing the DOM managed MessagePort.
pub struct MessagePortImpl {
    /// The current state of the port.
    state: MessagePortState,

    /// <https://html.spec.whatwg.org/multipage/#entangle>
    entangled_port: Option<MessagePortId>,

    /// <https://html.spec.whatwg.org/multipage/#port-message-queue>
    #[serde(deserialize_with = "servo_base::nesting::read")]
    message_buffer: Option<VecDeque<PortMessageTask>>,

    /// Sanderling: how many of these the port had when it was transferred. They are older than what
    /// came while it was on its way.
    carried: usize,

    /// The UUID of this port.
    message_port_id: MessagePortId,
}

impl MessagePortImpl {
    /// Create a new messageport impl.
    pub fn new(port_id: MessagePortId) -> MessagePortImpl {
        MessagePortImpl {
            state: MessagePortState::Disabled(false),
            entangled_port: None,
            message_buffer: None,
            carried: 0,
            message_port_id: port_id,
        }
    }

    /// Get the Id.
    pub fn message_port_id(&self) -> &MessagePortId {
        &self.message_port_id
    }

    /// Sanderling: what the port has got and not yet handed on.
    pub(super) fn waiting_messages(&self) -> impl Iterator<Item = &PortMessageTask> {
        self.message_buffer.iter().flatten()
    }

    /// Maybe get the Id of the entangled port.
    pub fn entangled_port_id(&self) -> Option<MessagePortId> {
        self.entangled_port
    }

    /// <https://html.spec.whatwg.org/multipage/#disentangle>
    pub fn disentangle(&mut self) -> Option<MessagePortId> {
        self.entangled_port.take()
    }

    /// <https://html.spec.whatwg.org/multipage/#entangle>
    pub fn entangle(&mut self, other_id: MessagePortId) {
        self.entangled_port = Some(other_id);
    }

    /// Is this port enabled?
    pub fn enabled(&self) -> bool {
        matches!(self.state, MessagePortState::Enabled(_))
    }

    /// Mark this port as having been shipped.
    /// <https://html.spec.whatwg.org/multipage/#has-been-shipped>
    pub fn set_has_been_shipped(&mut self) {
        self.carried = self.message_buffer.as_ref().map_or(0, VecDeque::len);
        match self.state {
            MessagePortState::Detached => {
                panic!("Messageport set_has_been_shipped called in detached state")
            },
            MessagePortState::Enabled(_) => self.state = MessagePortState::Enabled(true),
            MessagePortState::Disabled(_) => self.state = MessagePortState::Disabled(true),
        }
    }

    /// Handle the completion of the transfer,
    /// this is data received from the constellation.
    pub fn complete_transfer(&mut self, tasks: VecDeque<PortMessageTask>) {
        match self.state {
            MessagePortState::Detached => return,
            MessagePortState::Enabled(_) => self.state = MessagePortState::Enabled(false),
            MessagePortState::Disabled(_) => self.state = MessagePortState::Disabled(false),
        }

        // Note: these are the tasks that were buffered while the transfer was ongoing,
        // hence they need to execute before the ones that arrived here since.
        // The global will call `start` if we are enabled,
        // which will add tasks on the event-loop to dispatch incoming messages.
        match self.message_buffer {
            Some(ref mut incoming_buffer) => {
                let carried = std::mem::take(&mut self.carried).min(incoming_buffer.len());
                let newer = incoming_buffer.split_off(carried);
                incoming_buffer.extend(tasks);
                incoming_buffer.extend(newer);
            },
            None => self.message_buffer = Some(tasks),
        }
    }

    /// A message was received from our entangled port,
    /// returns an optional task to be dispatched.
    pub fn handle_incoming(&mut self, task: PortMessageTask) -> Option<PortMessageTask> {
        let should_dispatch = match self.state {
            MessagePortState::Detached => return None,
            // Sanderling: what is still waiting goes first.
            MessagePortState::Enabled(in_transfer) => !in_transfer && self.message_buffer.is_none(),
            MessagePortState::Disabled(_) => false,
        };

        if should_dispatch {
            Some(task)
        } else {
            match self.message_buffer {
                Some(ref mut buffer) => {
                    buffer.push_back(task);
                },
                None => {
                    let mut queue = VecDeque::new();
                    queue.push_back(task);
                    self.message_buffer = Some(queue);
                },
            }
            None
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-messageport-start>
    ///
    /// Changed for Sanderling: returns whether there is something to hand on with `next_waiting`.
    /// That happens in tasks of its own, so that a script can first set its other handlers.
    pub fn start(&mut self) -> bool {
        if let MessagePortState::Disabled(in_transfer) = self.state {
            self.state = MessagePortState::Enabled(in_transfer);
        }
        matches!(self.state, MessagePortState::Enabled(false)) && self.message_buffer.is_some()
    }

    /// Sanderling: whether messages are still to be handed on, without the script doing anything.
    pub fn is_handing_on(&self) -> bool {
        self.enabled() && self.message_buffer.is_some()
    }

    /// Sanderling: takes the oldest of the messages that waited for the port to be enabled.
    pub fn next_waiting(&mut self) -> NextWaiting {
        if !matches!(self.state, MessagePortState::Enabled(false)) {
            return NextWaiting::Nothing;
        }
        let Some(waiting) = &mut self.message_buffer else {
            return NextWaiting::Nothing;
        };
        if let Some(task) = waiting.pop_front() {
            return NextWaiting::Message(task);
        }
        self.message_buffer = None;
        NextWaiting::WasLast
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-messageport-close>
    pub fn close(&mut self) {
        // Step 1
        self.state = MessagePortState::Detached;
    }
}

#[derive(Debug, Deserialize, MallocSizeOf, Serialize)]
/// A struct supporting the transfer of OffscreenCanvas, which loosely
/// corresponds to the dataHolder in
/// <https://html.spec.whatwg.org/multipage/#the-offscreencanvas-interface:offscreencanvas-16>
pub struct TransferableOffscreenCanvas {
    pub width: u64,
    pub height: u64,
    /// Added for Sanderling: what the placeholder canvas element shows, if there is one, and the proof
    /// with which WebGPU may draw there.
    pub placeholder_key: Option<(ImageKey, u64)>,
}

#[cfg(test)]
mod tests {
    use servo_base::id::{Index, PipelineNamespaceId};
    use servo_url::ImmutableOrigin;

    use super::*;
    use crate::StructuredSerializedData;

    fn message(number: u8) -> PortMessageTask {
        PortMessageTask {
            origin: ImmutableOrigin::new_opaque(),
            data: StructuredSerializedData {
                serialized: vec![number],
                ..Default::default()
            },
        }
    }

    #[test]
    fn a_port_keeps_the_order_of_its_messages() {
        let mut port = MessagePortImpl::new(MessagePortId {
            namespace_id: PipelineNamespaceId(7),
            index: Index::new(1).unwrap(),
        });
        assert!(port.handle_incoming(message(1)).is_none());
        port.set_has_been_shipped();
        assert!(port.handle_incoming(message(3)).is_none());
        assert!(!port.start());
        port.complete_transfer([message(2)].into());
        assert!(port.start());
        // Nothing overtakes what is still to be handed on.
        assert!(port.handle_incoming(message(4)).is_none());
        for number in 1..=4 {
            let NextWaiting::Message(task) = port.next_waiting() else {
                panic!("{number} is missing");
            };
            assert_eq!(task.data.serialized, [number]);
        }
        assert!(port.handle_incoming(message(5)).is_none());
        assert!(matches!(port.next_waiting(), NextWaiting::Message(_)));
        assert!(matches!(port.next_waiting(), NextWaiting::WasLast));
        assert!(matches!(port.next_waiting(), NextWaiting::Nothing));
        assert!(port.handle_incoming(message(6)).is_some());
        assert!(!port.start());
    }
}
