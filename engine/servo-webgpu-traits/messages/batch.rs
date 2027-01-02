/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: sends requests together. A page that draws a thousand things makes several thousand
//! requests for each frame, and a message to another process costs calls of the system on both sides.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};

use malloc_size_of::{MallocSizeOf, MallocSizeOfOps};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use servo_base::generic_channel::{GenericSender, SendResult};

use crate::id::DeviceId;
use crate::{Commands, TakesCommands, WebGPURequest};

/// How many requests wait at most. The other side can start with these while the page makes more.
const MOST_WAITING: usize = 256;
/// The same for the commands of passes, which are smaller.
const MOST_COMMANDS: usize = 2048;
/// How many bytes of uploads and commands wait at most. With the requests they nearly always fit into one message
/// of Windows, which needs shared memory for more than 64 KiB.
const MOST_BYTES: usize = 32 * 1024;
/// How many pieces of shared memory wait at most. A message on Linux and macOS takes 64.
const MOST_PIECES: usize = 32;
/// More bytes than these are in a piece of shared memory, see `GenericSharedMemory`.
const MOST_BYTES_IN_MESSAGE: usize = 4096;

#[derive(Default)]
struct Waiting {
    requests: Vec<WebGPURequest>,
    /// Of passes.
    commands: usize,
    bytes: usize,
    pieces: usize,
}

struct Shared {
    sender: GenericSender<Vec<WebGPURequest>>,
    waiting: Mutex<Waiting>,
}

/// The way to what does the work, with the requests that wait here. All copies in a process have the
/// same ones, so everything arrives in the order in which it was sent.
#[derive(Clone)]
pub struct Requests {
    shared: Arc<Shared>,
    number: u64,
}

/// Those of this process, by their numbers.
static KNOWN: LazyLock<Mutex<HashMap<u64, Weak<Shared>>>> = LazyLock::new(Default::default);
/// Whether anything may be waiting.
static IS_ANY_WAITING: AtomicBool = AtomicBool::new(false);
/// Counts in the browser, which makes all of them.
static NEXT_NUMBER: AtomicU64 = AtomicU64::new(1);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sends what waits. A thread calls this when it is done with a task, as the page can wait for what
/// follows from any request, such as an error.
pub fn send_waiting_requests() {
    if !IS_ANY_WAITING.load(Ordering::Relaxed) || !IS_ANY_WAITING.swap(false, Ordering::AcqRel) {
        return;
    }
    let known: Vec<_> = lock(&KNOWN).values().filter_map(Weak::upgrade).collect();
    for shared in known {
        let _ = shared.flush(&mut lock(&shared.waiting));
    }
}

impl Shared {
    fn keep_or_flush(&self, mut waiting: MutexGuard<'_, Waiting>, can_wait: bool) -> SendResult {
        if can_wait &&
            waiting.requests.len() < MOST_WAITING &&
            waiting.commands < MOST_COMMANDS &&
            waiting.bytes < MOST_BYTES &&
            waiting.pieces < MOST_PIECES
        {
            IS_ANY_WAITING.store(true, Ordering::Release);
            return Ok(());
        }
        self.flush(&mut waiting)
    }

    /// The lock is held meanwhile, so that nothing overtakes.
    fn flush(&self, waiting: &mut Waiting) -> SendResult {
        let Waiting { requests, .. } = std::mem::take(waiting);
        if requests.is_empty() { Ok(()) } else { self.sender.send(requests) }
    }
}

impl Requests {
    /// Whether both lead to the same process.
    pub fn is_same(&self, other: &Self) -> bool {
        self.number == other.number
    }

    /// For the browser.
    pub fn new(sender: GenericSender<Vec<WebGPURequest>>) -> Self {
        Self::known(sender, NEXT_NUMBER.fetch_add(1, Ordering::Relaxed))
    }

    fn known(sender: GenericSender<Vec<WebGPURequest>>, number: u64) -> Self {
        let mut known = lock(&KNOWN);
        if let Some(shared) = known.get(&number).and_then(Weak::upgrade) {
            return Self { shared, number };
        }
        known.retain(|_, shared| shared.strong_count() > 0);
        let shared = Arc::new(Shared { sender, waiting: Mutex::default() });
        known.insert(number, Arc::downgrade(&shared));
        Self { shared, number }
    }

    /// Sends the request, or keeps it until a later one or [`send_waiting_requests`].
    pub fn send(&self, request: WebGPURequest) -> SendResult {
        let mut waiting = lock(&self.shared.waiting);
        let upload = request.upload();
        if upload > MOST_BYTES_IN_MESSAGE {
            waiting.pieces += 1;
        } else {
            waiting.bytes += upload;
        }
        let can_wait = request.can_wait();
        waiting.requests.push(request);
        self.shared.keep_or_flush(waiting, can_wait)
    }

    /// The same for a command of a pass. Those that follow each other share a request.
    pub fn send_command<To: TakesCommands>(
        &self,
        to: To,
        device_id: DeviceId,
        command: &To::Command,
    ) -> SendResult {
        let to = to.into();
        let mut waiting = lock(&self.shared.waiting);
        let waiting_now = &mut *waiting;
        waiting_now.commands += 1;
        match waiting_now.requests.last_mut() {
            Some(WebGPURequest::PassCommands { pass, device_id: device, commands })
                if *pass == to && *device == device_id =>
            {
                waiting_now.bytes += commands.push(command);
            },
            _ => {
                let mut commands = Commands::default();
                waiting_now.bytes += commands.push(command);
                let request = WebGPURequest::PassCommands { pass: to, device_id, commands };
                waiting_now.requests.push(request);
            },
        }
        self.shared.keep_or_flush(waiting, true)
    }
}

impl WebGPURequest {
    /// Whether nobody notices if this comes a little later. Requests with a way to answer are not
    /// among these, and neither are those that give the graphics card something to do.
    fn can_wait(&self) -> bool {
        match self {
            Self::BufferMapAsync { .. } |
            Self::CreateShaderModule { .. } |
            Self::DestroyDevice(..) |
            Self::Exit |
            Self::GetImage { .. } |
            Self::PopErrorScope { .. } |
            Self::Present { .. } |
            Self::QueueOnSubmittedWorkDone { .. } |
            Self::RequestAdapter { .. } |
            Self::RequestDevice { .. } |
            Self::Submit { .. } => false,
            Self::CreateComputePipeline { async_sender, .. } => async_sender.is_none(),
            Self::CreateRenderPipeline { async_sender, .. } => async_sender.is_none(),
            _ => true,
        }
    }

    /// The bytes that come with it.
    pub fn upload(&self) -> usize {
        match self {
            Self::WriteBuffer { data, .. } | Self::WriteTexture { data, .. } => data.len(),
            Self::UnmapBuffer { buffer_update, .. } => match buffer_update {
                crate::BufferUpdate::Read(data) | crate::BufferUpdate::Write(data, _) => data.len(),
            },
            Self::CopyExternalImageToTexture { usable_source: Some(snapshot), .. } |
            Self::UpdatePlanarTexture { snapshot, .. } => snapshot.data().len(),
            _ => 0,
        }
    }
}

impl std::fmt::Debug for Requests {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Requests({})", self.number)
    }
}

impl MallocSizeOf for Requests {
    fn size_of(&self, _: &mut MallocSizeOfOps) -> usize {
        0
    }
}

impl Serialize for Requests {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // Whoever gets this may use it at once.
        let _ = self.shared.flush(&mut lock(&self.shared.waiting));
        (&self.shared.sender, self.number).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Requests {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (sender, number) = Deserialize::deserialize(deserializer)?;
        Ok(Self::known(sender, number))
    }
}

#[cfg(test)]
mod tests {
    use servo_base::generic_channel;

    use super::*;
    use crate::id::{BufferId, RenderPassEncoderId};
    use crate::{RenderPassEncoderCommand, messages::pass::Pass};

    /// Commands of passes, and requests between them, arrive in the order in which they were sent,
    /// however many there are.
    #[test]
    fn nothing_overtakes() {
        let (sender, receiver) = generic_channel::channel().unwrap();
        let requests = Requests::new(sender);
        let device = DeviceId(1);
        let mut sent = Vec::new();
        for number in 0..10_000 {
            let pass = RenderPassEncoderId(2 + u64::from(number / 300 % 2));
            let command = RenderPassEncoderCommand::SetStencilReference(number);
            requests.send_command(pass, device, &command).unwrap();
            sent.push((pass.0, number));
            if number % 1000 == 999 {
                requests.send(WebGPURequest::DestroyBuffer(BufferId(number.into()))).unwrap();
                sent.push((0, number));
            }
            if number % 4000 == 3999 {
                requests
                    .send(WebGPURequest::EndRenderPass { render_pass_id: pass, device_id: device })
                    .unwrap();
                sent.push((1, pass.0 as u32));
            }
        }
        send_waiting_requests();
        let (mut got, mut messages) = (Vec::new(), 0);
        while got.len() < sent.len() {
            messages += 1;
            for request in receiver.recv().unwrap() {
                match request {
                    WebGPURequest::PassCommands { pass: Pass::Render(pass), commands, .. } => {
                        assert!(commands.for_each(|command| match command {
                            RenderPassEncoderCommand::SetStencilReference(number) => {
                                got.push((pass.0, number));
                            },
                            other => panic!("{other:?}"),
                        }));
                    },
                    WebGPURequest::DestroyBuffer(buffer) => got.push((0, buffer.0 as u32)),
                    WebGPURequest::EndRenderPass { render_pass_id, .. } => {
                        got.push((1, render_pass_id.0 as u32));
                    },
                    other => panic!("{other:?}"),
                }
            }
        }
        assert_eq!(got, sent);
        assert!(messages < 10, "{messages}");
    }
}
