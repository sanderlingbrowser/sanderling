/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: the caches of the Cache API. Servo only knew their names, and only in memory.
//!
//! One thread takes the messages and hands them to a thread for each [`StorageKey`], so that a site
//! with much to store keeps no other waiting. [`file`] has the tables.

mod file;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use log::{error, warn};
use net_traits::response::ResponseBody;
use net_traits::service_workers::{
    HeldId, MOST_LARGE_IN_MESSAGE, StorageKey, WireBody, WireBytes, WireHeaders, WireRequest,
    WireResponse, held, hold,
};
use net_traits::sites::Sites;
use servo_base::generic_channel::{self, GenericCallback, GenericReceiver};
use servo_base::id::PipelineId;
use storage_traits::cache_storage::{
    CacheAnswer, CacheError, CacheId, CacheOperation, CacheQuery, CacheResult,
    CacheStorageThreadHandle, CacheStorageThreadMessage,
};
use storage_traits::client_storage::{
    ClientStorageThreadHandle, StorageIdentifier, StorageProxyMap, StorageType,
};

use crate::cache_storage::file::{CacheFile, Entry, Found, NewBody, NewEntry};
use crate::shared::StoreError;

/// How often to look whether the bodies have arrived that an answer is stored with.
const LOOK_AGAIN: Duration = Duration::from_millis(30);
/// How long to wait for a file to be closed before saying that it could not be deleted.
const LONGEST_END: Duration = Duration::from_secs(10);
/// How long not to try to open a file again that could not be opened.
const TRY_AGAIN: Duration = Duration::from_secs(10);
/// The most that one answer can carry, and the largest body that is stored. The bodies are in the memory of two processes then.
const MOST_IN_ANSWER: u64 = 512 << 20;

/// See [`SiteThread::most_given`].
const FIRST_MOST_GIVEN: usize = 1_000;
/// The quota of what is only in memory, as in private windows.
const MOST_IN_MEMORY: u64 = 1 << 30;

/// Smaller ones are for tests.
#[derive(Clone, Copy)]
struct Limits {
    /// How much a site can store, in bytes.
    quota: u64,
    /// How long to wait for a body of which nothing more arrives.
    patience: Duration,
}

/// The quota is this large because of the padding of answers that pages may not read: a site may have
/// two thousand pictures from another one.
const LIMITS: Limits = Limits {
    quota: 4 << 30,
    patience: Duration::from_secs(60),
};

pub trait CacheStorageThreadFactory {
    /// `client_storage` keeps the list of files, and decides whether there are any.
    fn new(client_storage: ClientStorageThreadHandle) -> Self;
}

impl CacheStorageThreadFactory for CacheStorageThreadHandle {
    fn new(client_storage: ClientStorageThreadHandle) -> CacheStorageThreadHandle {
        start(client_storage, LIMITS)
    }
}

fn start(client_storage: ClientStorageThreadHandle, limits: Limits) -> CacheStorageThreadHandle {
    let (sender, receiver) = generic_channel::channel().unwrap();
    thread::Builder::new()
        .name("CacheStorageThread".to_owned())
        .spawn(move || {
            CacheStorageThread {
                receiver,
                client_storage,
                limits,
                sites: HashMap::new(),
                ending: HashMap::new(),
            }
            .start()
        })
        .expect("Thread spawning failed");
    CacheStorageThreadHandle::new(sender)
}

enum Work {
    Operation {
        client: PipelineId,
        number: u64,
        operation: CacheOperation,
        callback: GenericCallback<CacheAnswer>,
    },
    ClientGone(PipelineId),
    /// Nobody needs the thread any more.
    End,
}

/// The thread of a site.
struct Site {
    sender: Sender<Work>,
    /// Who has asked it for something. Once all of them have ended, it does too.
    clients: HashSet<PipelineId>,
    ending: Ending,
}

struct Ending {
    /// Whether to leave out the operations that are still waiting.
    is_urgent: Arc<AtomicBool>,
    /// Gets an error once the thread has let go of the file.
    has_ended: Receiver<()>,
}

struct CacheStorageThread {
    receiver: GenericReceiver<CacheStorageThreadMessage>,
    client_storage: ClientStorageThreadHandle,
    limits: Limits,
    sites: HashMap<StorageKey, Site>,
    /// Threads that are about to end, but may still have the file.
    ending: HashMap<StorageKey, Ending>,
}

impl CacheStorageThread {
    fn start(mut self) {
        while let Ok(message) = self.receiver.recv() {
            match message {
                CacheStorageThreadMessage::Operation {
                    origin,
                    place,
                    client,
                    number,
                    operation,
                    callback,
                } => {
                    let work = Work::Operation {
                        client,
                        number,
                        operation,
                        callback,
                    };
                    let left = match StorageKey::new(&origin, &place) {
                        Some(key) => self.pass_on(key, client, work),
                        None => Some(work),
                    };
                    if let Some(Work::Operation { callback, .. }) = left {
                        answer(&callback, number, Err(CacheError::Failed));
                    }
                },
                CacheStorageThreadMessage::ClientGone(client) => self.client_gone(client),
                CacheStorageThreadMessage::Forget(sender, sites) => {
                    let has_ended = self.end(|key| is_of(key, &sites));
                    let is_deleted = self.client_storage.forget_caches(sites).recv();
                    let _ = sender.send(has_ended && is_deleted.unwrap_or(false));
                },
                CacheStorageThreadMessage::Exit(sender) => {
                    if !self.end(|_| true) {
                        warn!("Some caches were not closed in time");
                    }
                    let _ = sender.send(());
                    break;
                },
            }
        }
    }

    /// Returns the work if nobody could be found to do it.
    fn pass_on(&mut self, key: StorageKey, client: PipelineId, work: Work) -> Option<Work> {
        let mut work = work;
        if let Some(site) = self.sites.get_mut(&key) {
            site.clients.insert(client);
            match site.sender.send(work) {
                Ok(()) => return None,
                // This happens only if the thread has crashed. Another one may do better.
                Err(error) => work = error.0,
            }
            self.sites.remove(&key);
        }
        let mut site = self.spawn(&key)?;
        site.clients.insert(client);
        let left = site.sender.send(work).err().map(|error| error.0);
        self.sites.insert(key, site);
        left
    }

    fn spawn(&mut self, key: &StorageKey) -> Option<Site> {
        let before = self.ending.remove(key);
        let (sender, receiver) = mpsc::channel();
        let (end_sender, has_ended) = mpsc::channel();
        let is_urgent = Arc::new(AtomicBool::new(false));
        let mut thread = SiteThread {
            key: key.clone(),
            client_storage: self.client_storage.clone(),
            limits: self.limits,
            is_urgent: is_urgent.clone(),
            file: None,
            failed: None,
            opened: HashMap::new(),
            waiting: Vec::new(),
            given: HashMap::new(),
            most_given: FIRST_MOST_GIVEN,
        };
        let spawned = thread::Builder::new()
            .name("CachesOfSite".to_owned())
            .spawn(move || {
                // Whoever was here before may still have the file, and would delete from it what is
                // open now.
                if let Some(before) = before {
                    let _ = before.has_ended.recv();
                }
                thread.start(receiver);
                drop(thread);
                drop(end_sender);
            });
        if let Err(error) = spawned {
            error!("Could not start a thread for caches: {error}");
            return None;
        }
        Some(Site {
            sender,
            clients: HashSet::new(),
            ending: Ending {
                is_urgent,
                has_ended,
            },
        })
    }

    fn client_gone(&mut self, client: PipelineId) {
        self.ending
            .retain(|_, ending| ending.has_ended.try_recv() == Err(mpsc::TryRecvError::Empty));
        let is_left = |_: &StorageKey, site: &mut Site| {
            site.clients.remove(&client) && site.clients.is_empty()
        };
        for (_, site) in self.sites.iter().filter(|(_, site)| site.clients.contains(&client)) {
            let _ = site.sender.send(Work::ClientGone(client));
        }
        for (key, site) in self.sites.extract_if(is_left) {
            let _ = site.sender.send(Work::End);
            self.ending.insert(key, site.ending);
        }
    }

    /// Ends these threads, and waits until they have closed their files. Returns whether they have.
    fn end(&mut self, is_meant: impl Fn(&StorageKey) -> bool) -> bool {
        let sites = self.sites.extract_if(|key, _| is_meant(key));
        let mut ending: Vec<_> = sites.map(|(_, site)| {
            site.ending.is_urgent.store(true, Ordering::Release);
            let _ = site.sender.send(Work::End);
            site.ending
        }).collect();
        for (_, before) in self.ending.extract_if(|key, _| is_meant(key)) {
            before.is_urgent.store(true, Ordering::Release);
            ending.push(before);
        }
        let started = Instant::now();
        ending.iter().fold(true, |all, ending| {
            let left = LONGEST_END.saturating_sub(started.elapsed());
            let result = ending.has_ended.recv_timeout(left);
            all && result != Err(RecvTimeoutError::Timeout)
        })
    }
}

/// See `are_caches_of` in `client_storage.rs`, which does the same for the files.
fn is_of(key: &StorageKey, sites: &Sites) -> bool {
    let is_in_tab_of = |site: &String| {
        matches!(sites, Sites::All | Sites::Named(_)) && sites.contain(site)
    };
    sites.contain(&key.origin.ascii_serialization()) ||
        key.tab_site.as_ref().is_some_and(is_in_tab_of)
}

fn answer(
    callback: &GenericCallback<CacheAnswer>,
    number: u64,
    result: Result<CacheResult, CacheError>,
) {
    if callback.send(CacheAnswer { number, result }).is_err() {
        // The page has gone.
        warn!("Could not answer a question about a cache");
    }
}

/// A sum for a page that asks how much it has stored, see [`file::random_padding`]. It is beside the
/// file, because the file may not be open then.
const PADDING_FILE: &str = "padding";

pub(crate) fn padding_in(folder: &Path) -> u64 {
    std::fs::read_to_string(folder.join(PADDING_FILE))
        .ok()
        .and_then(|padding| padding.trim().parse().ok())
        .unwrap_or(0)
}

/// Entries whose bodies are still on their way from the network.
struct WaitingPut {
    number: u64,
    callback: GenericCallback<CacheAnswer>,
    cache: CacheId,
    entries: Vec<NewEntry>,
    /// How many bytes there were when something last arrived, and when that was.
    progress: (usize, Instant),
}

struct SiteThread {
    key: StorageKey,
    client_storage: ClientStorageThreadHandle,
    limits: Limits,
    is_urgent: Arc<AtomicBool>,
    file: Option<OpenFile>,
    /// When opening the file failed.
    failed: Option<Instant>,
    /// Who has opened which cache.
    opened: HashMap<CacheId, HashSet<PipelineId>>,
    waiting: Vec<WaitingPut>,
    /// The answers that pages may not read and that were given out, by the number of the entry. If
    /// one is asked for again, its body is not in memory twice.
    given: HashMap<u64, HeldId>,
    /// When to look for those in `given` that are gone.
    most_given: usize,
}

struct OpenFile {
    file: CacheFile,
    /// `None` if it is in memory.
    folder: Option<PathBuf>,
    /// What [`PADDING_FILE`] says.
    padding: u64,
}

impl OpenFile {
    fn quota(&self, limits: Limits) -> u64 {
        match self.folder {
            Some(_) => limits.quota,
            None => limits.quota.min(MOST_IN_MEMORY),
        }
    }
}

impl SiteThread {
    fn start(&mut self, receiver: Receiver<Work>) {
        let mut last_look = Instant::now();
        loop {
            let work = if self.waiting.is_empty() {
                receiver.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                receiver.recv_timeout(LOOK_AGAIN)
            };
            match work {
                Ok(Work::Operation {
                    client,
                    number,
                    operation,
                    callback,
                }) => {
                    if let Some(result) = self.run_safely(client, number, operation, &callback) {
                        answer(&callback, number, result);
                    }
                },
                Ok(Work::ClientGone(client)) => self.client_gone(client),
                Ok(Work::End) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {},
            }
            // Not after each message, as there can be many of both.
            if !self.waiting.is_empty() && last_look.elapsed() >= LOOK_AGAIN {
                self.look_at_waiting();
                last_look = Instant::now();
            }
        }
        for put in std::mem::take(&mut self.waiting) {
            answer(&put.callback, put.number, Err(CacheError::Failed));
        }
        // Nobody can have the deleted ones open any more.
        self.opened.clear();
        self.catch(Self::purge);
        if let Some(open) = self.file.take() {
            open.file.close();
        }
    }

    /// redb can panic if a file is damaged in the wrong place.
    fn catch<T>(&mut self, run: impl FnOnce(&mut Self) -> T) -> Option<T> {
        let result = catch_unwind(AssertUnwindSafe(|| run(self)));
        if result.is_err() {
            error!("A file of caches could not be used");
            self.file = None;
            self.failed = Some(Instant::now());
        }
        result.ok()
    }

    /// Returns `None` if the answer comes later.
    fn run_safely(
        &mut self,
        client: PipelineId,
        number: u64,
        operation: CacheOperation,
        callback: &GenericCallback<CacheAnswer>,
    ) -> Option<Result<CacheResult, CacheError>> {
        if self.is_urgent.load(Ordering::Acquire) {
            return Some(Err(CacheError::Failed));
        }
        if let CacheOperation::Put(cache, entries) = operation {
            return self.catch(|this| this.put_soon(cache, entries, number, callback))
                .unwrap_or(Some(Err(CacheError::Failed)));
        }
        let result = self.catch(|this| this.run(client, operation));
        Some(result.unwrap_or(Err(CacheError::Failed)))
    }

    fn run(
        &mut self,
        client: PipelineId,
        operation: CacheOperation,
    ) -> Result<CacheResult, CacheError> {
        // Most pages that ask have no caches, and get no file by asking.
        let is_new = matches!(operation, CacheOperation::Open(_));
        let limits = self.limits;
        let Some(open) = self.open_file(is_new)? else {
            return match operation {
                CacheOperation::Has(_) | CacheOperation::DeleteCache(_) => {
                    Ok(CacheResult::Bool(false))
                },
                CacheOperation::CacheNames => Ok(CacheResult::Names(Vec::new())),
                CacheOperation::MatchAny(..) => Ok(CacheResult::Responses(Vec::new())),
                // It was deleted together with the file.
                _ => Err(CacheError::Failed),
            };
        };
        let file = &open.file;
        let result = match operation {
            CacheOperation::Has(name) => CacheResult::Bool(file.find_cache(&name)?.is_some()),
            CacheOperation::Open(name) => {
                let cache = file.open_cache(&name, open.quota(limits))?;
                self.opened.entry(cache).or_default().insert(client);
                CacheResult::Opened(cache)
            },
            CacheOperation::DeleteCache(name) => {
                let is_there = file.delete_cache(&name)?;
                self.purge();
                CacheResult::Bool(is_there)
            },
            CacheOperation::CacheNames => {
                let caches = file.caches()?.into_iter();
                CacheResult::Names(caches.map(|(_, name)| name).collect())
            },
            CacheOperation::MatchAny(name, request, query) => {
                let caches = match name {
                    Some(name) => file.find_cache(&name)?.into_iter().collect(),
                    None => {
                        let caches = file.caches()?.into_iter();
                        caches.map(|(cache, _)| cache).collect::<Vec<_>>()
                    },
                };
                let mut found = Vec::new();
                for cache in caches {
                    found = file.find(cache, Some(&request), query, true)?;
                    if !found.is_empty() {
                        break;
                    }
                }
                self.responses(client, found)?
            },
            CacheOperation::Match(cache, request, query) => {
                let found = file.find(cache, Some(&request), query, true)?;
                self.responses(client, found)?
            },
            CacheOperation::MatchAll(cache, request, query) => {
                let found = file.find(cache, request.as_deref(), query, false)?;
                self.responses(client, found)?
            },
            CacheOperation::Delete(cache, request, query) => {
                let is_there = file.delete(cache, &request, query)?;
                self.note_padding();
                CacheResult::Bool(is_there)
            },
            CacheOperation::Keys(cache, request, query) => {
                let found = file.find(cache, request.as_deref(), query, false)?;
                let requests = found.into_iter().filter_map(|found| found.entry.request());
                CacheResult::Requests(requests.collect())
            },
            CacheOperation::Put(..) => return Err(CacheError::Failed),
        };
        Ok(result)
    }

    /// Opens the file if there is one. `is_new` makes one otherwise.
    fn open_file(&mut self, is_new: bool) -> Result<Option<&OpenFile>, CacheError> {
        if self.file.is_none() {
            // Opening waits for a while if somebody else has the file.
            if self.failed.is_some_and(|time| time.elapsed() < TRY_AGAIN) {
                return Err(CacheError::Failed);
            }
            match self.try_open(is_new) {
                Ok(file) => self.file = file,
                Err(error) => {
                    warn!("Could not open caches: {error}");
                    self.failed = Some(Instant::now());
                    return Err(CacheError::Failed);
                },
            }
        }
        Ok(self.file.as_ref())
    }

    fn try_open(&self, is_new: bool) -> Result<Option<OpenFile>, String> {
        let StorageProxyMap { bottle_id, handle } = self
            .client_storage
            .obtain_a_storage_bottle_map(
                StorageType::Local,
                None,
                StorageIdentifier::Caches,
                self.key.origin.clone(),
            )
            .recv()
            .map_err(|error| format!("{error:?}"))??;
        let name = self.key.tab_site.clone().unwrap_or_default();
        let folder = if is_new {
            let database = handle.create_database(bottle_id, name).recv();
            Some(database.map_err(|error| format!("{error:?}"))??.0)
        } else {
            let folder = handle.find_database(bottle_id, name).recv();
            folder.map_err(|error| format!("{error:?}"))?
        };
        let Some(folder) = folder else {
            return Ok(None);
        };
        let file = CacheFile::open(&folder).map_err(|error| error.to_string())?;
        let is_on_disk = !folder.starts_with(crate::shared::IN_MEMORY_FOLDER);
        Ok(Some(OpenFile {
            file,
            padding: padding_in(&folder),
            folder: is_on_disk.then_some(folder),
        }))
    }

    fn client_gone(&mut self, client: PipelineId) {
        self.opened.retain(|_, clients| {
            clients.remove(&client);
            !clients.is_empty()
        });
        self.catch(Self::purge);
    }

    /// Removes the caches that are deleted and that nobody has open any more.
    fn purge(&mut self) {
        let Some(open) = &self.file else { return };
        if let Err(error) = open.file.purge(|cache| self.opened.contains_key(&cache)) {
            warn!("Could not remove deleted caches: {error}");
        }
        self.note_padding();
    }

    fn note_padding(&mut self) {
        let Some(open) = &mut self.file else { return };
        let Some(folder) = &open.folder else { return };
        let Ok(padding) = open.file.padding() else {
            return;
        };
        if padding != open.padding {
            match std::fs::write(folder.join(PADDING_FILE), padding.to_string()) {
                Ok(()) => open.padding = padding,
                Err(error) => warn!("Could not hide the size of caches: {error}"),
            }
        }
    }

    fn put_soon(
        &mut self,
        cache: CacheId,
        entries: Vec<(WireRequest, WireResponse)>,
        number: u64,
        callback: &GenericCallback<CacheAnswer>,
    ) -> Option<Result<CacheResult, CacheError>> {
        let entries = entries.into_iter().map(|(request, response)| new_entry(request, response));
        let put = WaitingPut {
            number,
            callback: callback.clone(),
            cache,
            entries: match entries.collect::<Result<_, _>>() {
                Ok(entries) => entries,
                Err(error) => return Some(Err(error)),
            },
            progress: (0, Instant::now()),
        };
        match self.put(put) {
            Ok(result) => Some(result),
            Err(put) => {
                self.waiting.push(put);
                None
            },
        }
    }

    fn look_at_waiting(&mut self) {
        for put in std::mem::take(&mut self.waiting) {
            let number = put.number;
            let callback = put.callback.clone();
            match self.catch(|this| this.put(put)) {
                Some(Ok(result)) => answer(&callback, number, result),
                Some(Err(put)) => self.waiting.push(put),
                None => answer(&callback, number, Err(CacheError::Failed)),
            }
        }
    }

    /// Gives it back if a body is not complete yet.
    fn put(&mut self, mut put: WaitingPut) -> Result<Result<CacheResult, CacheError>, WaitingPut> {
        let mut received = 0;
        let mut is_complete = true;
        for entry in &put.entries {
            match &entry.body {
                NewBody::Shared(response) => {
                    if response.aborted.load(Ordering::Acquire) {
                        return Ok(Err(CacheError::Failed));
                    }
                    match &*response.body.lock() {
                        ResponseBody::Receiving(bytes) => {
                            is_complete = false;
                            received += bytes.len();
                        },
                        ResponseBody::Done(bytes) => received += bytes.len(),
                        ResponseBody::Empty => {},
                    }
                },
                NewBody::Bytes(bytes) => received += bytes.len(),
                NewBody::None => {},
            }
        }
        if received as u64 > self.limits.quota {
            return Ok(Err(CacheError::QuotaExceeded));
        }
        if !is_complete {
            if received != put.progress.0 {
                put.progress = (received, Instant::now());
            } else if put.progress.1.elapsed() > self.limits.patience {
                return Ok(Err(CacheError::Failed));
            }
            return Err(put);
        }
        let limits = self.limits;
        let result = match self.open_file(false) {
            Ok(Some(open)) => open
                .file
                .put(put.cache, put.entries, open.quota(limits))
                .map(|()| CacheResult::Done)
                .map_err(CacheError::from),
            Ok(None) => Err(CacheError::Failed),
            Err(error) => Err(error),
        };
        self.note_padding();
        Ok(result)
    }

    /// `found` as the page may see it.
    fn responses(
        &mut self,
        client: PipelineId,
        found: Vec<Found>,
    ) -> Result<CacheResult, CacheError> {
        let Some(open) = &self.file else {
            return Err(CacheError::Failed);
        };
        let size: u64 = found.iter().map(|found| found.entry.body_length()).sum();
        // One alone always fits, as it did when it was stored.
        if found.len() > 1 && size > MOST_IN_ANSWER {
            warn!("A page asked for too much of a cache at once");
            return Err(CacheError::QuotaExceeded);
        }
        let mut large = 0;
        let mut responses = Vec::with_capacity(found.len());
        for Found { number, entry } in found {
            if entry.kind().is_opaque() {
                let response = match self.given.get(&number).and_then(|id| held(*id)) {
                    Some(response) => response,
                    None => entry
                        .opaque_response(open.file.body(number, &entry)?)
                        .ok_or(CacheError::Failed)?,
                };
                let id = hold(client, response);
                if let Some(id) = id {
                    self.given.insert(number, id);
                }
                // Nothing else about it may get to the page.
                responses.push(WireResponse {
                    kind: entry.kind(),
                    url_list: Vec::new(),
                    status: 0,
                    status_text: Vec::new(),
                    headers: WireHeaders::default(),
                    body: WireBody::None,
                    held: id,
                });
                continue;
            }
            let body = if !entry.has_body() {
                WireBody::None
            } else if entry.body_length() > 64 << 10 && large < MOST_LARGE_IN_MESSAGE {
                large += 1;
                WireBody::Bytes(WireBytes::Large(open.file.shared_body(number, &entry)?))
            } else {
                let body = open.file.body(number, &entry)?.unwrap_or_default();
                WireBody::Bytes(WireBytes::Small(body))
            };
            responses.push(entry.response(body));
        }
        // Entries that were replaced since, or answers that nobody has any more.
        if self.given.len() > self.most_given {
            self.given.retain(|_, id| held(*id).is_some());
            // So that this is not done each time while many are in use.
            self.most_given = FIRST_MOST_GIVEN.max(self.given.len() * 2);
        }
        Ok(CacheResult::Responses(responses))
    }
}

/// <https://w3c.github.io/ServiceWorker/#cache-put>
///
/// Checks what the page has checked already, as it may be lying.
fn new_entry(request: WireRequest, response: WireResponse) -> Result<NewEntry, CacheError> {
    if request.method != "GET" || !matches!(request.url.scheme(), "http" | "https") {
        return Err(CacheError::Failed);
    }
    let (entry, body) = if response.kind.is_opaque() {
        // The browser has the real one, and knows its kind better.
        let real = response.held.and_then(held).ok_or(CacheError::Failed)?;
        Entry::of_opaque(&request, real).ok_or(CacheError::Failed)?
    } else {
        Entry::of_page(&request, response).ok_or(CacheError::Failed)?
    };
    // As in other browsers, those that the page may not read are stored even then. The page would
    // learn something about them otherwise.
    let is_readable = !entry.kind().is_opaque();
    if is_readable && (entry.status() == 206 || entry.varies_by_everything()) {
        return Err(CacheError::Failed);
    }
    Ok(NewEntry {
        url: request.url,
        entry,
        body,
    })
}

impl From<StoreError> for CacheError {
    fn from(error: StoreError) -> Self {
        if error.is_disk_full() {
            return Self::QuotaExceeded;
        }
        warn!("Could not use a cache: {error}");
        Self::Failed
    }
}

/// So that `file` can use [`CacheQuery`] without a word about it.
const EXACT: CacheQuery = CacheQuery {
    ignore_search: false,
    ignore_method: false,
    ignore_vary: false,
};
