/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use log::error;
use malloc_size_of_derive::MallocSizeOf;
use parking_lot::Mutex as ParkingLotMutex;
use rustc_hash::FxHashMap;
use sanderling_store::Store;
use sanderling_store::redb::{Error, ReadableTable, TableDefinition, TableError};
use servo_config::pref;
use servo_url::ImmutableOrigin;
use tokio::sync::{Mutex as TokioMutex, RwLock as TokioRwLock};

use crate::http_cache::{
    CacheEntry, CacheKey, CachedResource, HttpCacheAssignment, MemoryCacheLifecycle,
};
use crate::request_filter;

/// Changed for Sanderling: how long entries that went to memory stay in the file. By then, the page
/// that wanted them has most of them, and one transaction deletes all.
const DELETE_AFTER: Duration = Duration::from_secs(5);

/// Changed for Sanderling: this used SQLite. For each entry, its place in the order in which they
/// came, and the size of its data.
const ENTRIES: TableDefinition<&str, (u64, u64)> = TableDefinition::new("entries");
/// The data by the place of the entry, in parts. Large values take up to twice their size in the
/// file.
const DATA: TableDefinition<(u64, u32), &[u8]> = TableDefinition::new("data");
/// With what a page of redb has around it, this fills 64 KiB.
const PART_SIZE: usize = 64 * 1024 - 512;

/// The most memory for what was read, in bytes. An entry goes to memory for good when it is read,
/// so keeping more would not help.
/// Sanderling: raised from 4 MiB to 16 MiB so redb caches multi-MB SPA bundles and B-tree pages
/// across bursts of concurrent subresource reads.
const CACHE_SIZE: usize = 16 * 1024 * 1024;

/// This data structure will be per [`HttpCacheAssignment`]. Currently, we only store HttpCacheAssignment::Public and otherwise return zero.
/// As this data structure stores the state of the cache, no other instance may use the same file.
/// Sanderling: holds only the lightweight in-memory index and pending-delete map so it can be
/// locked briefly without blocking concurrent `Store::read()` calls.
#[derive(MallocSizeOf)]
struct DiskCacheState {
    index: DiskCacheIndex,
    /// The places of entries that are in memory now, and are still to be deleted, with their keys.
    taken: FxHashMap<CacheKey, u64>,
    /// Incremented on `clear()` so in-flight `get()` calls do not queue stale deletes.
    generation: u64,
    cache_assignment: HttpCacheAssignment,
}

/// Changed for Sanderling: what is in the file, so that nothing has to be looked for there.
#[derive(Default, MallocSizeOf)]
struct DiskCacheIndex {
    /// The place in `by_age` and the size.
    entries: FxHashMap<CacheKey, (u64, usize)>,
    by_age: BTreeMap<u64, CacheKey>,
    next_place: u64,
    /// Of all entries together.
    size: usize,
}

impl DiskCacheIndex {
    fn insert(&mut self, key: CacheKey, place: u64, size: usize) {
        self.remove(&key);
        self.entries.insert(key.clone(), (place, size));
        self.by_age.insert(place, key);
        self.next_place = self.next_place.max(place + 1);
        self.size += size;
    }

    fn remove(&mut self, key: &CacheKey) -> Option<(u64, usize)> {
        let (place, size) = self.entries.remove(key)?;
        self.by_age.remove(&place);
        self.size -= size;
        Some((place, size))
    }

    fn remove_oldest(&mut self) -> Option<(CacheKey, u64)> {
        let (place, key) = self.by_age.first_key_value()?;
        let (place, key) = (*place, key.clone());
        self.remove(&key);
        Some((key, place))
    }
}

/// Sanderling: loads the existing cache index using a read-only redb transaction so startup avoids
/// `begin_write()` and synchronous `FlushFileBuffers`. Falls back to a non-durable write
/// transaction only when the tables have not been created yet (brand new cache database).
fn open_index(store: &Store) -> Result<DiskCacheIndex, Error> {
    let mut index = DiskCacheIndex::default();
    let needs_init = {
        let read = store.read()?;
        match (read.open_table(DATA), read.open_table(ENTRIES)) {
            (Ok(_), Ok(entries)) => {
                for entry in entries.iter()? {
                    let (key, entry) = entry?;
                    let (place, size) = entry.value();
                    if let Some(key) = CacheKey::from_text(key.value()) {
                        index.insert(key, place, size as usize);
                    }
                }
                false
            },
            (Err(TableError::TableDoesNotExist(_)), _) |
            (_, Err(TableError::TableDoesNotExist(_))) => true,
            (Err(error), _) | (_, Err(error)) => return Err(error.into()),
        }
    };
    if needs_init {
        let change = store.change()?;
        {
            change.open_table(DATA)?;
            for entry in change.open_table(ENTRIES)?.iter()? {
                let (key, entry) = entry?;
                let (place, size) = entry.value();
                if let Some(key) = CacheKey::from_text(key.value()) {
                    index.insert(key, place, size as usize);
                }
            }
        }
        store.commit_non_durable(change)?;
    }
    Ok(index)
}

#[derive(MallocSizeOf)]
/// A struct representing the disk cache.
pub(crate) struct DiskCache {
    path: PathBuf,
    max_size: usize,
    /// Sanderling: shared directly so concurrent `get()` calls run `store.read()` in parallel.
    #[ignore_malloc_size_of = "Find a better way"]
    store: Arc<Store>,
    /// Sanderling: lightweight in-memory index lock, never held across redb I/O or `.await`.
    state: ParkingLotMutex<DiskCacheState>,
    /// Sanderling: serializes disk write/delete/clear operations without blocking concurrent `get()`.
    #[ignore_malloc_size_of = "Tiny"]
    write_lock: TokioMutex<()>,
}

/// Get the storage path out of `network_http_disk_cache` preference and `temporary_storage` option.
fn storage_dir() -> Option<PathBuf> {
    let disk_storage_path = pref!(network_http_disk_cache);
    match (
        servo_config::opts::get().temporary_storage,
        disk_storage_path.is_empty(),
    ) {
        (false, false) => Some(disk_storage_path.into()),
        (true, true) => {
            let tmp_dir = tempfile::tempdir().unwrap();
            let mut path = tmp_dir.path().to_path_buf();
            path.set_file_name("cache.redb");
            Some(path)
        },
        (true, false) => {
            error!(
                "Temporary storage cannot be set with explicit disk storage path. Disabling http_disk_cache"
            );
            None
        },
        (false, true) => None,
    }
}

impl DiskCache {
    /// Creates a new [`DiskCache`] if the preference if set.
    pub(crate) fn new(
        cache_assignment: HttpCacheAssignment,
    ) -> (Option<Arc<DiskCache>>, MemoryCacheLifecycle) {
        // For private browsing we currently do not want to store any disk cache.
        let disk_cache_path = storage_dir();

        if let Some(disk_cache_path) = disk_cache_path &&
            cache_assignment == HttpCacheAssignment::Public
        {
            let Ok(max_disk_cache_size) = pref!(network_http_disk_cache_size).try_into() else {
                return (None, MemoryCacheLifecycle::empty());
            };

            // Changed for Sanderling: without the file, the browser still starts.
            let opened = Store::open(&disk_cache_path, CACHE_SIZE).and_then(|store| {
                let index = open_index(&store)?;
                Ok((store, index))
            });
            let (store, index) = match opened {
                Ok(opened) => opened,
                Err(error) => {
                    error!("Could not open disk cache: {error}");
                    return (None, MemoryCacheLifecycle::empty());
                },
            };
            let state = DiskCacheState {
                index,
                taken: FxHashMap::default(),
                generation: 0,
                cache_assignment,
            };
            let disk_cache_data = std::sync::Arc::new(DiskCache {
                store,
                state: ParkingLotMutex::new(state),
                write_lock: TokioMutex::new(()),
                path: disk_cache_path,
                max_size: max_disk_cache_size,
            });

            (
                Some(disk_cache_data.clone()),
                MemoryCacheLifecycle {
                    disk_cache: Some(disk_cache_data),
                },
            )
        } else {
            (None, MemoryCacheLifecycle::empty())
        }
    }

    fn read_bytes(&self, place: u64, size: usize) -> Result<Vec<u8>, Error> {
        let data = self.store.read()?.open_table(DATA)?;
        let mut bytes = Vec::with_capacity(size.min(1 << 26));
        for part in data.range((place, 0)..(place + 1, 0))? {
            bytes.extend_from_slice(part?.1.value());
        }
        Ok(bytes)
    }

    fn write_bytes(&self, key: &CacheKey, place: u64, data: &[u8]) -> Result<(), Error> {
        let change = self.store.change()?;
        {
            let mut entries = change.open_table(ENTRIES)?;
            let mut parts = change.open_table(DATA)?;
            let before = entries.insert(&*key.to_text(), (place, data.len() as u64))?;
            if let Some(before) = before {
                let before = before.value().0;
                parts.retain_in((before, 0)..(before + 1, 0), |_, _| false)?;
            }
            for (number, part) in data.chunks(PART_SIZE).enumerate() {
                parts.insert((place, number as u32), part)?;
            }
        }
        // Sanderling: HTTP disk cache is throwaway; skip periodic fsync and checkpoint on shutdown.
        self.store.commit_non_durable(change)
    }

    fn delete_sync(&self, entries: impl IntoIterator<Item = (CacheKey, u64)>) {
        let mut entries = entries.into_iter().peekable();
        if entries.peek().is_none() {
            return;
        }
        let delete = || -> Result<(), Error> {
            let change = self.store.change()?;
            {
                let mut table = change.open_table(ENTRIES)?;
                let mut data = change.open_table(DATA)?;
                for (key, place) in entries {
                    let key_text = key.to_text();
                    // Sanderling: only delete the `ENTRIES` row if it still points to `place`,
                    // preventing a delayed `delete_taken` from clobbering a newer write.
                    let matches_place = table
                        .get(&*key_text)?
                        .is_some_and(|entry| entry.value().0 == place);
                    if matches_place {
                        table.remove(&*key_text)?;
                    }
                    data.retain_in((place, 0)..(place + 1, 0), |_, _| false)?;
                }
            }
            // Sanderling: avoid triggering periodic `StoreSaver` fsyncs for cache eviction/deletes.
            self.store.commit_non_durable(change)
        };
        if let Err(error) = delete() {
            error!("Could not delete disk cache entries: {error}");
        }
    }

    fn clear_store(&self) -> Result<(), Error> {
        let change = self.store.change()?;
        change.delete_table(ENTRIES)?;
        change.delete_table(DATA)?;
        change.open_table(ENTRIES)?;
        change.open_table(DATA)?;
        self.store.commit_now(change)
    }

    async fn flush_taken(self: &Arc<Self>) {
        let _write = self.write_lock.lock().await;
        let taken = std::mem::take(&mut self.state.lock().taken);
        if taken.is_empty() {
            return;
        }
        // Sanderling: offload synchronous redb delete onto Tokio's blocking pool.
        let this = self.clone();
        let _ = tokio::task::spawn_blocking(move || this.delete_sync(taken)).await;
    }

    /// Restores a cache entry from the disk if it exists, and removes it there.
    #[servo_tracing::instrument(skip(self))]
    pub(crate) async fn get(
        self: &Arc<Self>,
        key: CacheKey,
    ) -> Option<Arc<TokioRwLock<Vec<CachedResource>>>> {
        // Sanderling: hold the in-memory index lock only for the HashMap/BTreeMap pop so
        // concurrent subresource fetches run `store.read()` in parallel without serializing.
        let (place, size, generation) = {
            let mut state = self.state.lock();
            let (place, size) = state.index.remove(&key)?;
            (place, size, state.generation)
        };
        // Added for Sanderling, against pages that use the disk to get into the local network.
        // An entry that may not be used is not loaded, and goes.
        if !request_filter::check_kept(key.url()) {
            let _write = self.write_lock.lock().await;
            let this = self.clone();
            let _ = tokio::task::spawn_blocking(move || this.delete_sync([(key, place)])).await;
            return None;
        }
        // Sanderling: offload synchronous redb page reads and `postcard` deserialization onto
        // Tokio's blocking pool so multi-MB cached JS bundles never stall async network workers.
        let this = self.clone();
        let value: Option<Vec<CachedResource>> = tokio::task::spawn_blocking(move || {
            let bytes = {
                let _span = profile_traits::trace_span!("query disk cache").entered();
                this.read_bytes(place, size).ok()?
            };
            let _span = profile_traits::trace_span!("deserialize cache request").entered();
            match postcard::from_bytes(&bytes) {
                Ok(value) => Some(value),
                Err(_) => {
                    error!("Could not deserialize cached resource");
                    None
                },
            }
        })
        .await
        .ok()
        .flatten();
        {
            let mut state = self.state.lock();
            if state.generation == generation && !state.index.entries.contains_key(&key) {
                let should_schedule = state.taken.is_empty();
                state.taken.insert(key, place);
                if should_schedule {
                    let this = self.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(DELETE_AFTER).await;
                        this.flush_taken().await;
                    });
                }
            }
        }
        let value = value?;
        Some(Arc::new(TokioRwLock::new(value)))
    }

    /// Stores a [`CacheEntry`]` to disk.
    #[servo_tracing::instrument(skip(self))]
    pub(crate) async fn store(self: &Arc<Self>, key: CacheKey, entry: CacheEntry) {
        // Added for Sanderling.
        if !request_filter::may_keep(key.url()) {
            return;
        }
        // Sanderling: offload `postcard` serialization and redb writes/evictions onto Tokio's
        // blocking pool so async network workers stay free for HTTP I/O.
        let entry = entry.read_owned().await;
        let Ok(Some(data)) = tokio::task::spawn_blocking(move || {
            let data_to_serialize: Vec<&CachedResource> = entry
                .iter()
                .filter(|cached_resource| cached_resource.may_be_saved())
                .collect();
            match postcard::to_stdvec(&*data_to_serialize) {
                Ok(data) => Some(data),
                Err(_) => {
                    error!("Could not deserialize value");
                    None
                },
            }
        })
        .await
        else {
            return;
        };

        let _write = self.write_lock.lock().await;
        let this = self.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let (place, generation) = {
                let mut state = this.state.lock();
                let place = state.index.next_place;
                state.index.next_place += 1;
                (place, state.generation)
            };
            // This also replaces what was there with the same key.
            match this.write_bytes(&key, place, &data) {
                Ok(()) => {
                    let to_delete = {
                        let mut state = this.state.lock();
                        if state.generation == generation {
                            state.taken.remove(&key);
                            state.index.insert(key, place, data.len());
                        }
                        let mut to_delete = vec![];
                        while this.max_size < state.index.size &&
                            let Some(entry) = state.index.remove_oldest()
                        {
                            to_delete.push(entry);
                        }
                        to_delete
                    };
                    this.delete_sync(to_delete);
                },
                Err(error) => error!("Could not insert cache data: {error}"),
            }
        })
        .await;
    }

    /// Deletes the entries that are in memory, when the browser closes, and saves the rest.
    pub(crate) async fn delete_taken(&self) {
        let _write = self.write_lock.lock().await;
        let taken = std::mem::take(&mut self.state.lock().taken);
        self.delete_sync(taken);
        if let Err(error) = self.store.save() {
            error!("Could not save disk cache: {error}");
        }
        self.store.compact();
    }

    /// Removes every disk-cached entry whose URL has the given origin, for the
    /// Clear-Site-Data `cache` directive.
    pub(crate) async fn delete_for_origin(&self, origin: &ImmutableOrigin) {
        let _write = self.write_lock.lock().await;
        let matching = {
            let mut state = self.state.lock();
            let mut matching: Vec<(CacheKey, u64)> = state
                .index
                .entries
                .iter()
                .filter(|(key, _)| key.url().origin() == *origin)
                .map(|(key, (place, _))| (key.clone(), *place))
                .collect();
            for (key, _) in &matching {
                state.index.remove(key);
            }
            let taken_matching: Vec<(CacheKey, u64)> = state
                .taken
                .iter()
                .filter(|(key, _)| key.url().origin() == *origin)
                .map(|(key, place)| (key.clone(), *place))
                .collect();
            for (key, _) in &taken_matching {
                state.taken.remove(key);
            }
            matching.extend(taken_matching);
            matching
        };
        self.delete_sync(matching);
    }

    /// Clears the disk cache.
    /// Should only be called in sync context and will panic.
    #[servo_tracing::instrument(skip(self))]
    pub(crate) fn clear(&self) {
        let _write = self.write_lock.blocking_lock();
        if let Err(error) = self.clear_store() {
            error!("Could not clear disk cache: {error}");
        }
        let mut state = self.state.lock();
        state.index = DiskCacheIndex::default();
        state.taken.clear();
        state.generation = state.generation.wrapping_add(1);
    }
}
