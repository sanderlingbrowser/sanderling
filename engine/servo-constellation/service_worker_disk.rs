/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: the file with the service workers, which is encrypted like all others that
//! say something about the user. A thread of its own reads and writes it.
//!
//! What is stored are types of our own, because they must mean the same after an update.

use std::path::PathBuf;
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use crossbeam_channel::{Receiver, Sender, unbounded};
use log::warn;
use net_traits::service_workers::{
    Scripts, StoredScript, ToWorkers, WireHeaders, set_loading, tell,
};
use parking_lot::Mutex;
use sanderling_store::redb::{ReadableTable, TableDefinition};
use sanderling_store::redb::Error;
use sanderling_store::Store;
use serde::{Deserialize, Serialize};
use servo_url::ServoUrl;

/// The registrations by [`Key`].
const REGISTRATIONS: TableDefinition<Key, &[u8]> = TableDefinition::new("registrations");
/// The scripts by worker and number.
const SCRIPTS: TableDefinition<(Key, u32), &[u8]> = TableDefinition::new("scripts");

/// The workers whose scripts came from the internet. Not a part of [`SavedWorker`], so that those
/// of older versions can still be read.
const FROM_INTERNET: TableDefinition<Key, ()> = TableDefinition::new("from-internet");

/// The most memory for what was read, in bytes.
const CACHE_SIZE: usize = 1 << 20;

/// A random number for a registration or worker.
pub(crate) type Key = u128;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct SavedRegistration {
    pub(crate) origin: String,
    pub(crate) tab_site: Option<String>,
    /// The origin of the tab.
    pub(crate) top: String,
    pub(crate) scope: String,
    /// 0 for the imports, 1 for everything, 2 for nothing.
    pub(crate) update_via_cache: u8,
    pub(crate) has_preload: bool,
    pub(crate) preload_header: Vec<u8>,
    pub(crate) waiting: Option<SavedWorker>,
    pub(crate) active: Option<SavedWorker>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct SavedWorker {
    pub(crate) key: Key,
    pub(crate) script_url: String,
    pub(crate) is_module: bool,
    pub(crate) handles_fetch: bool,
    /// The headers of the script that have policies.
    pub(crate) policies: Vec<(String, Vec<u8>)>,
    /// The address and hash of each script.
    pub(crate) hashes: Vec<(String, u64)>,
    /// See [`StoredScript::is_from_internet`]. Stored by itself.
    #[serde(skip)]
    pub(crate) is_from_internet: bool,
}

#[derive(Deserialize, Serialize)]
struct SavedScript {
    url: String,
    final_url: String,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
    is_opaque: bool,
}

impl SavedScript {
    fn new(script: &StoredScript) -> Self {
        Self {
            url: script.url.to_string(),
            final_url: script.final_url.to_string(),
            headers: script.headers.0.clone(),
            body: script.body.clone(),
            is_opaque: script.is_opaque,
        }
    }

    fn script(self) -> Option<StoredScript> {
        Some(StoredScript {
            url: ServoUrl::parse(&self.url).ok()?,
            final_url: ServoUrl::parse(&self.final_url).ok()?,
            headers: WireHeaders(self.headers),
            body: self.body,
            is_opaque: self.is_opaque,
            // That of the worker counts.
            is_from_internet: false,
        })
    }
}

enum Task {
    Save(Key, Box<SavedRegistration>),
    /// Afterwards the scripts can be read from the file, and are not needed in memory.
    SaveScripts(Key, Arc<Mutex<Scripts>>),
    Remove(Key),
    RemoveScripts(Key),
    /// Drops the sender once everything before it is on the disk.
    Finish(Sender<()>),
}

type Loaded = Arc<Mutex<Vec<(Key, SavedRegistration)>>>;

/// The file, or nothing if there is no folder for it.
#[derive(Default)]
pub(crate) struct Disk {
    tasks: Option<Sender<Task>>,
    thread: Option<JoinHandle<()>>,
    loaded: Loaded,
}

impl Disk {
    /// Starts to read what is there. [`ToWorkers::Loaded`] comes when this is done.
    pub(crate) fn open(folder: Option<PathBuf>) -> Self {
        let Some(path) = folder.map(|folder| folder.join("service-workers.redb")) else {
            return Self::default();
        };
        let (tasks, receiver) = unbounded();
        let loaded = Loaded::default();
        let own_loaded = loaded.clone();
        let is_there = path.exists();
        if is_there {
            set_loading(true);
        }
        let thread = thread::Builder::new()
            .name("ServiceWorkerFile".to_owned())
            .spawn(move || {
                let mut store = None;
                if is_there {
                    store = open(&path);
                    let all = store.as_ref().map(load).and_then(|all| {
                        all.inspect_err(|error| warn!("Could not read service workers: {error}"))
                            .ok()
                    });
                    *own_loaded.lock() = all.unwrap_or_default();
                    tell(ToWorkers::Loaded);
                }
                work(&receiver, &path, store);
            })
            .inspect_err(|_| set_loading(false))
            .ok();
        Self {
            tasks: Some(tasks),
            thread,
            loaded,
        }
    }

    pub(crate) fn take_loaded(&self) -> Vec<(Key, SavedRegistration)> {
        std::mem::take(&mut *self.loaded.lock())
    }

    fn send(&self, task: Task) {
        if let Some(tasks) = &self.tasks {
            let _ = tasks.send(task);
        }
    }

    pub(crate) fn save(&self, key: Key, registration: SavedRegistration) {
        self.send(Task::Save(key, Box::new(registration)));
    }

    pub(crate) fn save_scripts(&self, worker: Key, scripts: Arc<Mutex<Scripts>>) {
        self.send(Task::SaveScripts(worker, scripts));
    }

    pub(crate) fn remove(&self, key: Key) {
        self.send(Task::Remove(key));
    }

    pub(crate) fn remove_scripts(&self, worker: Key) {
        self.send(Task::RemoveScripts(worker));
    }

    pub(crate) fn finish(&self, done: Sender<()>) {
        self.send(Task::Finish(done));
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        self.tasks = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn open(path: &std::path::Path) -> Option<Arc<Store>> {
    Store::open(path, CACHE_SIZE)
        .inspect_err(|error| warn!("Could not open the file of service workers: {error}"))
        .ok()
}

fn work(tasks: &Receiver<Task>, path: &std::path::Path, mut store: Option<Arc<Store>>) {
    while let Ok(task) = tasks.recv() {
        let has_something = matches!(task, Task::Save(..) | Task::SaveScripts(..));
        if store.is_none() && has_something {
            store = open(path);
        }
        if let Some(store) = &store &&
            let Err(error) = run(store, task)
        {
            warn!("Could not change the file of service workers: {error}");
        }
    }
    if let Some(store) = store {
        store.close();
    }
}

fn packed(value: &impl Serialize) -> Vec<u8> {
    postcard::to_stdvec(value).expect("these are plain values")
}

fn run(store: &Arc<Store>, task: Task) -> Result<(), Error> {
    if let Task::Finish(done) = task {
        store.save()?;
        drop(done);
        return Ok(());
    }
    let change = store.change()?;
    let mut saved = None;
    match task {
        Task::Save(key, registration) => {
            change
                .open_table(REGISTRATIONS)?
                .insert(key, &*packed(&*registration))?;
            let mut from_internet = change.open_table(FROM_INTERNET)?;
            for worker in registration.waiting.iter().chain(&registration.active) {
                if worker.is_from_internet {
                    from_internet.insert(worker.key, ())?;
                }
            }
        },
        Task::SaveScripts(worker, scripts) => {
            let all: Vec<_> = scripts.lock().by_url.values().cloned().collect();
            let mut table = change.open_table(SCRIPTS)?;
            for (number, script) in (0..).zip(&all) {
                table.insert((worker, number), &*packed(&SavedScript::new(script)))?;
            }
            saved = Some((worker, scripts));
        },
        Task::Remove(key) => {
            change.open_table(REGISTRATIONS)?.remove(key)?;
        },
        Task::RemoveScripts(worker) => {
            let mut table = change.open_table(SCRIPTS)?;
            table.retain_in((worker, 0)..=(worker, u32::MAX), |_, _| false)?;
            change.open_table(FROM_INTERNET)?.remove(worker)?;
        },
        Task::Finish(_) => {},
    }
    store.commit(change)?;
    if let Some((worker, scripts)) = saved &&
        !store.is_in_memory()
    {
        scripts.lock().on_disk = Some(reader(store, worker));
    }
    Ok(())
}

fn reader(store: &Arc<Store>, worker: Key) -> Arc<dyn Fn() -> Vec<StoredScript> + Send + Sync> {
    let store = store.clone();
    Arc::new(move || {
        load_scripts(&store, worker)
            .inspect_err(|error| warn!("Could not read the scripts of a service worker: {error}"))
            .unwrap_or_default()
    })
}

fn load_scripts(store: &Store, worker: Key) -> Result<Vec<StoredScript>, Error> {
    let read = store.read()?;
    let table = read.open_table(SCRIPTS)?;
    let mut scripts = vec![];
    for row in table.range((worker, 0)..=(worker, u32::MAX))? {
        let (_, value) = row?;
        let script = postcard::from_bytes::<SavedScript>(value.value()).ok();
        scripts.extend(script.and_then(SavedScript::script));
    }
    Ok(scripts)
}

fn load(store: &Arc<Store>) -> Result<Vec<(Key, SavedRegistration)>, Error> {
    // So that all tables are there.
    let change = store.change()?;
    change.open_table(SCRIPTS)?;
    let from_internet = change.open_table(FROM_INTERNET)?;
    let mut all = vec![];
    for row in change.open_table(REGISTRATIONS)?.iter()? {
        let (key, value) = row?;
        if let Ok(mut registration) = postcard::from_bytes::<SavedRegistration>(value.value()) {
            for worker in registration.waiting.iter_mut().chain(&mut registration.active) {
                worker.is_from_internet = from_internet.get(worker.key)?.is_some();
            }
            all.push((key.value(), registration));
        }
    }
    drop(from_internet);
    store.commit(change)?;
    Ok(all)
}

/// Lets a worker of the last time find its scripts. This only opens the file, which this process
/// has open anyway.
pub(crate) fn scripts_of(folder: Option<PathBuf>, worker: Key) -> Arc<Mutex<Scripts>> {
    let on_disk = folder.map(|folder| {
        let path = folder.join("service-workers.redb");
        Arc::new(move || {
            open(&path)
                .and_then(|store| load_scripts(&store, worker).ok())
                .unwrap_or_default()
        }) as Arc<dyn Fn() -> Vec<StoredScript> + Send + Sync>
    });
    Arc::new(Mutex::new(Scripts {
        on_disk,
        ..Scripts::default()
    }))
}
