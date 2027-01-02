/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: takes requests from the page as they come, so that its script does not have to wait
//! while the thread with the card works on earlier ones. The system keeps only a few hundred KiB.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

use log::{error, warn};
use servo_base::generic_channel::{GenericReceiver, ReceiveError};
use webgpu_traits::WebGPURequest;

type Batch = Vec<WebGPURequest>;

/// A page that is further ahead than this has to wait.
const MOST_BATCHES: usize = 128;
/// The same for the bytes of uploads. A larger one comes alone.
const MOST_BYTES: usize = 64 * 1024 * 1024;

#[derive(Default)]
struct Queue {
    batches: VecDeque<(Batch, usize)>,
    bytes: usize,
    /// Nothing comes any more, or nobody wants it.
    has_ended: bool,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    changed: Condvar,
}

pub(crate) struct Inbox(Arc<Shared>);

impl Shared {
    fn wait(&self, until: impl Fn(&Queue) -> bool) -> MutexGuard<'_, Queue> {
        let queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        let waited = self.changed.wait_while(queue, |queue| !queue.has_ended && !until(queue));
        waited.unwrap_or_else(PoisonError::into_inner)
    }

    fn end(&self) {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner).has_ended = true;
        self.changed.notify_all();
    }

    fn fill(&self, receiver: GenericReceiver<Batch>) {
        loop {
            let batch = match receiver.recv() {
                Ok(batch) => batch,
                Err(ReceiveError::Disconnected) => return,
                Err(error) => {
                    warn!("Could not read a message for WebGPU: {error:?}");
                    continue;
                },
            };
            let bytes: usize = batch.iter().map(WebGPURequest::upload).sum();
            let mut queue = self.wait(|queue| {
                queue.batches.is_empty() ||
                    queue.batches.len() < MOST_BATCHES && queue.bytes + bytes <= MOST_BYTES
            });
            if queue.has_ended {
                return;
            }
            queue.batches.push_back((batch, bytes));
            queue.bytes += bytes;
            drop(queue);
            self.changed.notify_all();
        }
    }
}

impl Inbox {
    pub(crate) fn new(receiver: GenericReceiver<Batch>) -> Self {
        let shared = Arc::new(Shared::default());
        let there = shared.clone();
        let fill = move || {
            there.fill(receiver);
            there.end();
        };
        let thread = thread::Builder::new().name("WebGPUInbox".to_owned()).spawn(fill);
        if let Err(error) = thread {
            error!("WebGPU: no thread for requests: {error}");
            shared.end();
        }
        Self(shared)
    }

    /// Waits for the next requests. None when there are no more.
    pub(crate) fn next(&self) -> Option<Batch> {
        let mut queue = self.0.wait(|queue| !queue.batches.is_empty());
        let (batch, bytes) = queue.batches.pop_front()?;
        queue.bytes -= bytes;
        drop(queue);
        self.0.changed.notify_all();
        Some(batch)
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        self.0.end();
    }
}
