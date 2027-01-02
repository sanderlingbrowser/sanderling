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

use crate::WebGPURequest;

/// How many requests wait at most. The other side can start with these while the page makes more.
const MOST_WAITING: usize = 256;
/// How many bytes of uploads wait at most. With the requests they nearly always fit into one message
/// of Windows, which needs shared memory for more than 64 KiB.
const MOST_BYTES: usize = 32 * 1024;
/// How many pieces of shared memory wait at most. A message on Linux and macOS takes 64.
const MOST_PIECES: usize = 32;
/// More bytes than these are in a piece of shared memory, see `GenericSharedMemory`.
const MOST_BYTES_IN_MESSAGE: usize = 4096;

#[derive(Default)]
struct Waiting {
    requests: Vec<WebGPURequest>,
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
        if waiting.requests.capacity() == 0 && can_wait {
            waiting.requests.reserve_exact(MOST_WAITING);
        }
        waiting.requests.push(request);
        if can_wait &&
            waiting.requests.len() < MOST_WAITING &&
            waiting.bytes < MOST_BYTES &&
            waiting.pieces < MOST_PIECES
        {
            IS_ANY_WAITING.store(true, Ordering::Release);
            return Ok(());
        }
        self.shared.flush(&mut waiting)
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
