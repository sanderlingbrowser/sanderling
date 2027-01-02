/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

mod file;

use std::borrow::ToOwned;
use std::collections::BTreeMap;
use std::collections::hash_map::Entry;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, mpsc};
use std::thread;

use log::warn;
use malloc_size_of::MallocSizeOf;
use malloc_size_of_derive::MallocSizeOf;
use net_traits::pub_domains::registered_domain_name;
use net_traits::sites::Sites;
use profile_traits::mem::{
    ProcessReports, ProfilerChan as MemProfilerChan, Report, ReportKind, perform_memory_report,
};
use profile_traits::path;
use rustc_hash::{FxHashMap, FxHashSet};
use sanderling_store::Store;
use sanderling_vault::{read_json, write_json};
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{self, GenericReceiver, GenericSender};
use servo_base::id::WebViewId;
use servo_url::{ImmutableOrigin, ServoUrl};
use storage_traits::webstorage_thread::{
    OriginDescriptor, PreparedStorage, WebStorageThreadMsg, WebStorageType,
};
use uuid::Uuid;

use crate::shared::StoreError;
use crate::webstorage::file::OriginFile;

const QUOTA_SIZE_LIMIT: usize = 5 * 1024 * 1024;

pub trait WebStorageThreadFactory {
    fn new(
        config_dir: Option<PathBuf>,
        mem_profiler_chan: MemProfilerChan,
        reporter_name: String,
    ) -> Self;
}

impl WebStorageThreadFactory for GenericSender<WebStorageThreadMsg> {
    /// Create a storage thread
    fn new(
        config_dir: Option<PathBuf>,
        mem_profiler_chan: MemProfilerChan,
        reporter_name: String,
    ) -> GenericSender<WebStorageThreadMsg> {
        let (chan, port) = generic_channel::channel().unwrap();
        let chan2 = chan.clone();
        thread::Builder::new()
            .name("WebStorageManager".to_owned())
            .spawn(move || {
                mem_profiler_chan.run_with_memory_reporting(
                    || WebStorageManager::new(port, config_dir).start(),
                    reporter_name,
                    chan2,
                    WebStorageThreadMsg::CollectMemoryReport,
                );
            })
            .expect("Thread spawning failed");
        chan
    }
}

#[derive(Default, Deserialize, MallocSizeOf, Serialize)]
pub struct StorageOrigins {
    // TODO: Consider grouping by eTLD+1
    // TODO: Consider ImmutableOrigin instead of String for tracking origins
    origin_descriptors: FxHashMap<String, OriginDescriptor>,
}

impl StorageOrigins {
    fn new() -> Self {
        StorageOrigins {
            origin_descriptors: FxHashMap::default(),
        }
    }

    /// Ensures that an origin descriptor exists for the given origin.
    ///
    /// Returns `true` if a new origin descriptor was created, or `false` if
    /// one already existed.
    fn ensure_origin_descriptor(&mut self, origin: &ImmutableOrigin) -> bool {
        let origin = origin.ascii_serialization().into_owned();
        match self.origin_descriptors.entry(origin.clone()) {
            Entry::Occupied(_) => false,
            Entry::Vacant(entry) => {
                entry.insert(OriginDescriptor::new(origin));
                true
            },
        }
    }

    fn origin_descriptors(&self) -> Vec<OriginDescriptor> {
        self.origin_descriptors.values().cloned().collect()
    }

    fn take_origins_for_sites(&mut self, sites: &[String]) -> Vec<ImmutableOrigin> {
        // TODO: This can use `extract_if` once MSVR is bumbed (>=1.88)

        let mut result = Vec::new();

        self.origin_descriptors.retain(|_, descriptor| {
            let url =
                ServoUrl::parse(&descriptor.name).expect("Should always be able to parse origins.");

            let Some(domain) = registered_domain_name(&url) else {
                warn!("Failed to get a registered domain name for: {url}");
                return true;
            };
            let domain = domain.to_string();

            if sites.contains(&domain) {
                result.push(url.origin());
                false
            } else {
                true
            }
        });

        result
    }

    /// Sanderling: takes out the origins of these sites.
    fn take(&mut self, sites: &Sites) -> Vec<ImmutableOrigin> {
        self.origin_descriptors
            .extract_if(|origin, _| sites.contain(origin))
            .filter_map(|(origin, _)| Some(ServoUrl::parse(&origin).ok()?.origin()))
            .collect()
    }
}

#[derive(Clone, Default, MallocSizeOf)]
pub struct OriginEntry {
    tree: BTreeMap<String, String>,
    size: usize,
}

impl OriginEntry {
    pub fn inner(&self) -> &BTreeMap<String, String> {
        &self.tree
    }

    pub fn insert(&mut self, key: String, value: String) -> Option<String> {
        let key_len = key.len();
        let value_len = value.len();
        let old_value = self.tree.insert(key, value);
        let size_change = match &old_value {
            Some(old) => value_len as isize - old.len() as isize,
            None => (key_len + value_len) as isize,
        };
        self.size = (self.size as isize + size_change) as usize;
        old_value
    }

    pub fn remove(&mut self, key: &str) -> Option<String> {
        let old_value = self.tree.remove(key);
        if let Some(old) = &old_value {
            self.size -= key.len() + old.len();
        }
        old_value
    }

    pub fn clear(&mut self) {
        self.tree.clear();
        self.size = 0;
    }

    pub fn size(&self) -> usize {
        self.size
    }
}

struct WebStorageEnvironment {
    /// None if nothing may go to the disk.
    file: Option<Arc<OriginFile>>,
    data: OriginEntry,
}

impl MallocSizeOf for WebStorageEnvironment {
    fn size_of(&self, ops: &mut malloc_size_of::MallocSizeOfOps) -> usize {
        self.data.size_of(ops)
    }
}

impl WebStorageEnvironment {
    fn new(file: Option<OriginFile>) -> Result<Self, StoreError> {
        let data = file.as_ref().map(OriginFile::load).transpose()?;
        Ok(WebStorageEnvironment {
            data: data.unwrap_or_default(),
            file: file.map(Arc::new),
        })
    }

    fn file(&self) -> Option<Arc<OriginFile>> {
        self.file.clone()
    }
}

/// Sanderling: disk writes offloaded from the `WebStorageManager` actor loop so hot
/// `setItem`/`removeItem`/`clear` calls never block subsequent IPC messages behind
/// `redb` write transactions or fsyncs.
enum PersistOp {
    Set(Arc<OriginFile>, String, String),
    Delete(Arc<OriginFile>, String),
    Clear(Arc<OriginFile>),
    Flush(mpsc::Sender<()>),
}

struct WebStoragePersister {
    tx: Option<mpsc::Sender<PersistOp>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl WebStoragePersister {
    fn spawn() -> Self {
        let (tx, rx) = mpsc::channel();
        let handle = thread::Builder::new()
            .name("WebStoragePersister".to_owned())
            .spawn(move || Self::run(rx))
            .expect("Thread spawning failed");
        Self {
            tx: Some(tx),
            handle: Some(handle),
        }
    }

    fn send(&self, op: PersistOp) {
        if let Some(tx) = &self.tx &&
            tx.send(op).is_err()
        {
            warn!("WebStoragePersister thread exited unexpectedly");
        }
    }

    fn flush(&self) {
        let Some(tx) = &self.tx else {
            return;
        };
        let (ack_tx, ack_rx) = mpsc::channel();
        if tx.send(PersistOp::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv();
        }
    }

    fn shutdown(&mut self) {
        // Dropping the sender lets the worker drain all queued ops in FIFO order and exit.
        self.tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }

    fn run(rx: mpsc::Receiver<PersistOp>) {
        let mut batch = Vec::new();
        while let Ok(first) = rx.recv() {
            batch.clear();
            let mut flush_ack = None;
            match first {
                PersistOp::Flush(ack) => {
                    let _ = ack.send(());
                    continue;
                },
                op => batch.push(op),
            }
            // Drain any additional ops queued while we were busy, stopping at a
            // Flush barrier so ops after Flush cannot be reordered before it.
            while let Ok(next) = rx.try_recv() {
                match next {
                    PersistOp::Flush(ack) => {
                        flush_ack = Some(ack);
                        break;
                    },
                    op => batch.push(op),
                }
            }
            Self::execute_batch(&batch);
            if let Some(ack) = flush_ack {
                let _ = ack.send(());
            }
        }
    }

    fn execute_batch(batch: &[PersistOp]) {
        if batch.len() == 1 {
            Self::execute_op(&batch[0]);
            return;
        }
        // Coalesce superseded writes for the same origin/key in O(n) via a reverse pass.
        let mut cleared = FxHashSet::default();
        let mut seen_keys = FxHashSet::default();
        let mut keep = vec![false; batch.len()];
        for (idx, op) in batch.iter().enumerate().rev() {
            match op {
                PersistOp::Set(file, key, _) | PersistOp::Delete(file, key) => {
                    let ptr = Arc::as_ptr(file) as usize;
                    if !cleared.contains(&ptr) && seen_keys.insert((ptr, key.as_str())) {
                        keep[idx] = true;
                    }
                },
                PersistOp::Clear(file) => {
                    let ptr = Arc::as_ptr(file) as usize;
                    if cleared.insert(ptr) {
                        keep[idx] = true;
                    }
                },
                PersistOp::Flush(_) => {},
            }
        }
        for (op, should_run) in batch.iter().zip(keep) {
            if should_run {
                Self::execute_op(op);
            }
        }
    }

    fn execute_op(op: &PersistOp) {
        let result = match op {
            PersistOp::Set(file, key, value) => file.set(key, value),
            PersistOp::Delete(file, key) => file.delete(key),
            PersistOp::Clear(file) => file.clear(),
            PersistOp::Flush(_) => Ok(()),
        };
        if let Err(error) = result {
            warn!("Could not save localStorage: {error}");
        }
    }
}

impl Drop for WebStoragePersister {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct WebStorageManager {
    port: GenericReceiver<WebStorageThreadMsg>,
    session_storage_origins: StorageOrigins,
    local_storage_origins: StorageOrigins,
    session_data: FxHashMap<WebViewId, FxHashMap<ImmutableOrigin, OriginEntry>>,
    config_dir: Option<PathBuf>,
    /// Sanderling: background thread for persisting `localStorage` writes off the actor loop.
    /// Declared before `store` so any pending writes finish before `store` is dropped.
    persister: Option<WebStoragePersister>,
    /// Sanderling: with `localStorage` of all origins. Opened when the first page needs it.
    store: Option<Arc<Store>>,
    environments: FxHashMap<ImmutableOrigin, WebStorageEnvironment>,
    /// Sanderling: for pages that nobody has opened yet. Those that were given up stay here, as a
    /// last message of theirs can come later than that.
    prepared: FxHashMap<WebViewId, Prepared>,
    /// Sanderling: whose `sessionStorage` a page has that was prepared and then opened in the place of
    /// another. Both belong to one tab.
    sessions: FxHashMap<WebViewId, WebViewId>,
}

/// Sanderling: prepared pages whose copy of `localStorage` is out of date.
static UNSOUND: LazyLock<Mutex<FxHashSet<WebViewId>>> = LazyLock::new(Mutex::default);

fn unsound() -> MutexGuard<'static, FxHashSet<WebViewId>> {
    UNSOUND.lock().unwrap_or_else(|error| error.into_inner())
}

/// Sanderling: whether nobody has changed what a prepared page has read.
pub fn is_prepared_sound(webview_id: WebViewId) -> bool {
    !unsound().contains(&webview_id)
}

/// Sanderling: `localStorage` for a page that nobody has opened yet.
#[derive(Default)]
struct Prepared {
    /// The page with the link.
    from: Option<WebViewId>,
    data: FxHashMap<ImmutableOrigin, OriginEntry>,
    /// What to do to the real one, and to `sessionStorage`, when the page is opened.
    changes: Vec<(WebStorageType, ImmutableOrigin, Change)>,
    is_over: bool,
}

enum Change {
    Set(String, String),
    Remove(String),
    Clear,
}

impl WebStorageManager {
    fn new(
        port: GenericReceiver<WebStorageThreadMsg>,
        config_dir: Option<PathBuf>,
    ) -> WebStorageManager {
        let local_storage_origins = config_dir
            .as_ref()
            .and_then(|config_dir| read_json(&config_dir.join("localstorage.json")))
            .unwrap_or_default();

        WebStorageManager {
            port,
            session_storage_origins: StorageOrigins::new(),
            local_storage_origins,
            session_data: FxHashMap::default(),
            config_dir,
            persister: None,
            store: None,
            environments: FxHashMap::default(),
            prepared: FxHashMap::default(),
            sessions: FxHashMap::default(),
        }
    }
}

impl WebStorageManager {
    fn start(&mut self) {
        loop {
            match self.port.recv().unwrap() {
                WebStorageThreadMsg::Length(sender, storage_type, webview_id, url) => {
                    self.length(sender, storage_type, webview_id, url)
                },
                WebStorageThreadMsg::Key(sender, storage_type, webview_id, url, index) => {
                    self.key(sender, storage_type, webview_id, url, index)
                },
                WebStorageThreadMsg::Keys(sender, storage_type, webview_id, url) => {
                    self.keys(sender, storage_type, webview_id, url)
                },
                WebStorageThreadMsg::SetItem(
                    sender,
                    storage_type,
                    webview_id,
                    url,
                    name,
                    value,
                ) => {
                    self.set_item(sender, storage_type, webview_id, url, name, value);
                },
                WebStorageThreadMsg::GetItem(sender, storage_type, webview_id, url, name) => {
                    self.request_item(sender, storage_type, webview_id, url, name)
                },
                WebStorageThreadMsg::RemoveItem(sender, storage_type, webview_id, url, name) => {
                    self.remove_item(sender, storage_type, webview_id, url, name);
                },
                WebStorageThreadMsg::Clear(sender, storage_type, webview_id, url) => {
                    self.clear(sender, storage_type, webview_id, url);
                },
                WebStorageThreadMsg::Clone {
                    sender,
                    src: src_webview_id,
                    dest: dest_webview_id,
                } => {
                    self.clone(src_webview_id, dest_webview_id);
                    let _ = sender.send(());
                },
                WebStorageThreadMsg::Prepared(webview_id, step) => {
                    self.prepared_step(webview_id, step);
                },
                WebStorageThreadMsg::ListOrigins(sender, storage_type) => {
                    let _ = sender.send(self.origin_descriptors(storage_type));
                },
                WebStorageThreadMsg::ClearDataForSites(sender, storage_type, sites) => {
                    self.clear_data_for_sites(storage_type, &sites);
                    let _ = sender.send(());
                },
                WebStorageThreadMsg::Forget(sender, sites) => {
                    let _ = sender.send(self.forget(&sites));
                },
                WebStorageThreadMsg::CollectMemoryReport(sender) => {
                    let reports = self.collect_memory_reports();
                    sender.send(ProcessReports::new(reports));
                },
                WebStorageThreadMsg::Exit(sender) => {
                    // Sanderling: drain queued background disk writes before flushing the store.
                    if let Some(persister) = self.persister.as_mut() {
                        persister.shutdown();
                    }
                    // Sanderling: everything is written at once, but gets to the disk a moment
                    // later.
                    if let Some(Err(error)) = self.store.as_ref().map(|store| store.save()) {
                        warn!("Could not save localStorage: {error}");
                    }
                    let _ = sender.send(());
                    break;
                },
            }
        }
    }

    fn collect_memory_reports(&self) -> Vec<Report> {
        let mut reports = vec![];
        perform_memory_report(|ops| {
            reports.push(Report {
                path: path!["storage", "local"],
                kind: ReportKind::ExplicitJemallocHeapSize,
                size: self.environments.size_of(ops) + self.local_storage_origins.size_of(ops),
            });

            reports.push(Report {
                path: path!["storage", "session"],
                kind: ReportKind::ExplicitJemallocHeapSize,
                size: self.session_data.size_of(ops) + self.session_storage_origins.size_of(ops),
            });
        });
        reports
    }

    fn save_local_storage_origins(&self) {
        if let Some(ref config_dir) = self.config_dir {
            write_json(
                &config_dir.join("localstorage.json"),
                &self.local_storage_origins,
            );
        }
    }

    /// The folder in which earlier versions kept the items of an origin.
    fn get_origin_location(&self, origin: &ImmutableOrigin) -> Option<PathBuf> {
        match &self.config_dir {
            Some(config_dir) => {
                const NAMESPACE_SERVO_WEBSTORAGE: &uuid::Uuid = &Uuid::from_bytes([
                    0x37, 0x9e, 0x56, 0xb0, 0x1a, 0x76, 0x44, 0xc5, 0xa4, 0xdb, 0xe2, 0x18, 0xc5,
                    0xc8, 0xa3, 0x5d,
                ]);
                let origin_uuid = Uuid::new_v5(
                    NAMESPACE_SERVO_WEBSTORAGE,
                    origin.ascii_serialization().as_bytes(),
                );
                Some(config_dir.join("webstorage").join(origin_uuid.to_string()))
            },
            None => None,
        }
    }

    fn open_file(&mut self, origin: &ImmutableOrigin) -> Result<Option<OriginFile>, StoreError> {
        let Some(config_dir) = &self.config_dir else {
            return Ok(None);
        };
        let store = match &self.store {
            Some(store) => store.clone(),
            None => {
                let store = file::open(config_dir)?;
                self.store = Some(store.clone());
                store
            },
        };
        let name = origin.ascii_serialization().into_owned();
        let earlier = self.get_origin_location(origin);
        OriginFile::new(store, name, earlier).map(Some)
    }

    fn delete_file(&mut self, origin: &ImmutableOrigin) -> Result<(), StoreError> {
        match self.open_file(origin)? {
            Some(file) => file.delete_all(),
            None => Ok(()),
        }
    }

    fn add_new_environment(&mut self, origin: &ImmutableOrigin) -> Result<(), StoreError> {
        let file = self.open_file(origin)?;
        let environment = WebStorageEnvironment::new(file)?;
        self.environments.insert(origin.clone(), environment);
        Ok(())
    }

    fn enqueue_persist(&mut self, op: PersistOp) {
        self.persister
            .get_or_insert_with(WebStoragePersister::spawn)
            .send(op);
    }

    /// Sanderling: queues an item that is in memory already for background disk persistence.
    /// Private windows have no folder for that.
    fn save_item(&mut self, origin: &ImmutableOrigin, name: String, value: String) {
        if self.config_dir.is_none() {
            return;
        }
        let file = match self.get_environment_mut(origin) {
            Ok(environment) => environment.file(),
            Err(error) => {
                warn!("Could not save localStorage: {error}");
                return;
            },
        };
        if let Some(file) = file {
            self.enqueue_persist(PersistOp::Set(file, name, value));
        }
    }

    fn get_environment(
        &mut self,
        origin: &ImmutableOrigin,
    ) -> Result<&WebStorageEnvironment, StoreError> {
        if self.environments.contains_key(origin) {
            return Ok(self
                .environments
                .get(origin)
                .expect("environment should exist after contains_key check"));
        }

        self.add_new_environment(origin)?;

        Ok(self
            .environments
            .get(origin)
            .expect("environment should exist after add_new_environment"))
    }

    fn get_environment_mut(
        &mut self,
        origin: &ImmutableOrigin,
    ) -> Result<&mut WebStorageEnvironment, StoreError> {
        if self.environments.contains_key(origin) {
            return Ok(self
                .environments
                .get_mut(origin)
                .expect("environment should exist after contains_key check"));
        }

        self.add_new_environment(origin)?;

        Ok(self
            .environments
            .get_mut(origin)
            .expect("environment should exist after add_new_environment"))
    }

    /// Sanderling.
    fn prepared_step(&mut self, webview_id: WebViewId, step: PreparedStorage) {
        match step {
            PreparedStorage::Begin { from } => {
                self.clone(from, webview_id);
                let page = Prepared {
                    from: Some(from),
                    ..Prepared::default()
                };
                self.prepared.insert(webview_id, page);
            },
            PreparedStorage::Open => {
                let Some(page) = self.prepared.remove(&webview_id) else {
                    return;
                };
                // The tab has one. What the page before has written since is in it.
                if let Some(from) = page.from {
                    self.session_data.remove(&webview_id);
                    self.sessions.insert(webview_id, self.session_of(from));
                }
                let is_sound = !unsound().remove(&webview_id);
                for (kind, origin, change) in page.changes {
                    // Somebody was faster than the click. What they wrote stays.
                    if kind == WebStorageType::Local && !is_sound {
                        continue;
                    }
                    // Nobody waits for the answers.
                    match change {
                        Change::Set(name, value) => {
                            self.set(kind, webview_id, origin, name, value, |_| {});
                        },
                        Change::Remove(name) => {
                            self.remove(kind, webview_id, origin, name, |_| {});
                        },
                        Change::Clear => {
                            self.clear_all(kind, webview_id, origin, |_| {});
                        },
                    }
                }
            },
            PreparedStorage::GiveUp => {
                self.session_data.remove(&webview_id);
                unsound().remove(&webview_id);
                let page = Prepared {
                    is_over: true,
                    ..Prepared::default()
                };
                self.prepared.insert(webview_id, page);
            },
        }
    }

    /// Sanderling: what the page has for itself, if nobody has opened it yet.
    fn prepared_data(
        &mut self,
        webview_id: WebViewId,
        origin: &ImmutableOrigin,
    ) -> Option<&mut OriginEntry> {
        let page = self.prepared.get(&webview_id)?;
        if !page.is_over && !page.data.contains_key(origin) {
            let real = self.get_environment(origin).map(|real| real.data.clone());
            let page = self.prepared.get_mut(&webview_id)?;
            page.data.insert(origin.clone(), real.unwrap_or_default());
        }
        let page = self.prepared.get_mut(&webview_id)?;
        Some(page.data.entry(origin.clone()).or_default())
    }

    /// Sanderling: keeps a change for later. Returns whether the page has not been opened yet.
    fn note_prepared(
        &mut self,
        storage_type: WebStorageType,
        webview_id: WebViewId,
        origin: &ImmutableOrigin,
        change: impl FnOnce() -> Change,
    ) -> bool {
        let Some(page) = self.prepared.get_mut(&webview_id) else {
            return false;
        };
        if !page.is_over {
            page.changes
                .push((storage_type, origin.clone(), change()));
        }
        true
    }

    /// Sanderling: whose `sessionStorage` this is.
    fn session_of(&self, webview_id: WebViewId) -> WebViewId {
        self.sessions
            .get(&webview_id)
            .copied()
            .unwrap_or(webview_id)
    }

    /// Sanderling: `localStorage` has changed, so a page that has read it before may not be opened. It
    /// could bring back what was deleted, as when the user signs out in another tab.
    fn note_change(&self, origin: &ImmutableOrigin) {
        for (webview_id, page) in &self.prepared {
            if !page.is_over && page.data.contains_key(origin) {
                unsound().insert(*webview_id);
            }
        }
    }

    fn select_data(
        &mut self,
        storage_type: WebStorageType,
        webview_id: WebViewId,
        origin: ImmutableOrigin,
    ) -> Option<&OriginEntry> {
        match storage_type {
            WebStorageType::Session => self
                .session_data
                .get(&self.session_of(webview_id))
                .and_then(|origin_map| origin_map.get(&origin)),
            WebStorageType::Local => {
                // Sanderling.
                if self.prepared.contains_key(&webview_id) {
                    return self.prepared_data(webview_id, &origin).map(|data| &*data);
                }
                match self.get_environment(&origin) {
                    Ok(env) => Some(&env.data),
                    Err(e) => {
                        warn!("Failed to get storage environment: {:?}", e);
                        None
                    },
                }
            },
        }
    }

    fn select_data_mut(
        &mut self,
        storage_type: WebStorageType,
        webview_id: WebViewId,
        origin: ImmutableOrigin,
    ) -> Option<&mut OriginEntry> {
        match storage_type {
            WebStorageType::Session => self
                .session_data
                .get_mut(&self.session_of(webview_id))
                .and_then(|origin_map| origin_map.get_mut(&origin)),
            WebStorageType::Local => {
                // Sanderling.
                if self.prepared.contains_key(&webview_id) {
                    return self.prepared_data(webview_id, &origin);
                }
                match self.get_environment_mut(&origin) {
                    Ok(env) => Some(&mut env.data),
                    Err(e) => {
                        warn!("Failed to get storage environment: {:?}", e);
                        None
                    },
                }
            },
        }
    }

    fn ensure_data_mut(
        &mut self,
        storage_type: WebStorageType,
        webview_id: WebViewId,
        origin: ImmutableOrigin,
    ) -> Option<&mut OriginEntry> {
        match storage_type {
            WebStorageType::Session => {
                self.session_storage_origins
                    .ensure_origin_descriptor(&origin);
                let session = self.session_of(webview_id);
                Some(
                    self.session_data
                        .entry(session)
                        .or_default()
                        .entry(origin)
                        .or_default(),
                )
            },
            WebStorageType::Local => {
                // Sanderling.
                if self.prepared.contains_key(&webview_id) {
                    return self.prepared_data(webview_id, &origin);
                }
                match self.get_environment_mut(&origin) {
                    Ok(env) => Some(&mut env.data),
                    Err(e) => {
                        warn!("Failed to get storage environment: {:?}", e);
                        None
                    },
                }
            },
        }
    }

    fn length(
        &mut self,
        sender: GenericSender<usize>,
        storage_type: WebStorageType,
        webview_id: WebViewId,
        origin: ImmutableOrigin,
    ) {
        let data = self.select_data(storage_type, webview_id, origin);
        sender
            .send(data.map_or(0, |entry| entry.inner().len()))
            .unwrap();
    }

    fn key(
        &mut self,
        sender: GenericSender<Option<String>>,
        storage_type: WebStorageType,
        webview_id: WebViewId,
        origin: ImmutableOrigin,
        index: u32,
    ) {
        let data = self.select_data(storage_type, webview_id, origin);
        let key = data
            .and_then(|entry| entry.inner().keys().nth(index as usize))
            .cloned();
        sender.send(key).unwrap();
    }

    fn keys(
        &mut self,
        sender: GenericSender<Vec<String>>,
        storage_type: WebStorageType,
        webview_id: WebViewId,
        origin: ImmutableOrigin,
    ) {
        let data = self.select_data(storage_type, webview_id, origin);
        let keys = data.map_or(vec![], |entry| entry.inner().keys().cloned().collect());

        sender.send(keys).unwrap();
    }

    /// Sends Ok(changed, Some(old_value)) in case there was a previous
    /// value with the same key name but with different value name
    /// otherwise sends Err(()) to indicate that the operation would result in
    /// exceeding the quota limit
    fn set_item(
        &mut self,
        sender: GenericSender<Result<(bool, Option<String>), ()>>,
        storage_type: WebStorageType,
        webview_id: WebViewId,
        origin: ImmutableOrigin,
        name: String,
        value: String,
    ) {
        self.set(storage_type, webview_id, origin, name, value, |answer| {
            sender.send(answer).unwrap();
        });
    }

    fn set(
        &mut self,
        storage_type: WebStorageType,
        webview_id: WebViewId,
        origin: ImmutableOrigin,
        name: String,
        value: String,
        answer: impl FnOnce(Result<(bool, Option<String>), ()>),
    ) {
        let persist_to_disk = self.prepared.contains_key(&webview_id) ||
            storage_type == WebStorageType::Local && self.config_dir.is_some();
        let Some(entry) = self.ensure_data_mut(storage_type, webview_id, origin.clone()) else {
            answer(Err(()));
            return;
        };
        let total_size = entry.size();

        let mut new_total_size = total_size + value.len();
        if let Some(old_value) = entry.inner().get(&name) {
            if old_value == &value {
                answer(Ok((false, None)));
                return;
            }
            new_total_size -= old_value.len();
        } else {
            new_total_size += name.len();
        }

        if new_total_size > QUOTA_SIZE_LIMIT {
            answer(Err(()));
            return;
        }
        // Sanderling: the page does not have to wait for the disk, as when it removes something.
        let (old_value, persist_kv) = if persist_to_disk {
            let old = entry.insert(name.clone(), value.clone());
            (old, Some((name, value)))
        } else {
            (entry.insert(name, value), None)
        };
        answer(Ok((true, old_value)));
        // Sanderling.
        if self.prepared.contains_key(&webview_id) {
            if let Some((name, value)) = persist_kv {
                self.note_prepared(storage_type, webview_id, &origin, || Change::Set(name, value));
            }
            return;
        }
        if storage_type == WebStorageType::Local {
            self.note_change(&origin);
            if self.local_storage_origins.ensure_origin_descriptor(&origin) {
                self.save_local_storage_origins();
            }
            if let Some((name, value)) = persist_kv {
                self.save_item(&origin, name, value);
            }
        }
    }

    fn request_item(
        &mut self,
        sender: GenericSender<Option<String>>,
        storage_type: WebStorageType,
        webview_id: WebViewId,
        origin: ImmutableOrigin,
        name: String,
    ) {
        let data = self.select_data(storage_type, webview_id, origin);
        sender
            .send(data.and_then(|entry| entry.inner().get(&name)).cloned())
            .unwrap();
    }

    /// Sends Some(old_value) in case there was a previous value with the key name, otherwise sends None
    fn remove_item(
        &mut self,
        sender: GenericSender<Option<String>>,
        storage_type: WebStorageType,
        webview_id: WebViewId,
        origin: ImmutableOrigin,
        name: String,
    ) {
        self.remove(storage_type, webview_id, origin, name, |old_value| {
            sender.send(old_value).unwrap();
        });
    }

    fn remove(
        &mut self,
        storage_type: WebStorageType,
        webview_id: WebViewId,
        origin: ImmutableOrigin,
        name: String,
        answer: impl FnOnce(Option<String>),
    ) {
        let data = self.select_data_mut(storage_type, webview_id, origin.clone());
        let old_value = data.and_then(|entry| entry.remove(&name));
        let removed = old_value.is_some();
        answer(old_value);
        // Sanderling.
        if self.note_prepared(storage_type, webview_id, &origin, || Change::Remove(name.clone())) {
            return;
        }
        if storage_type == WebStorageType::Local && removed {
            self.note_change(&origin);
        }
        if storage_type == WebStorageType::Local &&
            removed &&
            let Ok(Some(file)) = self.get_environment_mut(&origin).map(|env| env.file())
        {
            self.enqueue_persist(PersistOp::Delete(file, name));
        }
    }

    fn clear(
        &mut self,
        sender: GenericSender<bool>,
        storage_type: WebStorageType,
        webview_id: WebViewId,
        origin: ImmutableOrigin,
    ) {
        self.clear_all(storage_type, webview_id, origin, |cleared| {
            sender.send(cleared).unwrap();
        });
    }

    fn clear_all(
        &mut self,
        storage_type: WebStorageType,
        webview_id: WebViewId,
        origin: ImmutableOrigin,
        answer: impl FnOnce(bool),
    ) {
        let data = self.select_data_mut(storage_type, webview_id, origin.clone());
        let cleared = data.is_some_and(|entry| {
            if !entry.inner().is_empty() {
                entry.clear();
                true
            } else {
                false
            }
        });
        answer(cleared);
        // Sanderling.
        if self.note_prepared(storage_type, webview_id, &origin, || Change::Clear) {
            return;
        }
        if storage_type == WebStorageType::Local && cleared {
            self.note_change(&origin);
        }
        if storage_type == WebStorageType::Local &&
            cleared &&
            let Ok(Some(file)) = self.get_environment_mut(&origin).map(|env| env.file())
        {
            self.enqueue_persist(PersistOp::Clear(file));
        }
    }

    fn clone(&mut self, src_webview_id: WebViewId, dest_webview_id: WebViewId) {
        let Some(src_origin_entries) = self.session_data.get(&self.session_of(src_webview_id)) else {
            return;
        };

        let dest_origin_entries = src_origin_entries.clone();
        self.session_data
            .insert(dest_webview_id, dest_origin_entries);
    }

    fn origin_descriptors(&mut self, storage_type: WebStorageType) -> Vec<OriginDescriptor> {
        match storage_type {
            WebStorageType::Session => self.session_storage_origins.origin_descriptors(),
            WebStorageType::Local => self.local_storage_origins.origin_descriptors(),
        }
    }

    fn clear_data_for_sites(&mut self, storage_type: WebStorageType, sites: &[String]) {
        match storage_type {
            WebStorageType::Session => {
                let origins = self.session_storage_origins.take_origins_for_sites(sites);

                self.session_data.retain(|_, origins_map| {
                    for origin in &origins {
                        origins_map.remove(origin);
                    }
                    !origins_map.is_empty()
                });
            },
            WebStorageType::Local => {
                let origins = self.local_storage_origins.take_origins_for_sites(sites);
                self.delete_local_storage(origins);
            },
        }
    }

    /// Returns whether all of it is gone. What is not stays in the list of origins.
    fn delete_local_storage(&mut self, origins: Vec<ImmutableOrigin>) -> bool {
        // Sanderling: flush queued background writes before deleting files so a stale
        // queued write cannot resurrect deleted origin data.
        if let Some(persister) = &self.persister {
            persister.flush();
        }
        let mut is_deleted = true;
        for origin in origins {
            self.environments.remove(&origin);
            let Some(origin_location) = self.get_origin_location(&origin) else {
                continue;
            };
            sanderling_store::were_deleted(&origin_location);
            let result = match std::fs::remove_dir_all(&origin_location) {
                Err(error) if error.kind() != ErrorKind::NotFound => Err(error.to_string()),
                _ => self.delete_file(&origin).map_err(|error| error.to_string()),
            };
            if let Err(error) = result {
                warn!("Failed to delete localStorage of an origin: {error}");
                self.local_storage_origins.ensure_origin_descriptor(&origin);
                is_deleted = false;
            }
        }
        self.save_local_storage_origins();
        is_deleted
    }

    /// Sanderling: deletes what these sites have stored, also for the tabs that are open.
    fn forget(&mut self, sites: &Sites) -> bool {
        self.session_storage_origins.take(sites);
        self.session_data.retain(|_, origins| {
            origins.retain(|origin, _| !sites.contain(&origin.ascii_serialization()));
            !origins.is_empty()
        });
        // A page that nobody has opened yet must not bring it back.
        for (webview_id, page) in &mut self.prepared {
            unsound().insert(*webview_id);
            *page = Prepared {
                from: page.from,
                is_over: true,
                ..Prepared::default()
            };
        }
        let mut origins = self.local_storage_origins.take(sites);
        // Those that have only been read are not in the list.
        for origin in self.environments.keys() {
            if sites.contain(&origin.ascii_serialization()) && !origins.contains(origin) {
                origins.push(origin.clone());
            }
        }
        self.delete_local_storage(origins)
    }
}
