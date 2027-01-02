/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::ops::{Deref, DerefMut};

use malloc_size_of_derive::MallocSizeOf;
use net_traits::cookie_context::FramePlace;
use net_traits::service_workers::{WireRequest, WireResponse};
use net_traits::sites::Sites;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{GenericCallback, GenericSender};
use servo_base::id::PipelineId;
use servo_url::ImmutableOrigin;

#[derive(Clone, Debug, Deserialize, MallocSizeOf, Serialize)]
pub struct CacheStorageThreadHandle {
    sender: GenericSender<CacheStorageThreadMessage>,
}

impl CacheStorageThreadHandle {
    pub fn new(sender: GenericSender<CacheStorageThreadMessage>) -> Self {
        CacheStorageThreadHandle { sender }
    }
}

impl From<CacheStorageThreadHandle> for GenericSender<CacheStorageThreadMessage> {
    fn from(handle: CacheStorageThreadHandle) -> Self {
        handle.sender
    }
}

impl From<GenericSender<CacheStorageThreadMessage>> for CacheStorageThreadHandle {
    fn from(sender: GenericSender<CacheStorageThreadMessage>) -> Self {
        CacheStorageThreadHandle::new(sender)
    }
}

impl Deref for CacheStorageThreadHandle {
    type Target = GenericSender<CacheStorageThreadMessage>;

    fn deref(&self) -> &Self::Target {
        &self.sender
    }
}

impl DerefMut for CacheStorageThreadHandle {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.sender
    }
}

/// Sanderling: a cache that a page or worker has opened. The browser gives out these numbers, and
/// they mean something only together with the [`StorageKey`]. One that is deleted while a page has
/// it open goes on working for that page, as in other browsers.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, MallocSizeOf, PartialEq, Serialize)]
pub struct CacheId(pub u64);

/// <https://w3c.github.io/ServiceWorker/#dictdef-cachequeryoptions>
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct CacheQuery {
    pub ignore_search: bool,
    pub ignore_method: bool,
    pub ignore_vary: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum CacheOperation {
    /// `caches.has()`: [`CacheResult::Bool`].
    Has(String),
    /// `caches.open()`: [`CacheResult::Opened`].
    Open(String),
    /// `caches.delete()`: [`CacheResult::Bool`].
    DeleteCache(String),
    /// `caches.keys()`, in the order in which they were made: [`CacheResult::Names`].
    CacheNames,
    /// `caches.match()`, in the named cache or in the first one that has it:
    /// [`CacheResult::Responses`] with one or none.
    MatchAny(Option<String>, Box<WireRequest>, CacheQuery),
    /// `cache.match()`: [`CacheResult::Responses`] with one or none.
    Match(CacheId, Box<WireRequest>, CacheQuery),
    /// `cache.matchAll()`: [`CacheResult::Responses`].
    MatchAll(CacheId, Option<Box<WireRequest>>, CacheQuery),
    /// `cache.put()`, `add()` and `addAll()`, all or nothing: [`CacheResult::Done`].
    Put(CacheId, Vec<(WireRequest, WireResponse)>),
    /// `cache.delete()`: [`CacheResult::Bool`].
    Delete(CacheId, Box<WireRequest>, CacheQuery),
    /// `cache.keys()`: [`CacheResult::Requests`].
    Keys(CacheId, Option<Box<WireRequest>>, CacheQuery),
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum CacheError {
    /// `InvalidStateError`: two entries of `addAll()` are the same.
    Duplicate,
    /// `QuotaExceededError`.
    QuotaExceeded,
    /// Not allowed, or a file could not be read or written.
    Failed,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum CacheResult {
    Done,
    Bool(bool),
    Opened(CacheId),
    Names(Vec<String>),
    Responses(Vec<WireResponse>),
    Requests(Vec<WireRequest>),
}

/// The number is the one of the question.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CacheAnswer {
    pub number: u64,
    pub result: Result<CacheResult, CacheError>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum CacheStorageThreadMessage {
    Operation {
        /// The gateway checks both of these.
        origin: ImmutableOrigin,
        place: FramePlace,
        /// The page or service worker that asks. Answers that it may not read are held for it.
        client: PipelineId,
        number: u64,
        operation: CacheOperation,
        callback: GenericCallback<CacheAnswer>,
    },
    /// This page or service worker has ended, so it has no caches open any more. Those that were
    /// deleted and that nobody else has open go then. Only the browser itself sends this.
    ClientGone(PipelineId),
    /// Sanderling: forgets the caches of these sites, also those in frames, and those of other
    /// sites in frames of theirs. Their files are gone when the answer comes. It says whether that
    /// worked.
    Forget(GenericSender<bool>, Sites),
    Exit(GenericSender<()>),
}
