/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
use std::cell::Cell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use log::{info, warn};
use malloc_size_of::{MallocSizeOf, MallocSizeOfOps};
use sanderling_store::redb::{ReadableTable, WriteTransaction};
use sanderling_store::{Store, earlier as earlier_files};
use servo_base::threadpool::ThreadPool;
use storage_traits::indexeddb::{
    AsyncOperation, AsyncReadOnlyOperation, AsyncReadWriteOperation, AsyncSchemaOperation,
    BackendError, BackendResult, CreateObjectResult, CursorDirection, CursorStep, IndexKeys,
    IndexedDBIndex, IndexedDBKeyRange, IndexedDBKeyType, IndexedDBRecord, IndexedDBTxnMode, KeyPath, PutItemResult,
};

use crate::indexeddb::engines::{KvsEngine, KvsOperation, KvsTransaction};
use crate::indexeddb::{IndexedDBDescription, backend_error_from_store_error};
use crate::shared::{StoreError, open_in_memory};

mod earlier;
mod encoding;
mod query;
mod tables;

use query::{Found, Part, Source, select};
use tables::{Index, ObjectStore, ReadTables, Tables, VERSION, WriteTables};

/// The most memory that a database takes for what it has read, in bytes.
const CACHE_SIZE: usize = 8 * 1024 * 1024;

/// The file that earlier versions used.
const EARLIER_FILE: &str = "indexeddb.sqlite";

/// Sanderling: Servo used SQLite, opened a connection for every batch of requests and let it commit
/// each statement by itself, so an aborted transaction kept its changes. This one uses redb. All
/// changes of a page's transaction are in one transaction of redb, which lasts as long. This is
/// possible because the manager runs one `readwrite` or `versionchange` transaction at a time.
/// `readonly` transactions see what was committed before they began to read.
pub struct RedbEngine {
    store: Arc<Store>,
    /// The transaction that has changes which are not committed yet, and which one of the page it
    /// belongs to.
    writer: Arc<Mutex<Option<(u64, WriteTransaction)>>>,
    /// Why the open transaction cannot be committed, if a change to the object stores or indexes
    /// failed. Script hears of it too, but may have asked for the commit by then.
    failure: Arc<Mutex<Option<BackendError>>>,
    /// The transaction of the page that `writer` belongs to.
    open_transaction: Cell<Option<u64>>,
    /// Whether that transaction can change which object stores and indexes there are.
    is_upgrade: Cell<bool>,
    read_pool: Arc<ThreadPool>,
    write_pool: Arc<ThreadPool>,
    created_db_path: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn decode_key(bytes: &[u8]) -> BackendResult<IndexedDBKeyType> {
    encoding::deserialize(bytes)
        .ok_or_else(|| BackendError::DbErr("A key in the database is damaged".to_owned()))
}

/// Changes something in the open transaction, or in one of its own if there is none.
fn write<T>(
    store: &Arc<Store>,
    writer: &Mutex<Option<(u64, WriteTransaction)>>,
    write: impl FnOnce(&mut WriteTables<'_>) -> Result<T, StoreError>,
) -> Result<T, StoreError> {
    let writer = lock(writer);
    if let Some((_, transaction)) = &*writer {
        return write(&mut tables::to_write(transaction)?);
    }
    let transaction = store.change()?;
    let result = write(&mut tables::to_write(&transaction)?)?;
    store.commit(transaction)?;
    Ok(result)
}

impl RedbEngine {
    // TODO: intake dual pools
    pub fn new(
        path: PathBuf,
        created: bool,
        db_info: &IndexedDBDescription,
        pool: Arc<ThreadPool>,
    ) -> Result<Self, StoreError> {
        let mut created = created;
        let store = match open_in_memory(&path) {
            Some(store) => store?,
            None => Store::open(&path.join("indexeddb.redb"), CACHE_SIZE)?,
        };
        if !store.is_in_memory() {
            created |= !Self::carry_over(&store, &path.join(EARLIER_FILE))?;
        }
        if !tables::are_there(&store.read()?)? {
            info!("Initializing indexeddb database {db_info:?} at {path:?}");
            // Either all tables are there or none, should the browser stop here.
            let transaction = store.change()?;
            // From https://w3c.github.io/IndexedDB/#database-version:
            // "When a database is first created, its version is 0 (zero)."
            tables::to_write(&transaction)?
                .all
                .numbers
                .insert(VERSION, 0)?;
            store.commit(transaction)?;
        }

        Ok(Self {
            store,
            writer: Default::default(),
            failure: Default::default(),
            open_transaction: Default::default(),
            is_upgrade: Default::default(),
            read_pool: pool.clone(),
            write_pool: pool,
            created_db_path: created,
        })
    }

    /// Takes over the file of an earlier version. Returns false if it is damaged, so that the
    /// database starts empty.
    fn carry_over(store: &Arc<Store>, path: &Path) -> Result<bool, StoreError> {
        if !earlier_files::is_due(store, EARLIER_FILE, path)? {
            return Ok(true);
        }
        let mut transaction = store.change()?;
        let mut is_whole = true;
        if let Err(error) = earlier::carry_over(&transaction, path) {
            // It may work the next time.
            if !error.is_damage() {
                return Err(error);
            }
            warn!("Could not take over {path:?}: {error}");
            transaction = {
                drop(transaction);
                store.change()?
            };
            is_whole = false;
        }
        earlier_files::note(&transaction, EARLIER_FILE, path, !is_whole)?;
        store.commit_now(transaction)?;
        Ok(is_whole || tables::are_there(&store.read()?)?)
    }

    pub(crate) fn is_in_memory(&self) -> bool {
        self.store.is_in_memory()
    }

    /// Returns whether the physical db was created as part of `new`.
    pub(crate) fn created_db_path(&self) -> bool {
        self.created_db_path
    }

    fn tables_to_read(store: &Store) -> Result<ReadTables, StoreError> {
        tables::to_read(&store.read()?)
    }

    fn write<T>(
        &self,
        change: impl FnOnce(&mut WriteTables<'_>) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        write(&self.store, &self.writer, change)
    }

    /// Reads which object stores there are and the like. Does not wait for requests that change
    /// records.
    fn read<T>(&self, read: impl FnOnce(&dyn ReadMetadata) -> Result<T, StoreError>) -> Result<T, StoreError> {
        if self.is_upgrade.get() {
            return self.write(|tables| read(&tables.all));
        }
        read(&Self::tables_to_read(&self.store)?)
    }

    fn put_item(
        tables: &mut WriteTables<'_>,
        store: &ObjectStore,
        key: IndexedDBKeyType,
        value: &[u8],
        should_overwrite: bool,
        key_generator_current_number: Option<i64>,
        index_keys: Vec<IndexKeys>,
    ) -> Result<PutItemResult, StoreError> {
        let serialized_key: Vec<u8> = encoding::serialize(&key);
        let record = (store.id, &serialized_key[..]);
        let exists = tables.all.records.get(record)?.is_some();
        if exists && !should_overwrite {
            return Ok(PutItemResult::CannotOverwrite);
        }

        let indexes = tables.all.indexes_of(store.id)?;
        let mut entries = Vec::new();
        for IndexKeys { index_name, keys } in &index_keys {
            // Script knows the same indexes, as it sends its requests in order.
            let Some(index) = indexes.iter().find(|index| index.name == *index_name) else {
                continue;
            };
            for key in keys {
                let value = encoding::serialize(key);
                if index.unique && Self::is_taken(tables, index.id, &value, &serialized_key)? {
                    return Ok(PutItemResult::CannotOverwrite);
                }
                entries.push((index.id, value));
            }
        }

        if exists && !indexes.is_empty() {
            let only = IndexedDBKeyRange::only(key.clone());
            Self::delete_entries(tables, store.id, &Part::of(&only))?;
        }
        tables.all.records.insert(record, value)?;
        for (index_id, value) in entries {
            tables.put_entry(store.id, index_id, &value, &serialized_key)?;
        }

        if let Some(next) = key_generator_current_number {
            // Another transaction may have used higher numbers since script read this one.
            let mut store = tables.all.store(&store.name)?;
            if next > store.next_key {
                store.next_key = next;
                tables.put_store(&store)?;
            }
        }
        Ok(PutItemResult::Key(key))
    }

    /// Whether another record has this key in the index.
    fn is_taken(
        tables: &WriteTables<'_>,
        index_id: u32,
        value: &[u8],
        primary_key: &[u8],
    ) -> Result<bool, StoreError> {
        let from = (index_id, value, &[][..]);
        for entry in tables.all.entries.range(from..)? {
            let (entry, _) = entry?;
            let (other_index, other_value, other_key) = entry.value();
            if other_index != index_id || other_value != value {
                break;
            }
            if other_key != primary_key {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Adds records to an index that was made after them.
    fn fill_index(
        tables: &mut WriteTables<'_>,
        store: &ObjectStore,
        index_name: &str,
        records: Vec<(IndexedDBKeyType, Vec<IndexedDBKeyType>)>,
    ) -> BackendResult<()> {
        let index = tables
            .all
            .index(store.id, index_name)
            .and_then(|index| index.ok_or(StoreError::NotFound))
            .map_err(backend_error_from_store_error)?;
        for (primary_key, keys) in records {
            let primary_key = encoding::serialize(&primary_key);
            for key in keys {
                let value = encoding::serialize(&key);
                if index.unique &&
                    Self::is_taken(tables, index.id, &value, &primary_key)
                        .map_err(backend_error_from_store_error)?
                {
                    return Err(BackendError::Constraint);
                }
                tables
                    .put_entry(store.id, index.id, &value, &primary_key)
                    .map_err(backend_error_from_store_error)?;
            }
        }
        Ok(())
    }

    /// Deletes what the indexes have about these records.
    fn delete_entries(
        tables: &mut WriteTables<'_>,
        store_id: u32,
        part: &Part,
    ) -> Result<(), StoreError> {
        let range = part.of_records(store_id);
        let from = (range.start.0, range.start.1, 0, &[][..]);
        let to = (range.end.0, range.end.1, 0, &[][..]);
        if from >= to {
            return Ok(());
        }
        let entries = &mut tables.all.entries;
        let mut result = Ok(());
        tables
            .record_entries
            .retain_in(from..to, |(_, primary_key, index, value), ()| {
                if result.is_ok() {
                    result = entries.remove((index, value, primary_key)).map(|_| ());
                }
                false
            })?;
        Ok(result?)
    }

    fn delete_item(
        tables: &mut WriteTables<'_>,
        store: &ObjectStore,
        key_range: &IndexedDBKeyRange,
    ) -> Result<(), StoreError> {
        Self::delete_part(tables, store.id, &Part::of(key_range))
    }

    fn delete_part(
        tables: &mut WriteTables<'_>,
        store_id: u32,
        part: &Part,
    ) -> Result<(), StoreError> {
        Self::delete_entries(tables, store_id, part)?;
        let range = part.of_records(store_id);
        if range.start < range.end {
            tables.all.records.retain_in(range, |_, _| false)?;
        }
        Ok(())
    }

    fn clear(tables: &mut WriteTables<'_>, store: &ObjectStore) -> Result<(), StoreError> {
        Self::delete_part(tables, store.id, &Part::of(&IndexedDBKeyRange::default()))
    }

    fn create_store(
        tables: &mut WriteTables<'_>,
        store_name: &str,
        key_path: Option<KeyPath>,
        auto_increment: bool,
    ) -> Result<CreateObjectResult, StoreError> {
        if tables.all.stores.get(store_name)?.is_some() {
            // Store already exists
            return Ok(CreateObjectResult::AlreadyExists);
        }
        let store = ObjectStore {
            id: tables.next_id()?,
            name: store_name.to_owned(),
            key_path,
            next_key: auto_increment.into(),
        };
        tables.put_store(&store)?;
        Ok(CreateObjectResult::Created)
    }

    fn delete_store(tables: &mut WriteTables<'_>, store_name: &str) -> Result<(), StoreError> {
        // https://www.w3.org/TR/IndexedDB-3/#dom-idbdatabase-deleteobjectstore
        // Step 7. Destroy store.
        let store = tables.all.store(store_name)?;
        Self::clear(tables, &store)?;
        tables
            .all
            .indexes
            .retain_in((store.id, "")..(store.id + 1, ""), |_, _| false)?;
        tables.all.stores.remove(store_name)?;
        Ok(())
    }

    fn rename_store(
        tables: &mut WriteTables<'_>,
        store_name: &str,
        new_name: String,
    ) -> Result<(), StoreError> {
        let mut store = tables.all.store(store_name)?;
        if new_name != store_name && tables.all.stores.get(&*new_name)?.is_some() {
            return Err(StoreError::Damaged("two object stores with one name"));
        }
        tables.all.stores.remove(store_name)?;
        store.name = new_name;
        tables.put_store(&store)
    }

    fn create_index(
        tables: &mut WriteTables<'_>,
        store_name: &str,
        index_name: String,
        key_path: KeyPath,
        unique: bool,
        multi_entry: bool,
    ) -> Result<CreateObjectResult, StoreError> {
        let store = tables.all.store(store_name)?;
        if tables.all.index(store.id, &index_name)?.is_some() {
            return Ok(CreateObjectResult::AlreadyExists);
        }
        let index = Index {
            id: tables.next_id()?,
            name: index_name,
            key_path,
            unique,
            multi_entry,
        };
        tables.put_index(store.id, &index)?;
        Ok(CreateObjectResult::Created)
    }

    fn rename_index(
        tables: &mut WriteTables<'_>,
        store_name: &str,
        index_name: &str,
        new_name: String,
    ) -> Result<(), StoreError> {
        let store = tables.all.store(store_name)?;
        // Rename the index if it exists
        let Some(mut index) = tables.all.index(store.id, index_name)? else {
            return Ok(());
        };
        if new_name != index_name && tables.all.index(store.id, &new_name)?.is_some() {
            return Err(StoreError::Damaged("two indexes with one name"));
        }
        tables.all.indexes.remove((store.id, index_name))?;
        index.name = new_name;
        tables.put_index(store.id, &index)
    }

    fn delete_index(
        tables: &mut WriteTables<'_>,
        store_name: &str,
        index_name: &str,
    ) -> Result<(), StoreError> {
        let store = tables.all.store(store_name)?;
        // Delete the index if it exists
        let Some(index) = tables.all.index(store.id, index_name)? else {
            return Ok(());
        };
        let record_entries = &mut tables.record_entries;
        let mut result = Ok(());
        tables.all.entries.retain_in(
            (index.id, &[][..], &[][..])..(index.id + 1, &[][..], &[][..]),
            |(_, value, primary_key), ()| {
                if result.is_ok() {
                    let entry = (store.id, primary_key, index.id, value);
                    result = record_entries.remove(entry).map(|_| ());
                }
                false
            },
        )?;
        result?;
        tables.all.indexes.remove((store.id, index_name))?;
        Ok(())
    }

    fn run_requests(
        transaction: &WriteTransaction,
        requests: VecDeque<KvsOperation>,
        failure: &Mutex<Option<BackendError>>,
    ) {
        let mut tables = match tables::to_write(transaction) {
            Ok(tables) => tables,
            Err(error) => return notify_all(requests, error),
        };
        for request in requests {
            Self::run_request(&mut tables, request, failure);
        }
    }

    fn run_request(
        tables: &mut WriteTables<'_>,
        request: KvsOperation,
        failure: &Mutex<Option<BackendError>>,
    ) {
        let KvsOperation {
            store_name,
            operation,
        } = request;
        if let AsyncOperation::Schema(AsyncSchemaOperation::CreateObjectStore {
            callback,
            key_path,
            auto_increment,
        }) = operation
        {
            if let Err(error) = Self::create_store(tables, &store_name, key_path, auto_increment) {
                let error = backend_error_from_store_error(error);
                lock(failure).get_or_insert(error.clone());
                let _ = callback.send(error);
            }
            return;
        }

        let store = match tables.all.store(&store_name) {
            Ok(store) => store,
            Err(error) => return operation.notify_error(store_error(error)),
        };
        match operation {
            AsyncOperation::ReadOnly(operation) => Self::run_read(&tables.all, &store, operation),
            AsyncOperation::ReadWrite(operation) => Self::run_write(tables, &store, operation),
            AsyncOperation::Schema(operation) => {
                Self::run_schema_change(tables, &store, operation, failure)
            },
        }
    }

    fn run_read<N, S, I, R, E>(
        tables: &Tables<N, S, I, R, E>,
        store: &ObjectStore,
        operation: AsyncReadOnlyOperation,
    ) where
        S: ReadableTable<&'static str, (u32, Option<&'static [u8]>, i64)>,
        I: ReadableTable<(u32, &'static str), (u32, &'static [u8], bool, bool)>,
        R: ReadableTable<(u32, &'static [u8]), &'static [u8]>,
        E: ReadableTable<(u32, &'static [u8], &'static [u8]), ()>,
    {
        // The object store, or the index of it, that a request reads from.
        let source = |index: Option<&str>| {
            Ok(match index {
                Some(name) => {
                    let index = tables.index(store.id, name)?;
                    Source::Index(index.ok_or(StoreError::NotFound)?.id, store.id)
                },
                None => Source::Store(store.id),
            })
        };
        let find_all = |index: Option<String>,
                        range: &IndexedDBKeyRange,
                        count: Option<u32>,
                        direction,
                        with_data| {
            let from = CursorStep::from_the_end(direction);
            let count = count.unwrap_or(0);
            source(index.as_deref())
                .and_then(|source| select(tables, source, range, Some(&from), count, with_data))
                .map_err(backend_error_from_store_error)
        };
        let find = |index, range: &IndexedDBKeyRange, with_data| {
            find_all(index, range, Some(1), CursorDirection::Next, with_data)
        };
        let to_record = |found: Found| {
            Ok(IndexedDBRecord {
                key: decode_key(&found.key)?,
                primary_key: decode_key(&found.primary_key)?,
                value: found.data,
            })
        };
        match operation {
            AsyncReadOnlyOperation::GetItem {
                callback,
                index,
                key_range,
            } => {
                let _ = callback.send(
                    find(index, &key_range, true)
                        .map(|found| found.into_iter().next().map(|found| found.data)),
                );
            },
            AsyncReadOnlyOperation::GetKey {
                callback,
                index,
                key_range,
            } => {
                let _ = callback.send(find(index, &key_range, false).and_then(|found| {
                    found
                        .first()
                        .map(|found| decode_key(&found.primary_key))
                        .transpose()
                }));
            },
            AsyncReadOnlyOperation::GetAllKeys {
                callback,
                index,
                key_range,
                count,
                direction,
            } => {
                let found = find_all(index, &key_range, count, direction, false);
                let _ = callback.send(found.and_then(|found| {
                    found
                        .iter()
                        .map(|found| decode_key(&found.primary_key))
                        .collect()
                }));
            },
            AsyncReadOnlyOperation::GetAllItems {
                callback,
                index,
                key_range,
                count,
                direction,
            } => {
                let _ = callback.send(
                    find_all(index, &key_range, count, direction, true)
                        .map(|found| found.into_iter().map(|found| found.data).collect()),
                );
            },
            AsyncReadOnlyOperation::GetAllRecords {
                callback,
                index,
                key_range,
                count,
                direction,
            } => {
                let found = find_all(index, &key_range, count, direction, true);
                let _ = callback
                    .send(found.and_then(|found| found.into_iter().map(to_record).collect()));
            },
            AsyncReadOnlyOperation::Count {
                callback,
                index,
                key_range,
            } => {
                let _ = callback.send(
                    source(index.as_deref())
                        .and_then(|source| query::count(tables, source, &key_range))
                        .map_err(backend_error_from_store_error),
                );
            },
            AsyncReadOnlyOperation::Iterate {
                callback,
                index,
                key_range,
                step,
            } => {
                let found = source(index.as_deref())
                    .and_then(|source| {
                        select(
                            tables,
                            source,
                            &key_range,
                            Some(&step),
                            1,
                            !step.key_only,
                        )
                    })
                    .map_err(backend_error_from_store_error);
                let _ = callback
                    .send(found.and_then(|found| found.into_iter().map(to_record).collect()));
            },
        }
    }

    fn run_write(
        tables: &mut WriteTables<'_>,
        store: &ObjectStore,
        operation: AsyncReadWriteOperation,
    ) {
        match operation {
            AsyncReadWriteOperation::PutItem {
                callback,
                key,
                value,
                should_overwrite,
                key_generator_current_number,
                index_keys,
            } => {
                let (key, key_generator_current_number) = match key {
                    Some(key) => (key, key_generator_current_number),
                    None => {
                        if store.next_key == 0 {
                            if let Err(error) = callback.send(Err(BackendError::DbErr(
                                "Missing key for PutItem request".to_string(),
                            ))) {
                                warn!("Failed to send PutItem missing key error: {error:?}");
                            }
                            return;
                        }
                        let Some(next_key_generator_current_number) =
                            store.next_key.checked_add(1)
                        else {
                            if let Err(error) = callback.send(Err(BackendError::DbErr(
                                "Key generator overflow".to_string(),
                            ))) {
                                warn!(
                                    "Failed to send PutItem key generator overflow error: {error:?}"
                                );
                            }
                            return;
                        };
                        (
                            IndexedDBKeyType::Number(store.next_key as f64),
                            Some(next_key_generator_current_number),
                        )
                    },
                };
                let _ = callback.send(
                    Self::put_item(
                        tables,
                        store,
                        key,
                        &value,
                        should_overwrite,
                        key_generator_current_number,
                        index_keys,
                    )
                    .map_err(backend_error_from_store_error),
                );
            },
            AsyncReadWriteOperation::RemoveItem {
                callback,
                key_range,
            } => {
                let _ = callback.send(
                    Self::delete_item(tables, store, &key_range)
                        .map_err(backend_error_from_store_error),
                );
            },
            AsyncReadWriteOperation::Clear(callback) => {
                let _ = callback
                    .send(Self::clear(tables, store).map_err(backend_error_from_store_error));
            },
        }
    }

    fn run_schema_change(
        tables: &mut WriteTables<'_>,
        store: &ObjectStore,
        operation: AsyncSchemaOperation,
        failure: &Mutex<Option<BackendError>>,
    ) {
        let (callback, result) = match operation {
            AsyncSchemaOperation::CreateObjectStore { .. } => {
                unreachable!("Should be handled before the object store is looked up");
            },
            AsyncSchemaOperation::GetRecords {
                sender,
                after,
                count,
            } => {
                let range = IndexedDBKeyRange {
                    lower_open: after.is_some(),
                    lower: after,
                    ..Default::default()
                };
                let source = Source::Store(store.id);
                let _ = sender.send(
                    select(&tables.all, source, &range, None, count, true)
                        .map_err(backend_error_from_store_error)
                        .and_then(|found| {
                            found
                                .into_iter()
                                .map(|found| Ok((decode_key(&found.key)?, found.data)))
                                .collect()
                        }),
                );
                return;
            },
            AsyncSchemaOperation::AddToIndex {
                callback,
                index_name,
                records,
            } => {
                if let Err(error) = Self::fill_index(tables, store, &index_name, records) {
                    lock(failure).get_or_insert(error.clone());
                    let _ = callback.send(error);
                }
                return;
            },
            AsyncSchemaOperation::CreateIndex {
                callback,
                index_name,
                key_path,
                unique,
                multi_entry,
            } => (
                callback,
                Self::create_index(
                    tables,
                    &store.name,
                    index_name,
                    key_path,
                    unique,
                    multi_entry,
                )
                .map(|_| ()),
            ),
            AsyncSchemaOperation::DeleteIndex {
                index_name,
                callback,
            } => (
                callback,
                Self::delete_index(tables, &store.name, &index_name),
            ),
            AsyncSchemaOperation::DeleteObjectStore { callback } => {
                (callback, Self::delete_store(tables, &store.name))
            },
            AsyncSchemaOperation::RenameIndex {
                index_name,
                new_name,
                callback,
            } => (
                callback,
                Self::rename_index(tables, &store.name, &index_name, new_name),
            ),
            AsyncSchemaOperation::RenameObjectStore { callback, new_name } => (
                callback,
                Self::rename_store(tables, &store.name, new_name),
            ),
        };
        if let Err(error) = result {
            let error = backend_error_from_store_error(error);
            lock(failure).get_or_insert(error.clone());
            let _ = callback.send(error);
        }
    }
}

/// Why the object store of a request could not be used.
fn store_error(error: StoreError) -> BackendError {
    match error {
        StoreError::NotFound => BackendError::StoreNotFound,
        error => backend_error_from_store_error(error),
    }
}

fn notify_all(requests: VecDeque<KvsOperation>, error: StoreError) {
    let error = backend_error_from_store_error(error);
    for request in requests {
        request.operation.notify_error(error.clone());
    }
}

/// What can be read about a database in a transaction of either kind.
trait ReadMetadata {
    fn version(&self) -> Result<u64, StoreError>;
    fn store(&self, name: &str) -> Result<ObjectStore, StoreError>;
    fn store_names(&self) -> Result<Vec<String>, StoreError>;
    fn indexes_of(&self, store: u32) -> Result<Vec<Index>, StoreError>;
}

impl<N, S, I, R, E> ReadMetadata for Tables<N, S, I, R, E>
where
    N: ReadableTable<&'static str, u64>,
    S: ReadableTable<&'static str, (u32, Option<&'static [u8]>, i64)>,
    I: ReadableTable<(u32, &'static str), (u32, &'static [u8], bool, bool)>,
{
    fn version(&self) -> Result<u64, StoreError> {
        let version = self.numbers.get(VERSION)?;
        Ok(version.ok_or(StoreError::NotFound)?.value())
    }

    fn store(&self, name: &str) -> Result<ObjectStore, StoreError> {
        self.store(name)
    }

    fn store_names(&self) -> Result<Vec<String>, StoreError> {
        let names = self.stores.iter()?;
        names
            .map(|store| Ok(store?.0.value().to_owned()))
            .collect()
    }

    fn indexes_of(&self, store: u32) -> Result<Vec<Index>, StoreError> {
        self.indexes_of(store)
    }
}

impl KvsEngine for RedbEngine {
    type Error = StoreError;

    fn begin(&self, transaction: u64, mode: &IndexedDBTxnMode) -> Result<(), Self::Error> {
        if self.open_transaction.get() == Some(transaction) {
            return Ok(());
        }
        let mut writer = lock(&self.writer);
        if let Some(other) = self.open_transaction.take() {
            debug_assert!(false, "Transaction {other} should have ended.");
        }
        // There can be only one at a time, so this has to come first.
        *writer = None;
        *writer = Some((transaction, self.store.change()?));
        self.open_transaction.set(Some(transaction));
        self.is_upgrade
            .set(*mode == IndexedDBTxnMode::Versionchange);
        Ok(())
    }

    fn commit(&self, transaction: u64) -> BackendResult<()> {
        if self.open_transaction.get() != Some(transaction) {
            return Ok(());
        }
        let failure = lock(&self.failure).take();
        let writer = lock(&self.writer).take();
        self.open_transaction.set(None);
        let is_upgrade = self.is_upgrade.replace(false);
        match (failure, writer) {
            // Dropping the transaction undoes it.
            (Some(failure), _) => Err(failure),
            (None, None) => Ok(()),
            (None, Some((_, writer))) => {
                let result = if is_upgrade {
                    self.store.commit_now(writer)
                } else {
                    self.store.commit(writer)
                };
                result.map_err(|error| backend_error_from_store_error(error.into()))
            },
        }
    }

    fn roll_back(&self, transaction: u64) {
        if self.open_transaction.get() != Some(transaction) {
            return;
        }
        let writer = lock(&self.writer).take();
        if let Some((_, writer)) = writer &&
            let Err(error) = writer.abort()
        {
            warn!("Could not undo a transaction: {error}");
        }
        self.open_transaction.set(None);
        self.is_upgrade.set(false);
        lock(&self.failure).take();
    }

    fn create_store(
        &self,
        store_name: &str,
        key_path: Option<KeyPath>,
        auto_increment: bool,
    ) -> Result<CreateObjectResult, Self::Error> {
        self.write(|tables| Self::create_store(tables, store_name, key_path, auto_increment))
    }
    fn create_index(
        &self,
        store_name: &str,
        index_name: String,
        key_path: KeyPath,
        unique: bool,
        multi_entry: bool,
    ) -> Result<CreateObjectResult, Self::Error> {
        self.write(|tables| {
            Self::create_index(tables, store_name, index_name, key_path, unique, multi_entry)
        })
    }

    fn delete_store(&self, store_name: &str) -> Result<(), Self::Error> {
        self.write(|tables| Self::delete_store(tables, store_name))
    }

    fn close_store(&self, _store_name: &str) -> Result<(), Self::Error> {
        // TODO: do something
        Ok(())
    }

    fn process_transaction(
        &self,
        transaction: KvsTransaction,
        on_complete: Box<dyn FnOnce() + Send + 'static>,
    ) {
        let store = self.store.clone();
        let failure = self.failure.clone();
        if transaction.mode != IndexedDBTxnMode::Readonly {
            let writer = self.writer.clone();
            let expected = self.open_transaction.get();
            self.write_pool.spawn(move || {
                let writer = lock(&writer);
                match &*writer {
                    Some((open, writer)) if Some(*open) == expected => {
                        Self::run_requests(writer, transaction.requests, &failure)
                    },
                    None if expected.is_none() => match store.change() {
                        Ok(change) => {
                            Self::run_requests(&change, transaction.requests, &failure);
                            if let Err(error) = store.commit(change) {
                                warn!("Could not commit requests: {error}");
                            }
                        },
                        Err(error) => notify_all(transaction.requests, error.into()),
                    },
                    // The transaction was undone before this thread came to it, because its page
                    // or worker went away. On their own or in the next transaction, these requests
                    // would keep what they write.
                    _ => {
                        for request in transaction.requests {
                            request.operation.notify_error(BackendError::Abort);
                        }
                    },
                }
                drop(writer);
                // Whoever deletes the file next must not find it open.
                drop(store);
                on_complete();
            });
            return;
        }

        self.read_pool.spawn(move || {
            match Self::tables_to_read(&store) {
                Ok(tables) => {
                    for KvsOperation {
                        store_name,
                        operation,
                    } in transaction.requests
                    {
                        match (tables.store(&store_name), operation) {
                            (Ok(store), AsyncOperation::ReadOnly(operation)) => {
                                Self::run_read(&tables, &store, operation)
                            },
                            (Ok(_), operation) => {
                                let error = "This transaction can only read".to_owned();
                                operation.notify_error(BackendError::DbErr(error));
                            },
                            (Err(error), operation) => operation.notify_error(store_error(error)),
                        }
                    }
                },
                Err(error) => notify_all(transaction.requests, error),
            }
            drop(store);
            on_complete();
        });
    }

    fn key_generator_current_number(&self, store_name: &str) -> Option<i64> {
        self.read(|tables| tables.store(store_name))
            .ok()
            .map(|store| store.next_key)
            .filter(|current_number| *current_number != 0)
    }

    fn set_key_generator_current_number(
        &self,
        store_name: &str,
        current_number: i64,
    ) -> Result<(), Self::Error> {
        self.write(|tables| {
            let mut store = tables.all.store(store_name)?;
            store.next_key = current_number;
            tables.put_store(&store)
        })
    }

    fn key_path(&self, store_name: &str) -> Option<KeyPath> {
        self.read(|tables| tables.store(store_name)).ok()?.key_path
    }

    fn object_store_names(&self) -> Result<Vec<String>, Self::Error> {
        self.read(|tables| tables.store_names())
    }

    fn indexes(&self, store_name: &str) -> Result<Vec<IndexedDBIndex>, Self::Error> {
        let indexes = self.read(|tables| tables.indexes_of(tables.store(store_name)?.id))?;
        Ok(indexes
            .into_iter()
            .map(|index| IndexedDBIndex {
                name: index.name,
                key_path: index.key_path,
                unique: index.unique,
                multi_entry: index.multi_entry,
            })
            .collect())
    }

    fn delete_index(&self, store_name: &str, index_name: String) -> Result<(), Self::Error> {
        self.write(|tables| Self::delete_index(tables, store_name, &index_name))
    }

    fn version(&self) -> Result<u64, Self::Error> {
        self.read(|tables| tables.version())
    }

    fn set_version(&self, version: u64) -> Result<(), Self::Error> {
        self.write(|tables| {
            tables.all.numbers.insert(VERSION, version)?;
            Ok(())
        })
    }
}

/// Undoes what is not committed and saves the rest. The file can be deleted then, also on Windows,
/// where that takes that nobody has it open.
impl Drop for RedbEngine {
    fn drop(&mut self) {
        // Waits for requests that are running.
        lock(&self.writer).take();
        self.store.close();
    }
}

impl MallocSizeOf for RedbEngine {
    fn size_of(&self, _ops: &mut MallocSizeOfOps) -> usize {
        self.store.memory()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use profile_traits::generic_callback::GenericCallback;
    use serde::{Deserialize, Serialize};
    use servo_base::generic_channel::{self, GenericReceiver, GenericSender};
    use servo_base::id::{PIPELINE_NAMESPACE, PipelineNamespace, PipelineNamespaceId, WebViewId};
    use servo_base::threadpool::ThreadPool;
    use servo_url::{ImmutableOrigin, ServoUrl};
    use storage_traits::client_storage::{
        ClientStorageThreadHandle, StorageIdentifier, StorageProxyMap, StorageType,
    };
    use storage_traits::indexeddb::{
        AsyncOperation, AsyncReadOnlyOperation, AsyncReadWriteOperation, BackendError,
        CreateObjectResult, IndexKeys, IndexedDBKeyRange, IndexedDBKeyType, IndexedDBTxnMode, KeyPath, PutItemResult,
    };
    use url::Host;

    use crate::ClientStorageThreadFactory;
    use crate::indexeddb::IndexedDBDescription;
    use crate::indexeddb::engines::redb::encoding;
    use crate::indexeddb::engines::redb::query::{Source, count, select};
    use crate::indexeddb::engines::{KvsEngine, KvsOperation, KvsTransaction, RedbEngine};

    fn install_test_namespace() {
        PipelineNamespace::install(PipelineNamespaceId(1));
    }

    fn test_origin() -> ImmutableOrigin {
        ImmutableOrigin::Tuple(
            "test_origin".to_string(),
            Host::Domain("localhost".to_string()),
            80,
        )
    }

    fn get_pool() -> Arc<ThreadPool> {
        ThreadPool::global()
    }

    fn create_db(
        db_name: String,
    ) -> (
        tempfile::TempDir,
        PathBuf,
        bool,
        StorageProxyMap,
        ClientStorageThreadHandle,
    ) {
        if PIPELINE_NAMESPACE.get().is_none() {
            install_test_namespace();
        }
        let tmp_dir = tempfile::tempdir().unwrap();
        let handle: ClientStorageThreadHandle =
            ClientStorageThreadFactory::new(Some(tmp_dir.path().to_path_buf()), true);
        let (path, created, storage_proxy_map) = create_db_in(&handle, db_name);
        (tmp_dir, path, created, storage_proxy_map, handle)
    }

    fn create_db_in(
        handle: &ClientStorageThreadHandle,
        db_name: String,
    ) -> (PathBuf, bool, StorageProxyMap) {
        create_db_for(handle, test_origin(), db_name)
    }

    fn create_db_for(
        handle: &ClientStorageThreadHandle,
        origin: ImmutableOrigin,
        db_name: String,
    ) -> (PathBuf, bool, StorageProxyMap) {
        let storage_proxy_map = handle
            .obtain_a_storage_bottle_map(
                StorageType::Local,
                Some(WebViewId::new(servo_base::id::TEST_PAINTER_ID)),
                StorageIdentifier::IndexedDB,
                origin,
            )
            .recv()
            .unwrap()
            .unwrap();
        let (path, created) = handle
            .create_database(storage_proxy_map.bottle_id, db_name)
            .recv()
            .unwrap()
            .unwrap();
        (path, created, storage_proxy_map)
    }

    #[test]
    fn test_in_memory() {
        if PIPELINE_NAMESPACE.get().is_none() {
            install_test_namespace();
        }
        let handle: ClientStorageThreadHandle = ClientStorageThreadFactory::new(None, false);
        let name = "test_db".to_string();
        let open = |path: &PathBuf, created| {
            let info = IndexedDBDescription {
                name: name.clone(),
                origin: test_origin(),
            };
            RedbEngine::new(path.clone(), created, &info, get_pool()).unwrap()
        };
        let (path, created, proxy_map) = create_db_in(&handle, name.clone());
        assert!(created);
        let db = open(&path, created);
        db.set_version(5).unwrap();
        assert_eq!(db.version().unwrap(), 5);
        drop(db);

        // It outlives those who use it, until it is deleted.
        let (again, created, _) = create_db_in(&handle, name.clone());
        assert!(!created);
        assert_eq!(again, path);
        assert_eq!(open(&again, created).version().unwrap(), 5);
        assert!(!path.exists());
        handle
            .delete_database(proxy_map.bottle_id, name.clone())
            .recv()
            .unwrap()
            .unwrap();
        let (other, created, _) = create_db_in(&handle, name.clone());
        assert!(created);
        assert_ne!(other, path);
        assert_eq!(open(&path, true).version().unwrap(), 0);
    }

    #[test]
    fn test_cycle() {
        let (_temp_dir, path, created, proxy_map, handle) = create_db("test_db".to_string());
        let thread_pool = get_pool();
        // Test create
        let db = RedbEngine::new(
            path.clone(),
            created,
            &IndexedDBDescription {
                name: "test_db".to_string(),
                origin: test_origin(),
            },
            thread_pool.clone(),
        )
        .unwrap();
        drop(db);

        // Test open
        let db = RedbEngine::new(
            path,
            created,
            &IndexedDBDescription {
                name: "test_db".to_string(),
                origin: test_origin(),
            },
            thread_pool.clone(),
        )
        .unwrap();
        let version = db.version().expect("Failed to get version");
        assert_eq!(version, 0);
        db.set_version(5).unwrap();
        let new_version = db.version().expect("Failed to get new version");
        assert_eq!(new_version, 5);
        drop(db);
        handle
            .delete_database(proxy_map.bottle_id, "test_db".to_string())
            .recv()
            .unwrap()
            .expect("Failed to delete database");
    }

    /// The first preview kept the list of databases and each database in SQLite. The files are from
    /// a page that made a database there.
    #[test]
    fn test_first_preview() {
        if PIPELINE_NAMESPACE.get().is_none() {
            install_test_namespace();
        }
        let files = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/files/first-preview");
        let tmp_dir = tempfile::tempdir().unwrap();
        let registry = tmp_dir.path().join("clientstorage/default_v1");
        std::fs::create_dir_all(&registry).unwrap();
        let name = "clientstorage/default_v1/reg.sqlite";
        std::fs::copy(files.join(name), tmp_dir.path().join(name)).unwrap();
        let handle: ClientStorageThreadHandle =
            ClientStorageThreadFactory::new(Some(tmp_dir.path().to_path_buf()), false);
        let origin = ServoUrl::parse("http://127.0.0.1:8123").unwrap().origin();
        let (path, created, _) = create_db_for(&handle, origin.clone(), "shop".to_string());
        assert!(!created);
        let folder = "clientstorage/default_v1/bottles/a/c2cc2e18-38b7-476f-887b-cca05393c28a";
        assert!(path.ends_with(folder), "{path:?}");

        // The list has the whole path, on the computer where it was made.
        let path = tmp_dir.path().join("shop");
        std::fs::create_dir(&path).unwrap();
        let name = "indexeddb.sqlite";
        std::fs::copy(files.join("indexeddb").join(name), path.join(name)).unwrap();
        let description = IndexedDBDescription {
            name: "shop".to_string(),
            origin,
        };
        let db = RedbEngine::new(path, created, &description, get_pool()).unwrap();
        assert_eq!(db.version().unwrap(), 3);
        assert_eq!(db.object_store_names().unwrap(), ["auto", "items"]);
        assert_eq!(db.key_path("items"), Some(KeyPath::String("id".into())));
        assert_eq!(db.key_generator_current_number("auto"), Some(6));
        let indexes = db.indexes("items").unwrap();
        let indexes = indexes.iter().map(|index| (&*index.name, index.unique));
        assert_eq!(
            indexes.collect::<Vec<_>>(),
            [("by_code", true), ("by_kind", false)]
        );
        let tables = RedbEngine::tables_to_read(&db.store).unwrap();
        let store = tables.store("items").unwrap();
        let index = tables.index(store.id, "by_kind").unwrap().unwrap();
        let count = |source, key: Option<&str>| {
            let key = key.map(|key| IndexedDBKeyType::String(key.to_string()));
            let range = key.map_or_else(IndexedDBKeyRange::default, IndexedDBKeyRange::only);
            count(&tables, source, &range).unwrap()
        };
        assert_eq!(count(Source::Store(store.id), None), 20);
        assert_eq!(count(Source::Index(index.id, store.id), Some("k1")), 7);
    }

    #[test]
    fn test_create_store() {
        let (_temp_dir, path, created, _proxy_map, _handle) = create_db("test_db".to_string());
        let thread_pool = get_pool();
        let db = RedbEngine::new(
            path,
            created,
            &IndexedDBDescription {
                name: "test_db".to_string(),
                origin: test_origin(),
            },
            thread_pool,
        )
        .unwrap();
        let store_name = "test_store";
        let result = db.create_store(store_name, None, true);
        assert!(result.is_ok());
        let create_result = result.unwrap();
        assert_eq!(create_result, CreateObjectResult::Created);
        // Try to create the same store again
        let result = db.create_store(store_name, None, false);
        assert!(result.is_ok());
        let create_result = result.unwrap();
        assert_eq!(create_result, CreateObjectResult::AlreadyExists);
        // Ensure store was not overwritten
        assert!(db.key_generator_current_number(store_name).is_some());
    }

    #[test]
    fn test_create_store_empty_name() {
        let (_temp_dir, path, created, _proxy_map, _handle) = create_db("test_db".to_string());
        let thread_pool = get_pool();
        let db = RedbEngine::new(
            path,
            created,
            &IndexedDBDescription {
                name: "test_db".to_string(),
                origin: test_origin(),
            },
            thread_pool,
        )
        .unwrap();
        let store_name = "";
        let result = db.create_store(store_name, None, true);
        assert!(result.is_ok());
        let create_result = result.unwrap();
        assert_eq!(create_result, CreateObjectResult::Created);
    }

    #[test]
    fn test_injection() {
        let (_temp_dir, path, created, _proxy_map, _handle) = create_db("test_db".to_string());
        let thread_pool = get_pool();
        let db = RedbEngine::new(
            path,
            created,
            &IndexedDBDescription {
                name: "test_db".to_string(),
                origin: test_origin(),
            },
            thread_pool,
        )
        .unwrap();
        // Create a normal store
        let store_name1 = "test_store";
        let result = db.create_store(store_name1, None, true);
        assert!(result.is_ok());
        let create_result = result.unwrap();
        assert_eq!(create_result, CreateObjectResult::Created);
        // Injection
        let store_name2 = "' OR 1=1 -- -";
        let result = db.create_store(store_name2, None, false);
        assert!(result.is_ok());
        let create_result = result.unwrap();
        assert_eq!(create_result, CreateObjectResult::Created);
    }

    #[test]
    fn test_key_path() {
        let (_temp_dir, path, created, _proxy_map, _handle) = create_db("test_db".to_string());
        let thread_pool = get_pool();
        let db = RedbEngine::new(
            path,
            created,
            &IndexedDBDescription {
                name: "test_db".to_string(),
                origin: test_origin(),
            },
            thread_pool,
        )
        .unwrap();
        let store_name = "test_store";
        let result = db.create_store(store_name, Some(KeyPath::String("test".to_string())), true);
        assert!(result.is_ok());
        assert_eq!(
            db.key_path(store_name),
            Some(KeyPath::String("test".to_string()))
        );
    }

    #[test]
    fn test_delete_store() {
        let (_temp_dir, path, created, _proxy_map, _handle) = create_db("test_db".to_string());
        let thread_pool = get_pool();
        let db = RedbEngine::new(
            path,
            created,
            &IndexedDBDescription {
                name: "test_db".to_string(),
                origin: test_origin(),
            },
            thread_pool,
        )
        .unwrap();
        db.create_store("test_store", None, false)
            .expect("Failed to create store");
        // Delete the store
        db.delete_store("test_store")
            .expect("Failed to delete store");
        // Try to delete the same store again
        let result = db.delete_store("test_store");
        assert!(result.is_err());
        // Try to delete a non-existing store
        let result = db.delete_store("test_store");
        // Should work as per spec
        assert!(result.is_err());
    }

    #[test]
    fn test_delete_store_removes_store_records() {
        let (_temp_dir, path, created, _proxy_map, _handle) = create_db("test_db".to_string());
        let thread_pool = get_pool();
        let db = RedbEngine::new(
            path,
            created,
            &IndexedDBDescription {
                name: "test_db".to_string(),
                origin: test_origin(),
            },
            thread_pool,
        )
        .unwrap();

        db.create_store("test_store", None, false)
            .expect("Failed to create store");
        db.create_index(
            "test_store",
            "by_name".to_string(),
            KeyPath::String("name".to_string()),
            false,
            false,
        )
        .expect("Failed to create index");
        let (id, index) = db
            .write(|tables| {
                let store = tables.all.store("test_store")?;
                let index_keys = vec![IndexKeys {
                    index_name: "by_name".to_string(),
                    keys: vec![IndexedDBKeyType::String("a".to_string())],
                }];
                let key = IndexedDBKeyType::Number(1.0);
                RedbEngine::put_item(tables, &store, key, &[1, 2, 3], true, None, index_keys)?;
                let index = tables.all.index(store.id, "by_name")?.unwrap();
                Ok((store.id, index.id))
            })
            .expect("Failed to insert item");
        let count = || {
            let tables = RedbEngine::tables_to_read(&db.store).unwrap();
            [Source::Store(id), Source::Index(index, id)]
                .map(|source| count(&tables, source, &IndexedDBKeyRange::default()).unwrap())
        };
        assert_eq!(count(), [1, 1]);
        db.delete_store("test_store")
            .expect("Failed to delete store");
        assert_eq!(count(), [0, 0]);
    }

    #[test]
    fn test_async_operations() {
        fn get_channel<T>() -> (GenericSender<T>, GenericReceiver<T>)
        where
            T: for<'de> Deserialize<'de> + Serialize,
        {
            generic_channel::channel().unwrap()
        }

        fn get_callback<T>(chan: GenericSender<T>) -> GenericCallback<T>
        where
            T: for<'de> Deserialize<'de> + Serialize + Send + Sync,
        {
            GenericCallback::new(move |r| {
                assert!(chan.send(r.unwrap()).is_ok());
            })
            .expect("Could not construct callback")
        }

        let (_temp_dir, path, created, _proxy_map, _handle) = create_db("test_db".to_string());
        let thread_pool = get_pool();
        let db = RedbEngine::new(
            path,
            created,
            &IndexedDBDescription {
                name: "test_db".to_string(),
                origin: test_origin(),
            },
            thread_pool,
        )
        .unwrap();
        let store_name = "test_store";
        db.create_store(store_name, None, false)
            .expect("Failed to create store");
        let put = get_channel();
        let put2 = get_channel();
        let put3 = get_channel();
        let put_dup = get_channel();
        let put_overwrite = get_channel();
        let get_item_some = get_channel();
        let get_item_none = get_channel();
        let get_all_items = get_channel();
        let count = get_channel();
        let remove = get_channel();
        let clear = get_channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        db.process_transaction(
            KvsTransaction {
                mode: IndexedDBTxnMode::Readwrite,
                requests: VecDeque::from(vec![
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadWrite(AsyncReadWriteOperation::PutItem {
                            callback: get_callback(put.0),
                            key: Some(IndexedDBKeyType::Number(1.0)),
                            value: vec![1, 2, 3],
                            should_overwrite: false,
                            key_generator_current_number: None,
                            index_keys: vec![],
                        }),
                    },
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadWrite(AsyncReadWriteOperation::PutItem {
                            callback: get_callback(put2.0),
                            key: Some(IndexedDBKeyType::String("2.0".to_string())),
                            value: vec![4, 5, 6],
                            should_overwrite: false,
                            key_generator_current_number: None,
                            index_keys: vec![],
                        }),
                    },
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadWrite(AsyncReadWriteOperation::PutItem {
                            callback: get_callback(put3.0),
                            key: Some(IndexedDBKeyType::Array(vec![
                                IndexedDBKeyType::String("3".to_string()),
                                IndexedDBKeyType::Number(0.0),
                            ])),
                            value: vec![7, 8, 9],
                            should_overwrite: false,
                            key_generator_current_number: None,
                            index_keys: vec![],
                        }),
                    },
                    // Try to put a duplicate key without overwrite
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadWrite(AsyncReadWriteOperation::PutItem {
                            callback: get_callback(put_dup.0),
                            key: Some(IndexedDBKeyType::Number(1.0)),
                            value: vec![10, 11, 12],
                            should_overwrite: false,
                            key_generator_current_number: None,
                            index_keys: vec![],
                        }),
                    },
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadWrite(AsyncReadWriteOperation::PutItem {
                            callback: get_callback(put_overwrite.0),
                            key: Some(IndexedDBKeyType::Number(1.0)),
                            value: vec![13, 14, 15],
                            should_overwrite: true,
                            key_generator_current_number: None,
                            index_keys: vec![],
                        }),
                    },
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadOnly(AsyncReadOnlyOperation::GetItem {
                            callback: get_callback(get_item_some.0),
                            index: None,
                            key_range: IndexedDBKeyRange::only(IndexedDBKeyType::Number(1.0)),
                        }),
                    },
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadOnly(AsyncReadOnlyOperation::GetItem {
                            callback: get_callback(get_item_none.0),
                            index: None,
                            key_range: IndexedDBKeyRange::only(IndexedDBKeyType::Number(5.0)),
                        }),
                    },
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadOnly(AsyncReadOnlyOperation::GetAllItems {
                            callback: get_callback(get_all_items.0),
                            index: None,
                            key_range: IndexedDBKeyRange::lower_bound(
                                IndexedDBKeyType::Number(0.0),
                                false,
                            ),
                            count: None,
                            direction: storage_traits::indexeddb::CursorDirection::Next,
                        }),
                    },
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadOnly(AsyncReadOnlyOperation::Count {
                            callback: get_callback(count.0),
                            index: None,
                            key_range: IndexedDBKeyRange::only(IndexedDBKeyType::Number(1.0)),
                        }),
                    },
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadWrite(AsyncReadWriteOperation::RemoveItem {
                            callback: get_callback(remove.0),
                            key_range: IndexedDBKeyRange::only(IndexedDBKeyType::Number(1.0)),
                        }),
                    },
                    KvsOperation {
                        store_name: store_name.to_owned(),
                        operation: AsyncOperation::ReadWrite(AsyncReadWriteOperation::Clear(
                            get_callback(clear.0),
                        )),
                    },
                ]),
            },
            Box::new(move || {
                let _ = done_tx.send(());
            }),
        );
        let _ = done_rx.recv().unwrap();
        put.1.recv().unwrap().unwrap();
        put2.1.recv().unwrap().unwrap();
        put3.1.recv().unwrap().unwrap();
        let err = put_dup.1.recv().unwrap().unwrap();
        assert_eq!(err, PutItemResult::CannotOverwrite);
        let overwritten = put_overwrite.1.recv().unwrap().unwrap();
        assert_eq!(
            overwritten,
            PutItemResult::Key(IndexedDBKeyType::Number(1.0))
        );
        let get_result = get_item_some.1.recv().unwrap();
        let value = get_result.unwrap();
        assert_eq!(value, Some(vec![13, 14, 15]));
        let get_result = get_item_none.1.recv().unwrap();
        let value = get_result.unwrap();
        assert_eq!(value, None);
        let all_items = get_all_items.1.recv().unwrap().unwrap();
        assert_eq!(all_items.len(), 3);
        // Check that all three items are present
        assert!(all_items.contains(&vec![13, 14, 15]));
        assert!(all_items.contains(&vec![4, 5, 6]));
        assert!(all_items.contains(&vec![7, 8, 9]));
        let amount = count.1.recv().unwrap().unwrap();
        assert_eq!(amount, 1);
        remove.1.recv().unwrap().unwrap();
        clear.1.recv().unwrap().unwrap();
    }

    /// A page can go away right after it has asked for a change.
    #[test]
    fn test_nothing_is_kept_of_an_undone_transaction() {
        let (_temp_dir, path, created, _proxy_map, _handle) = create_db("test_db".to_string());
        let description = IndexedDBDescription {
            name: "test_db".to_string(),
            origin: test_origin(),
        };
        let db = RedbEngine::new(path, created, &description, get_pool()).unwrap();
        db.create_store("things", None, false).unwrap();

        // With another transaction by then, and with none.
        for next in [Some(2), None] {
            db.begin(1, &IndexedDBTxnMode::Readwrite).unwrap();
            db.roll_back(1);
            if let Some(next) = next {
                db.begin(next, &IndexedDBTxnMode::Readwrite).unwrap();
            }
            let (sender, answer) = std::sync::mpsc::channel();
            let callback = GenericCallback::new(move |result| {
                let _ = sender.send(result);
            });
            let request = KvsOperation {
                store_name: "things".to_owned(),
                operation: AsyncOperation::ReadWrite(AsyncReadWriteOperation::PutItem {
                    callback: callback.unwrap(),
                    key: Some(IndexedDBKeyType::Number(1.0)),
                    value: vec![1],
                    should_overwrite: false,
                    key_generator_current_number: None,
                    index_keys: vec![],
                }),
            };
            let transaction = KvsTransaction {
                mode: IndexedDBTxnMode::Readwrite,
                requests: VecDeque::from([request]),
            };
            // As if it had been asked before all that, and no thread had come to it since.
            db.open_transaction.set(Some(1));
            db.process_transaction(transaction, Box::new(|| {}));
            db.open_transaction.set(next);
            assert!(matches!(
                answer.recv().unwrap(),
                Ok(Err(BackendError::Abort))
            ));
            if let Some(next) = next {
                db.commit(next).unwrap();
            }
            let tables = RedbEngine::tables_to_read(&db.store).unwrap();
            let store = tables.store("things").unwrap();
            let all = IndexedDBKeyRange::default();
            assert_eq!(count(&tables, Source::Store(store.id), &all).unwrap(), 0);
        }
    }

    #[test]
    fn test_delete_item_range_respects_open_bounds() {
        fn remaining_keys_after_delete(
            lower: i32,
            upper: i32,
            lower_open: bool,
            upper_open: bool,
        ) -> Vec<i32> {
            let (_temp_dir, path, created, _proxy_map, _handle) = create_db("test_db".to_string());
            let thread_pool = get_pool();
            let db = RedbEngine::new(
                path,
                created,
                &IndexedDBDescription {
                    name: "test_db".to_string(),
                    origin: test_origin(),
                },
                thread_pool,
            )
            .unwrap();
            let store_name = "test_store";
            db.create_store(store_name, None, false)
                .expect("Failed to create store");
            db.write(|tables| {
                let store = tables.all.store(store_name)?;
                for key in 1..=10 {
                    let number = IndexedDBKeyType::Number(key as f64);
                    let value = [key as u8];
                    RedbEngine::put_item(tables, &store, number, &value, false, None, vec![])?;
                }
                let range = IndexedDBKeyRange::new(
                    Some(IndexedDBKeyType::Number(lower as f64)),
                    Some(IndexedDBKeyType::Number(upper as f64)),
                    lower_open,
                    upper_open,
                );
                RedbEngine::delete_item(tables, &store, &range)
            })
            .expect("Failed to delete key range");

            let tables = RedbEngine::tables_to_read(&db.store).unwrap();
            let store = tables.store(store_name).unwrap();
            select(
                &tables,
                Source::Store(store.id),
                &IndexedDBKeyRange::default(),
                None,
                0,
                false,
            )
            .expect("Failed to read remaining keys")
            .into_iter()
            .map(|found| match encoding::deserialize(&found.key).unwrap() {
                IndexedDBKeyType::Number(number) => number as i32,
                other => panic!("Expected numeric key, got {other:?}"),
            })
            .collect()
        }

        assert_eq!(
            remaining_keys_after_delete(3, 8, false, false),
            vec![1, 2, 9, 10]
        );
        assert_eq!(
            remaining_keys_after_delete(3, 8, true, false),
            vec![1, 2, 3, 9, 10]
        );
        assert_eq!(
            remaining_keys_after_delete(3, 8, false, true),
            vec![1, 2, 8, 9, 10]
        );
        assert_eq!(
            remaining_keys_after_delete(3, 8, true, true),
            vec![1, 2, 3, 8, 9, 10]
        );
    }
}
