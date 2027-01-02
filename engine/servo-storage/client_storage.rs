/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
use std::collections::HashMap;
use std::fmt::Debug;
use std::io::ErrorKind;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use std::{fs, thread};

use log::warn;
use net_traits::sites::Sites;
use sanderling_store::redb::{ReadableTable, TableDefinition, WriteTransaction};
use sanderling_store::{Store, earlier, sqlite};
use servo_base::generic_channel::{self, GenericReceiver, GenericSender};
use servo_base::id::{BrowsingContextId, WebViewId};
use servo_url::ImmutableOrigin;
use storage_traits::client_storage::{
    ClientStorageErrorr, ClientStorageThreadHandle, ClientStorageThreadMessage, Mode,
    StorageIdentifier, StorageProxyMap, StorageType,
};
use uuid::Uuid;

use crate::shared::{StoreError, delete_in_memory, make_in_memory};

/// <https://storage.spec.whatwg.org/#storage-quota>
/// The storage quota of a storage shelf is an implementation-defined conservative estimate of the
/// total amount of byttes it can hold. We use 10 GiB per shelf, matching Firefox's documented
/// limit (<https://developer.mozilla.org/en-US/docs/Web/API/Storage_API/Storage_quotas_and_eviction_criteria>).
const STORAGE_SHELF_QUOTA_BYTES: u64 = 10 * 1024 * 1024 * 1024;

trait RegistryEngine {
    type Error: Debug;
    fn create_database(
        &mut self,
        bottle_id: i64,
        name: String,
    ) -> Result<(PathBuf, bool), ClientStorageErrorr<Self::Error>>;
    fn delete_database(
        &mut self,
        bottle_id: i64,
        name: String,
    ) -> Result<(), ClientStorageErrorr<Self::Error>>;
    fn obtain_a_storage_bottle_map(
        &mut self,
        storage_type: StorageType,
        webview: Option<WebViewId>,
        storage_identifier: StorageIdentifier,
        origin: ImmutableOrigin,
        sender: &GenericSender<ClientStorageThreadMessage>,
    ) -> Result<StorageProxyMap, ClientStorageErrorr<Self::Error>>;
    fn persisted(&mut self, origin: ImmutableOrigin) -> Result<bool, String>;
    fn persist(
        &mut self,
        origin: ImmutableOrigin,
        permission_granted: bool,
    ) -> Result<bool, String>;
    fn estimate(&mut self, origin: ImmutableOrigin) -> Result<(u64, u64), String>;
    /// Sanderling: see [`ClientStorageThreadMessage::ListOrigins`].
    fn origins(&self) -> Result<Vec<(String, u64)>, String>;
    /// Sanderling: see [`ClientStorageThreadMessage::FindDatabase`].
    fn find_database(&self, bottle_id: i64, name: &str) -> Result<Option<PathBuf>, String>;
    /// Sanderling: see [`ClientStorageThreadMessage::ForgetCaches`].
    fn forget_caches(&mut self, sites: &Sites) -> Result<(), String>;
    /// Sanderling: see [`ClientStorageThreadMessage::Forget`].
    fn forget(&mut self, sites: &Sites) -> Result<(), String>;
}

/// Local storage shelves: the id of each, and whether it is persistent, by origin.
///
/// <https://storage.spec.whatwg.org/#storage-shelf>
///
/// Sanderling: Servo kept all of this in SQLite, with a table for each term of the specification.
/// But a shelf has one bucket, and a bucket has the same bottles as all others, so their ids can
/// be computed from the one of the shelf.
const SHELVES: TableDefinition<&str, (i64, bool)> = TableDefinition::new("shelves");
/// The paths of databases, by the id of their bottle and their name.
const DATABASES: TableDefinition<(i64, &str), &str> = TableDefinition::new("databases");

/// The most memory for what was read, in bytes.
const CACHE_SIZE: usize = 1024 * 1024;
/// The file that earlier versions used.
const EARLIER_FILE: &str = "reg.sqlite";
/// The ids of session storage shelves start here, those of local ones at 1.
const FIRST_SESSION_SHELF: i64 = 1 << 40;
/// More than there are endpoints.
const BOTTLES_PER_SHELF: i64 = 8;
/// How often to try to delete files, and how long to wait in between.
const DELETE_ATTEMPTS: usize = 10;
const DELETE_PAUSE: Duration = Duration::from_millis(20);

struct RegistryFile {
    store: Arc<Store>,
    /// None if nothing may go to the disk.
    base_dir: Option<PathBuf>,
    /// The ids of the session storage shelves, by browsing context and origin. They end with the
    /// browser.
    session_shelves: HashMap<(String, String), i64>,
}

fn bottle_id(shelf_id: i64, identifier: &StorageIdentifier) -> i64 {
    // These numbers are in files, so they must not change.
    let number = match identifier {
        StorageIdentifier::Caches => 0,
        StorageIdentifier::IndexedDB => 1,
        StorageIdentifier::LocalStorage => 2,
        StorageIdentifier::ServiceWorkerRegistrations => 3,
        StorageIdentifier::SessionStorage => 4,
    };
    shelf_id * BOTTLES_PER_SHELF + number
}

/// The keys of all databases of a shelf.
fn databases_of(shelf_id: i64) -> Range<(i64, &'static str)> {
    let first = shelf_id * BOTTLES_PER_SHELF;
    (first, "")..(first + BOTTLES_PER_SHELF, "")
}

/// The keys of all caches of a shelf. The name is empty, or the site of the tab if they are those
/// that the origin has in frames there.
fn caches_of(shelf_id: i64) -> Range<(i64, &'static str)> {
    let bottle = bottle_id(shelf_id, &StorageIdentifier::Caches);
    (bottle, "")..(bottle + 1, "")
}

/// Whether the caches of an origin in frames of `tab_site` belong to these sites. A single origin
/// that clears its own storage does not clear that of others.
fn are_caches_of(sites: &Sites, origin: &str, tab_site: &str) -> bool {
    sites.contain(origin) ||
        matches!(sites, Sites::All | Sites::Named(_)) && sites.contain(tab_site)
}

/// <https://storage.spec.whatwg.org/#obtain-a-storage-shelf>
///
/// Returns the id of the local storage shelf for the origin.
fn obtain_shelf(change: &WriteTransaction, origin: &str) -> Result<i64, StoreError> {
    let mut shelves = change.open_table(SHELVES)?;
    if let Some(shelf) = shelves.get(origin)? {
        return Ok(shelf.value().0);
    }
    let mut highest = 0;
    for shelf in shelves.iter()? {
        highest = highest.max(shelf?.1.value().0);
    }
    shelves.insert(origin, (highest + 1, false))?;
    Ok(highest + 1)
}

impl RegistryFile {
    fn new(base_dir: PathBuf) -> Result<Self, StoreError> {
        let store = Store::open(&base_dir.join("reg.redb"), CACHE_SIZE)?;
        carry_over(&store, &base_dir.join(EARLIER_FILE))?;
        Self::with(store, Some(base_dir))
    }

    fn memory() -> Result<Self, StoreError> {
        Self::with(Store::in_memory()?, None)
    }

    fn with(store: Arc<Store>, base_dir: Option<PathBuf>) -> Result<Self, StoreError> {
        let change = store.change()?;
        change.open_table(SHELVES)?;
        change.open_table(DATABASES)?;
        store.commit(change)?;
        Ok(Self {
            store,
            base_dir,
            session_shelves: HashMap::new(),
        })
    }

    /// <https://storage.spec.whatwg.org/#obtain-a-local-storage-shelf>
    ///
    /// Returns its id and whether its bucket is persistent.
    fn obtain_local_shelf(&self, origin: &ImmutableOrigin) -> Result<(i64, bool), StoreError> {
        let origin = origin.ascii_serialization();
        let shelves = self.store.read()?.open_table(SHELVES)?;
        if let Some(shelf) = shelves.get(&*origin)? {
            return Ok(shelf.value());
        }
        let change = self.store.change()?;
        let id = obtain_shelf(&change, &origin)?;
        self.store.commit(change)?;
        Ok((id, false))
    }

    /// The same for scripts, which cannot store anything in some documents.
    fn shelf_for_script(&self, origin: &ImmutableOrigin) -> Result<(i64, bool), String> {
        if !origin.is_tuple() {
            return Err("Storage is unavailable for opaque origins".to_owned());
        }
        self.obtain_local_shelf(origin)
            .map_err(|error| error.to_string())
    }

    /// <https://storage.spec.whatwg.org/#storage-usage>
    ///
    /// The storage usage of a storage shelf is an implementation-defined rough estimate of the
    /// amount of bytes used by it.
    ///
    /// This cannot be an exact amount as user agents might, and are encouraged to, use
    /// deduplication, compression, and other techniques that obscure exactly how much bytes a
    /// storage shelf uses.
    ///
    /// Sanderling: `for_page` hides how large the answers of other sites in the caches are.
    fn storage_usage(&self, shelf_id: i64, for_page: bool) -> Result<u64, StoreError> {
        let databases = self.store.read()?.open_table(DATABASES)?;
        let mut usage = 0;
        for database in databases.range(databases_of(shelf_id))? {
            let path = PathBuf::from(database?.1.value());
            // What is in memory has no size, and neither has what is just being deleted.
            usage += directory_size(&path).unwrap_or(0);
            if for_page {
                usage += crate::cache_storage::padding_in(&path);
            }
        }
        Ok(usage)
    }

    /// Returns whether a database is gone.
    fn delete_files(&self, path: &Path) -> bool {
        if self.base_dir.is_none() {
            delete_in_memory(path);
            return true;
        }
        sanderling_store::were_deleted(path);
        // Windows deletes nothing that is still open, and the last work on a database may be about to
        // end.
        for _ in 0..DELETE_ATTEMPTS {
            match fs::remove_dir_all(path) {
                Ok(()) => return true,
                Err(error) if error.kind() == ErrorKind::NotFound => return true,
                Err(error) => warn!("Could not delete {path:?}: {error}"),
            }
            thread::sleep(DELETE_PAUSE);
        }
        false
    }

    fn path_of(&self, bottle_id: i64, name: &str) -> Result<Option<PathBuf>, StoreError> {
        let databases = self.store.read()?.open_table(DATABASES)?;
        let path = databases.get((bottle_id, name))?;
        Ok(path.map(|path| PathBuf::from(path.value())))
    }
}

impl Drop for RegistryFile {
    fn drop(&mut self) {
        if self.base_dir.is_none() {
            let paths = self.store.read().ok().and_then(|read| {
                let databases = read.open_table(DATABASES).ok()?;
                let paths = databases.iter().ok()?.filter_map(Result::ok);
                Some(paths.map(|(_, path)| PathBuf::from(path.value())).collect())
            });
            let paths: Vec<_> = paths.unwrap_or_default();
            for path in paths {
                delete_in_memory(&path);
            }
        } else if let Err(error) = self.store.save() {
            warn!("Could not save the list of databases: {error}");
        }
    }
}

/// Takes over the list of an earlier version. What only the new one has stays, unless the earlier
/// version has deleted it since.
fn carry_over(store: &Arc<Store>, path: &Path) -> Result<(), StoreError> {
    if !earlier::is_due(store, EARLIER_FILE, path)? {
        return Ok(());
    }
    let mut change = store.change()?;
    let result = read_earlier(&change, path);
    let is_damaged = result.as_ref().is_err_and(StoreError::is_damage);
    if let Err(error) = result {
        if !is_damaged {
            return Err(error);
        }
        warn!("Could not take over {path:?}: {error}");
        change = {
            drop(change);
            store.change()?
        };
    }
    earlier::note(&change, EARLIER_FILE, path, is_damaged)?;
    Ok(store.commit_now(change)?)
}

fn read_earlier(change: &WriteTransaction, path: &Path) -> Result<(), StoreError> {
    let old = sqlite::Database::open(path)?;
    let mut sheds = Vec::new();
    old.table("sheds", &["id", "storage_type"])?.each(|row| {
        if row.text(1)? == StorageType::Local.as_str() {
            sheds.push(row.integer(0)?);
        }
        Ok(())
    })?;
    let mut origins = HashMap::new();
    old.table("shelves", &["id", "shed_id", "origin"])?
        .each(|row| {
            if sheds.contains(&row.integer(1)?) {
                origins.insert(row.integer(0)?, row.text(2)?);
            }
            Ok(())
        })?;
    let mut buckets = HashMap::new();
    old.table("buckets", &["id", "shelf_id", "mode"])?
        .each(|row| {
            if let Some(origin) = origins.get(&row.integer(1)?) {
                let is_persistent = row.text(2)? == Mode::Persistent.as_str();
                buckets.insert(row.integer(0)?, (origin.clone(), is_persistent));
            }
            Ok(())
        })?;
    // Only this endpoint makes databases.
    let mut bottles = HashMap::new();
    old.table("bottles", &["id", "bucket_id", "identifier"])?
        .each(|row| {
            if row.text(2)? == StorageIdentifier::IndexedDB.as_str() &&
                let Some((origin, _)) = buckets.get(&row.integer(1)?)
            {
                bottles.insert(row.integer(0)?, origin.clone());
            }
            Ok(())
        })?;
    let mut paths = HashMap::new();
    old.table("directories", &["database_id", "path"])?
        .each(|row| {
            paths.insert(row.integer(0)?, row.text(1)?);
            Ok(())
        })?;
    let mut found = Vec::new();
    old.table("databases", &["id", "bottle_id", "name"])?
        .each(|row| {
            if let Some(origin) = bottles.get(&row.integer(1)?) &&
                let Some(path) = paths.remove(&row.integer(0)?)
            {
                found.push((origin.clone(), row.text(2)?, path));
            }
            Ok(())
        })?;

    for (origin, is_persistent) in buckets.values() {
        let id = obtain_shelf(change, origin)?;
        if *is_persistent {
            change.open_table(SHELVES)?.insert(&**origin, (id, true))?;
        }
    }
    change
        .open_table(DATABASES)?
        .retain(|_, path| Path::new(path).is_dir())?;
    for (origin, name, path) in found {
        let bottle = bottle_id(obtain_shelf(change, &origin)?, &StorageIdentifier::IndexedDB);
        change
            .open_table(DATABASES)?
            .insert((bottle, &*name), &*path)?;
    }
    Ok(())
}

fn directory_size(path: &PathBuf) -> Result<u64, String> {
    let metadata = fs::metadata(path).map_err(|error| error.to_string())?;
    if metadata.is_file() {
        return Ok(metadata.len());
    }

    if !metadata.is_dir() {
        return Ok(0);
    }

    let mut size = 0_u64;
    for entry in fs::read_dir(path).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        size += directory_size(&entry.path())?;
    }
    Ok(size)
}

impl RegistryEngine for RegistryFile {
    type Error = StoreError;

    /// Create a database for the indexedDB endpoint.
    fn create_database(
        &mut self,
        bottle_id: i64,
        name: String,
    ) -> Result<(PathBuf, bool), ClientStorageErrorr<Self::Error>> {
        if let Some(path) = self.path_of(bottle_id, &name)? {
            return Ok((path, false));
        }

        let path = match &self.base_dir {
            Some(base_dir) => {
                let dir = Uuid::new_v4().to_string();
                let cluster = dir.chars().last().unwrap();
                base_dir
                    .join("bottles")
                    .join(cluster.to_string())
                    .join(dir)
            },
            None => make_in_memory()?,
        };
        let path_str = path.to_str().ok_or(StoreError::Damaged("the path"))?;

        if self.base_dir.is_some() {
            std::fs::create_dir_all(&path)
                .map_err(|_| ClientStorageErrorr::DirectoryCreationFailed)?;
        }
        let write = || -> Result<(), StoreError> {
            let change = self.store.change()?;
            change
                .open_table(DATABASES)?
                .insert((bottle_id, &*name), path_str)?;
            Ok(self.store.commit(change)?)
        };
        write()?;
        Ok((path, true))
    }

    /// Delete a database for the indexedDB endpoint.
    fn delete_database(
        &mut self,
        bottle_id: i64,
        name: String,
    ) -> Result<(), ClientStorageErrorr<Self::Error>> {
        let Some(path) = self.path_of(bottle_id, &name)? else {
            return Err(ClientStorageErrorr::DatabaseDoesNotExist);
        };
        let write = || -> Result<(), StoreError> {
            let change = self.store.change()?;
            change.open_table(DATABASES)?.remove((bottle_id, &*name))?;
            Ok(self.store.commit(change)?)
        };
        write()?;

        if self.base_dir.is_none() {
            delete_in_memory(&path);
            return Ok(());
        }
        sanderling_store::were_deleted(&path);
        // Delete the directory on disk.
        std::fs::remove_dir_all(&path).map_err(|_| ClientStorageErrorr::DirectoryDeletionFailed)?;

        Ok(())
    }

    /// <https://storage.spec.whatwg.org/#obtain-a-storage-bottle-map>
    fn obtain_a_storage_bottle_map(
        &mut self,
        storage_type: StorageType,
        webview: Option<WebViewId>,
        storage_identifier: StorageIdentifier,
        origin: ImmutableOrigin,
        sender: &GenericSender<ClientStorageThreadMessage>,
    ) -> Result<StorageProxyMap, ClientStorageErrorr<Self::Error>> {
        // Step 1. Let shed be null.
        // Step 4. Let shelf be the result of running obtain a storage shelf, with shed,
        // environment, and type.
        // Step 5. If shelf is failure, then return failure.
        let shelf_id = match storage_type {
            // Step 2. If type is "local", then set shed to the user agent’s storage shed.
            StorageType::Local => self.obtain_local_shelf(&origin)?.0,
            StorageType::Session => {
                // Step 3: Otherwise:
                // Step 3.1: Assert: type is "session".
                let Some(webview) = webview else {
                    debug_assert!(false, "Session storage is only available on Window.");
                    return Err(ClientStorageErrorr::SessionStorageRequiresWindow);
                };

                // Step 3.2: Set shed to environment’s global object’s associated Document’s
                // node navigable’s traversable navigable’s storage shed.
                // Note: using the browsing context of the webview as the traversable navigable.
                let context = Into::<BrowsingContextId>::into(webview).to_string();
                let next = FIRST_SESSION_SHELF + self.session_shelves.len() as i64;
                *self
                    .session_shelves
                    .entry((context, origin.ascii_serialization().into_owned()))
                    .or_insert(next)
            },
        };

        // Step 6. Let bucket be shelf’s bucket map["default"].
        // Step 7. Let bottle be bucket’s bottle map[identifier].

        // Step 8. Let proxyMap be a new storage proxy map whose backing map is bottle’s map.
        // Step 9. Append proxyMap to bottle’s proxy map reference set.
        // Step 10. Return proxyMap.
        Ok(StorageProxyMap {
            bottle_id: bottle_id(shelf_id, &storage_identifier),
            handle: ClientStorageThreadHandle::new(sender.clone()),
        })
    }

    /// <https://storage.spec.whatwg.org/#dom-storagemanager-persisted>
    fn persisted(&mut self, origin: ImmutableOrigin) -> Result<bool, String> {
        // Let shelf be the result of running obtain a local storage shelf with this’s relevant
        // settings object.
        // Let persisted be true if shelf’s bucket map["default"]'s mode is "persistent";
        // otherwise false.
        Ok(self.shelf_for_script(&origin)?.1)
    }

    /// <https://storage.spec.whatwg.org/#dom-storagemanager-persist>
    fn persist(
        &mut self,
        origin: ImmutableOrigin,
        permission_granted: bool,
    ) -> Result<bool, String> {
        // Let shelf be the result of running obtain a local storage shelf with this’s relevant
        // settings object.
        // Let bucket be shelf’s bucket map["default"].
        // Let persisted be true if bucket’s mode is "persistent"; otherwise false.
        let (id, persisted) = self.shelf_for_script(&origin)?;

        // If persisted is false and permission is "granted", then:
        // Set bucket’s mode to "persistent".
        // If there was no internal error, then set persisted to true.
        if persisted || !permission_granted {
            return Ok(persisted);
        }
        let write = || -> Result<(), StoreError> {
            let change = self.store.change()?;
            change
                .open_table(SHELVES)?
                .insert(&*origin.ascii_serialization(), (id, true))?;
            Ok(self.store.commit(change)?)
        };
        Ok(write().is_ok())
    }

    /// <https://storage.spec.whatwg.org/#dom-storagemanager-estimate>
    fn estimate(&mut self, origin: ImmutableOrigin) -> Result<(u64, u64), String> {
        // Let shelf be the result of running obtain a local storage shelf with this’s relevant
        // settings object.
        let (id, _) = self.shelf_for_script(&origin)?;
        // Let usage be storage usage for shelf.
        let usage = self.storage_usage(id, true).map_err(|error| error.to_string())?;
        // Let quota be storage quota for shelf.
        Ok((usage, STORAGE_SHELF_QUOTA_BYTES))
    }

    fn origins(&self) -> Result<Vec<(String, u64)>, String> {
        let list = || -> Result<_, StoreError> {
            let read = self.store.read()?;
            let databases = read.open_table(DATABASES)?;
            let mut origins = Vec::new();
            for shelf in read.open_table(SHELVES)?.iter()? {
                let (origin, shelf) = shelf?;
                let (id, _) = shelf.value();
                // A site that only asked how much room there is has a shelf without anything on it.
                if databases.range(databases_of(id))?.next().is_some() {
                    origins.push((origin.value().to_owned(), self.storage_usage(id, false)?));
                }
            }
            Ok(origins)
        };
        list().map_err(|error| error.to_string())
    }

    fn find_database(&self, bottle_id: i64, name: &str) -> Result<Option<PathBuf>, String> {
        self.path_of(bottle_id, name)
            .map_err(|error| error.to_string())
    }

    fn forget_caches(&mut self, sites: &Sites) -> Result<(), String> {
        let forget = || -> Result<bool, StoreError> {
            let change = self.store.change()?;
            let mut is_deleted = true;
            {
                let mut databases = change.open_table(DATABASES)?;
                for shelf in change.open_table(SHELVES)?.iter()? {
                    let (origin, shelf) = shelf?;
                    let caches = caches_of(shelf.value().0);
                    databases.retain_in(caches, |(_, tab_site), path| {
                        if !are_caches_of(sites, origin.value(), tab_site) {
                            return true;
                        }
                        let is_gone = self.delete_files(Path::new(path));
                        is_deleted &= is_gone;
                        !is_gone
                    })?;
                }
            }
            self.store.commit_now(change)?;
            Ok(is_deleted)
        };
        match forget() {
            Ok(true) => Ok(()),
            Ok(false) => Err("Some caches are still in use".to_owned()),
            Err(error) => Err(error.to_string()),
        }
    }

    fn forget(&mut self, sites: &Sites) -> Result<(), String> {
        let forget = || -> Result<bool, StoreError> {
            let change = self.store.change()?;
            let mut is_deleted = true;
            {
                let mut shelves = change.open_table(SHELVES)?;
                let mut databases = change.open_table(DATABASES)?;
                let mut found = Vec::new();
                for shelf in shelves.iter()? {
                    let (origin, shelf) = shelf?;
                    if sites.contain(origin.value()) {
                        found.push((origin.value().to_owned(), shelf.value().0));
                    }
                }
                for (origin, id) in found {
                    // Not the caches: a page can have made new ones since they were deleted.
                    let but_caches = caches_of(id).end..databases_of(id).end;
                    databases.retain_in(but_caches.clone(), |_, path| {
                        !self.delete_files(Path::new(path))
                    })?;
                    // What could not be deleted stays in the list, so that the user can try again.
                    if databases.range(but_caches)?.next().is_some() {
                        is_deleted = false;
                    } else if databases.range(databases_of(id))?.next().is_none() {
                        shelves.remove(&*origin)?;
                    }
                }
            }
            self.store.commit_now(change)?;
            Ok(is_deleted)
        };
        let is_deleted = forget().map_err(|error| error.to_string())?;
        if let Some(base_dir) = &self.base_dir {
            // This one names the sites too.
            earlier::delete(&base_dir.join(EARLIER_FILE));
        }
        if is_deleted {
            Ok(())
        } else {
            Err("Some databases are still in use".to_owned())
        }
    }
}

pub trait ClientStorageThreadFactory {
    fn new(config_dir: Option<PathBuf>, temporary_storage: bool) -> Self;
}

impl ClientStorageThreadFactory for ClientStorageThreadHandle {
    fn new(config_dir: Option<PathBuf>, temporary_storage: bool) -> ClientStorageThreadHandle {
        let (generic_sender, generic_receiver) = generic_channel::channel().unwrap();
        let mut temp_dir: Option<tempfile::TempDir> = None;
        // Sanderling: without a configuration folder nothing goes to the disk. It went to a temporary
        // folder, which stays behind if the browser is stopped.
        let storage_dir = config_dir.map(|config_dir| {
            let base_dir = config_dir.join("clientstorage");
            let storage_dir = if temporary_storage {
                let tmp_base = base_dir.join("temporary");
                std::fs::create_dir_all(&tmp_base).unwrap();
                let tmp_dir = tempfile::tempdir_in(tmp_base).unwrap();
                let path = tmp_dir.path().to_path_buf();
                temp_dir = Some(tmp_dir);
                path
            } else {
                base_dir.join("default_v1")
            };
            std::fs::create_dir_all(&storage_dir)
                .expect("Failed to create ClientStorage storage directory");
            storage_dir
        });
        let sender_clone = generic_sender.clone();
        thread::Builder::new()
            .name("ClientStorageThread".to_owned())
            .spawn(move || {
                // Keep temp_dir alive while the thread runs.
                // Sanderling: `let _ =` did not move it here, so the folder was gone before it was
                // used, and databases went to the folder that the browser was started from.
                let temp_dir = temp_dir;
                let engine = match storage_dir {
                    Some(storage_dir) => RegistryFile::new(storage_dir).unwrap_or_else(|error| {
                        warn!(
                            "Failed to initialize ClientStorage engine into storage dir: {error:?}"
                        );
                        RegistryFile::memory().unwrap()
                    }),
                    None => RegistryFile::memory().unwrap(),
                };
                let exit_sender =
                    ClientStorageThread::new(sender_clone, generic_receiver, engine).start();
                // Answer only once the folder is deleted, because the browser may end right after.
                drop(temp_dir);
                if let Some(exit_sender) = exit_sender {
                    let _ = exit_sender.send(());
                }
            })
            .expect("Thread spawning failed");

        ClientStorageThreadHandle::new(generic_sender)
    }
}

struct ClientStorageThread<E: RegistryEngine> {
    receiver: GenericReceiver<ClientStorageThreadMessage>,
    sender: GenericSender<ClientStorageThreadMessage>,
    engine: E,
}

impl<E> ClientStorageThread<E>
where
    E: RegistryEngine,
{
    pub fn new(
        sender: GenericSender<ClientStorageThreadMessage>,
        receiver: GenericReceiver<ClientStorageThreadMessage>,
        engine: E,
    ) -> ClientStorageThread<E> {
        ClientStorageThread {
            sender,
            receiver,
            engine,
        }
    }

    /// Returns whom to tell when everything is cleaned up.
    pub fn start(mut self) -> Option<GenericSender<()>> {
        while let Ok(message) = self.receiver.recv() {
            match message {
                ClientStorageThreadMessage::ObtainBottleMap {
                    storage_type,
                    storage_identifier,
                    webview,
                    origin,
                    sender,
                } => {
                    let result = self.engine.obtain_a_storage_bottle_map(
                        storage_type,
                        webview,
                        storage_identifier,
                        origin,
                        &self.sender,
                    );
                    let _ = sender.send(result.map_err(|e| format!("{:?}", e)));
                },
                ClientStorageThreadMessage::CreateDatabase {
                    bottle_id,
                    name,
                    sender,
                } => {
                    let result = self.engine.create_database(bottle_id, name);
                    let _ = sender.send(result.map_err(|e| format!("{:?}", e)));
                },
                ClientStorageThreadMessage::DeleteDatabase {
                    bottle_id,
                    name,
                    sender,
                } => {
                    let result = self.engine.delete_database(bottle_id, name);
                    let _ = sender.send(result.map_err(|e| format!("{:?}", e)));
                },
                ClientStorageThreadMessage::FindDatabase {
                    bottle_id,
                    name,
                    sender,
                } => {
                    match self.engine.find_database(bottle_id, &name) {
                        Ok(path) => {
                            let _ = sender.send(path);
                        },
                        // Without an answer, so that it does not look as if there were none.
                        Err(error) => warn!("Could not look for a database: {error}"),
                    }
                },
                ClientStorageThreadMessage::ForgetCaches(sender, sites) => {
                    let result = self.engine.forget_caches(&sites);
                    if let Err(error) = &result {
                        warn!("Could not delete caches: {error}");
                    }
                    let _ = sender.send(result.is_ok());
                },
                ClientStorageThreadMessage::Persisted { origin, sender } => {
                    let _ = sender.send(self.engine.persisted(origin));
                },
                ClientStorageThreadMessage::Persist {
                    origin,
                    permission_granted,
                    sender,
                } => {
                    let _ = sender.send(self.engine.persist(origin, permission_granted));
                },
                ClientStorageThreadMessage::Estimate { origin, sender } => {
                    let _ = sender.send(self.engine.estimate(origin));
                },
                ClientStorageThreadMessage::ListOrigins(sender) => {
                    let origins = self.engine.origins().unwrap_or_else(|error| {
                        warn!("Could not list what sites have stored: {error}");
                        Vec::new()
                    });
                    let _ = sender.send(origins);
                },
                ClientStorageThreadMessage::Forget(sender, sites) => {
                    let result = self.engine.forget(&sites);
                    if let Err(error) = &result {
                        warn!("Could not delete what sites have stored: {error}");
                    }
                    let _ = sender.send(result.is_ok());
                },
                ClientStorageThreadMessage::Exit(sender) => {
                    return Some(sender);
                },
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{ClientStorageThreadFactory, ClientStorageThreadHandle};

    /// <https://github.com/servo/servo/issues/49656>
    #[test]
    fn test_client_tmp_cleanup_with_config_dir() {
        let tmp_config_dir = tempfile::tempdir().unwrap();
        let config_dir = tmp_config_dir.path();

        let handle = <ClientStorageThreadHandle as ClientStorageThreadFactory>::new(
            Some(config_dir.to_path_buf()),
            true,
        );
        let (sender, receiver) = servo_base::generic_channel::channel().unwrap();
        servo_base::generic_channel::GenericSender::from(handle)
            .send(storage_traits::client_storage::ClientStorageThreadMessage::Exit(sender))
            .unwrap();
        receiver.recv().unwrap();

        // Check if temp dir is cleared.
        let mut entries = fs::read_dir(config_dir.join("clientstorage").join("temporary")).unwrap();
        assert!(entries.next().is_none());
    }
}
