/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: which processes of pages have had a message port in their hands.
//!
//! The name of a port gives no right. A process gets one by making the port,
//! or with a message that holds the port. It does not lose it again when it gives the port away: what
//! was sent to the port in the meantime still reaches the process, and has to be sent on.

use rustc_hash::FxHashMap;
use servo_base::id::{MessagePortId, ScriptEventLoopId};
use servo_constellation_traits::service_workers::{FromServiceWorker, ServiceWorkerMessage};
use servo_constellation_traits::{
    PortMessageTask, ScriptToConstellationMessage, StructuredSerializedData,
};

#[derive(Default)]
pub(crate) struct PortHolders(FxHashMap<MessagePortId, Vec<ScriptEventLoopId>>);

impl PortHolders {
    /// From now on the process may use this port.
    pub(crate) fn add(&mut self, port: MessagePortId, process: ScriptEventLoopId) {
        let holders = self.0.entry(port).or_default();
        if !holders.contains(&process) {
            holders.push(process);
        }
    }

    /// The same for all ports in this message, which the process is about to get.
    pub(crate) fn give(&mut self, data: &StructuredSerializedData, process: ScriptEventLoopId) {
        for port in data.names_of_ports() {
            // Without an entry the port is closed.
            if self.0.contains_key(&port) {
                self.add(port, process);
            }
        }
    }

    /// The same for these messages to a port, which the process with this router is about to get, if
    /// it is not the browser's own.
    pub(crate) fn give_all<'a>(
        &mut self,
        tasks: impl IntoIterator<Item = &'a PortMessageTask>,
        owner: Option<&Option<ScriptEventLoopId>>,
    ) {
        if let Some(Some(process)) = owner {
            for task in tasks {
                self.give(&task.data, *process);
            }
        }
    }

    pub(crate) fn forget(&mut self, port: &MessagePortId) {
        self.0.remove(port);
    }

    pub(crate) fn remove_process(&mut self, process: ScriptEventLoopId) {
        // A port without any may still be on its way to another process.
        for holders in self.0.values_mut() {
            holders.retain(|holder| *holder != process);
        }
    }

    /// Whether the process has had this port, or nobody has, as it is closed.
    fn has(&self, port: &MessagePortId, process: ScriptEventLoopId) -> bool {
        (self.0.get(port)).is_none_or(|holders| holders.contains(&process))
    }

    fn has_all_of(&self, data: &StructuredSerializedData, process: ScriptEventLoopId) -> bool {
        data.names_of_ports().iter().all(|port| self.has(port, process))
    }

    /// Whether the process may send this. `peer` says to which port another one is tied.
    pub(crate) fn may_send(
        &self,
        process: ScriptEventLoopId,
        message: &ScriptToConstellationMessage,
        peer: impl Fn(&MessagePortId) -> Option<MessagePortId>,
    ) -> bool {
        let has = |port: &MessagePortId| self.has(port, process);
        let has_end = |port: &MessagePortId| has(port) || peer(port).is_some_and(|peer| has(&peer));
        match message {
            ScriptToConstellationMessage::CompleteMessagePortTransfer(_, ports) => {
                ports.iter().all(has)
            },
            ScriptToConstellationMessage::MessagePortTransferResult(_, succeeded, failed) => {
                succeeded.iter().all(has) &&
                    failed.iter().all(|(port, info)| {
                        let mut waiting = info.port_message_queue.iter();
                        has(port) && waiting.all(|task| self.has_all_of(&task.data, process))
                    })
            },
            ScriptToConstellationMessage::RerouteMessagePort(port, task) => {
                has_end(port) && self.has_all_of(&task.data, process)
            },
            ScriptToConstellationMessage::MessagePortShipped(port) => has(port),
            ScriptToConstellationMessage::EntanglePorts(port, other) => has(port) && has(other),
            ScriptToConstellationMessage::DisentanglePorts(port, other) => {
                has(port) && other.as_ref().is_none_or(has_end)
            },
            ScriptToConstellationMessage::PostMessage { data, .. } => self.has_all_of(data, process),
            // Ports cannot be in these.
            ScriptToConstellationMessage::ScheduleBroadcast(_, message) => {
                message.data.names_of_ports().is_empty()
            },
            ScriptToConstellationMessage::ServiceWorker(_, _, message) => match &**message {
                ServiceWorkerMessage::PostToWorker(_, data) |
                ServiceWorkerMessage::FromWorker(FromServiceWorker::PostToClient(_, data)) => {
                    self.has_all_of(data, process)
                },
                _ => true,
            },
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use servo_base::id::{Index, MessagePortRouterId, PipelineNamespaceId};
    use servo_constellation_traits::{
        MessagePortImpl, PortTransferInfo, ScriptToConstellationMessage as Message,
        TransformStreamData,
    };
    use servo_url::ImmutableOrigin;

    use super::*;

    fn port(number: u32) -> MessagePortId {
        MessagePortId {
            namespace_id: PipelineNamespaceId(7),
            index: Index::new(number).unwrap(),
        }
    }

    fn with_port(name: MessagePortId, port: MessagePortImpl) -> StructuredSerializedData {
        StructuredSerializedData {
            ports: Some([(name, port)].into_iter().collect()),
            ..Default::default()
        }
    }

    fn with(name: MessagePortId) -> StructuredSerializedData {
        with_port(name, MessagePortImpl::new(name))
    }

    fn task(data: StructuredSerializedData) -> PortMessageTask {
        PortMessageTask {
            origin: ImmutableOrigin::new_opaque(),
            data,
        }
    }

    #[test]
    fn a_process_gets_a_port_only_with_a_message() {
        let [own, other, third] = std::array::from_fn(|_| ScriptEventLoopId::new());
        let router = MessagePortRouterId {
            namespace_id: PipelineNamespaceId(8),
            index: Index::new(1).unwrap(),
        };
        let mut holders = PortHolders::default();
        // The first two are tied together.
        holders.add(port(1), own);
        holders.add(port(2), own);
        holders.add(port(3), third);
        let peer = |name: &MessagePortId| match name.index.0.get() {
            1 => Some(port(2)),
            2 => Some(port(1)),
            _ => None,
        };
        let returned = |name, data| {
            let info = PortTransferInfo {
                port_message_queue: VecDeque::from([task(data)]),
                disentangled: false,
            };
            Message::MessagePortTransferResult(None, vec![], [(name, info)].into_iter().collect())
        };
        let about_second = || {
            [
                Message::CompleteMessagePortTransfer(router, vec![port(2)]),
                Message::MessagePortTransferResult(Some(router), vec![port(2)], Default::default()),
                returned(port(2), Default::default()),
                Message::RerouteMessagePort(port(2), task(Default::default())),
                Message::MessagePortShipped(port(2)),
                Message::EntanglePorts(port(2), port(2)),
                Message::DisentanglePorts(port(2), None),
            ]
        };
        for message in about_second() {
            assert!(holders.may_send(own, &message, peer), "{message:?}");
            assert!(!holders.may_send(other, &message, peer), "{message:?}");
        }

        // It goes to the other process, in a message that waits in another port.
        let mut outer = MessagePortImpl::new(port(1));
        outer.set_has_been_shipped();
        assert!(outer.handle_incoming(task(with(port(2)))).is_none());
        holders.give(&with_port(port(1), outer), other);
        for message in about_second() {
            assert!(holders.may_send(own, &message, peer), "{message:?}");
            assert!(holders.may_send(other, &message, peer), "{message:?}");
            assert!(!holders.may_send(third, &message, peer), "{message:?}");
        }

        // What is not its own it cannot pass on either.
        let forged = [
            Message::RerouteMessagePort(port(2), task(with(port(3)))),
            returned(port(2), with(port(3))),
            Message::DisentanglePorts(port(2), Some(port(3))),
            Message::EntanglePorts(port(2), port(3)),
        ];
        for message in forged {
            assert!(!holders.may_send(own, &message, peer), "{message:?}");
        }
        // And the other end of its own it can send to.
        let mut holders = PortHolders::default();
        holders.add(port(1), own);
        holders.add(port(2), other);
        let to_peer = Message::RerouteMessagePort(port(2), task(Default::default()));
        assert!(holders.may_send(own, &to_peer, peer));
        assert!(!holders.may_send(third, &to_peer, peer));
    }

    #[test]
    fn closed_ports_and_ended_processes() {
        let [own, other] = std::array::from_fn(|_| ScriptEventLoopId::new());
        let mut holders = PortHolders::default();
        let shipped = Message::MessagePortShipped(port(1));
        holders.add(port(1), own);
        assert!(!holders.may_send(other, &shipped, |_| None));
        // Still not free for everyone.
        holders.remove_process(own);
        assert!(!holders.may_send(other, &shipped, |_| None));
        holders.forget(&port(1));
        assert!(holders.may_send(other, &shipped, |_| None));
        // Nobody gets a port in advance that is made later.
        holders.give(&with(port(1)), other);
        holders.add(port(1), own);
        assert!(!holders.may_send(other, &shipped, |_| None));
    }

    #[test]
    fn names_in_streams() {
        let stream = TransformStreamData {
            readable: (port(1), MessagePortImpl::new(port(2))),
            writable: (port(3), MessagePortImpl::new(port(3))),
        };
        let data = StructuredSerializedData {
            transform_streams: Some([(port(1), stream)].into_iter().collect()),
            ..Default::default()
        };
        assert_eq!(data.names_of_ports(), [port(1), port(2), port(3), port(3)]);
    }
}
