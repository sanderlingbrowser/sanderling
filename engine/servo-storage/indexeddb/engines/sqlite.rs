/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use log::{info, warn};
use malloc_size_of::{MallocSizeOf, MallocSizeOfOps};
use rusqlite::{Connection, Error, OptionalExtension, params};
use servo_base::threadpool::ThreadPool;
use storage_traits::indexeddb::{
    AsyncOperation, AsyncReadOnlyOperation, AsyncReadWriteOperation, AsyncSchemaOperation,
    BackendError, BackendResult, CreateObjectResult, IndexKeys, IndexedDBIndex, IndexedDBKeyRange,
    IndexedDBKeyType, IndexedDBRecord, IndexedDBTxnMode, KeyPath, PutItemResult,
};

use crate::indexeddb::engines::{KvsEngine, KvsOperation, KvsTransaction};
use crate::indexeddb::{IndexedDBDescription, backend_error_from_sqlite_error};
use crate::shared::{DB_IN_MEMORY_PRAGMAS, DB_INIT_PRAGMAS, DB_PRAGMAS, is_in_memory};

mod create;
mod encoding;
mod object_store_index_model;
mod object_store_model;
mod query;

use query::{Found, Source, key_condition, select};

/// How many connections for reading are kept for later.
const SPARE_READERS: usize = 3;

/// Sanderling: Servo opened a connection for every batch of requests and let SQLite commit each
/// statement by itself, so an aborted transaction kept its changes. Here all changes go through
/// one connection, in a SQLite transaction that lasts as long as the one of the page. This is
/// possible because the manager runs one `readwrite` or `versionchange` transaction at a time.
/// `readonly` transactions have connections of their own, which see what was committed.
///
/// In memory, SQLite lets nobody read while there is a change that is not committed. There all use
/// the one connection. That is right too, because transactions that overlap never run together.
pub struct SqliteEngine {
    db_path: PathBuf,
    writer: Arc<Mutex<Connection>>,
    /// Why the open transaction cannot be committed, if a change to the object stores or indexes
    /// failed. Script hears of it too, but may have asked for the commit by then.
    failure: Arc<Mutex<Option<BackendError>>>,
    readers: Arc<Mutex<Vec<Connection>>>,
    /// The transaction that has changes which are not committed yet.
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

fn open_connection(path: &Path) -> Result<Connection, Error> {
    let connection = Connection::open(path)?;
    set_up_connection(&connection, path);
    Ok(connection)
}

fn set_up_connection(connection: &Connection, path: &Path) {
    connection.set_prepared_statement_cache_capacity(32);
    let pragmas: &[&str] = if is_in_memory(path) {
        &DB_IN_MEMORY_PRAGMAS
    } else {
        &DB_PRAGMAS
    };
    for stmt in pragmas {
        // TODO: Handle errors properly
        let _ = connection.execute(stmt, ());
    }
}

fn take_reader(readers: &Mutex<Vec<Connection>>, path: &Path) -> Result<Connection, Error> {
    let spare = lock(readers).pop();
    match spare {
        Some(connection) => Ok(connection),
        None => open_connection(path),
    }
}

fn give_back_reader(readers: &Mutex<Vec<Connection>>, connection: Connection) {
    let mut readers = lock(readers);
    if readers.len() < SPARE_READERS {
        readers.push(connection);
    }
}

fn decode_key(bytes: &[u8]) -> BackendResult<IndexedDBKeyType> {
    encoding::deserialize(bytes)
        .ok_or_else(|| BackendError::DbErr("A key in the database is damaged".to_owned()))
}

impl SqliteEngine {
    fn object_store_by_name(
        connection: &Connection,
        store_name: &str,
    ) -> Result<object_store_model::Model, Error> {
        connection
            .prepare_cached("SELECT * FROM object_store WHERE name = ?")?
            .query_row(params![store_name], |row| {
                object_store_model::Model::try_from(row)
            })
    }

    fn indexes_of_store(
        connection: &Connection,
        store_id: i32,
    ) -> Result<Vec<object_store_index_model::Model>, Error> {
        connection
            .prepare_cached("SELECT * FROM object_store_index WHERE object_store_id = ?")?
            .query_map(params![store_id], |row| {
                object_store_index_model::Model::try_from(row)
            })?
            .collect()
    }

    fn index_by_name(
        connection: &Connection,
        store_id: i32,
        index_name: &str,
    ) -> Result<object_store_index_model::Model, Error> {
        connection
            .prepare_cached(
                "SELECT * FROM object_store_index WHERE object_store_id = ? AND name = ?",
            )?
            .query_row(params![store_id, index_name], |row| {
                object_store_index_model::Model::try_from(row)
            })
    }

    // TODO: intake dual pools
    pub fn new(
        path: PathBuf,
        created: bool,
        db_info: &IndexedDBDescription,
        pool: Arc<ThreadPool>,
    ) -> Result<Self, Error> {
        let db_path = if is_in_memory(&path) {
            path
        } else {
            path.join("indexeddb.sqlite")
        };
        let connection = Self::init_db(&db_path, db_info)?;
        set_up_connection(&connection, &db_path);

        Ok(Self {
            writer: Arc::new(Mutex::new(connection)),
            failure: Default::default(),
            readers: Default::default(),
            open_transaction: Default::default(),
            is_upgrade: Default::default(),
            db_path,
            read_pool: pool.clone(),
            write_pool: pool,
            created_db_path: created,
        })
    }

    /// Returns whether the physical db was created as part of `new`.
    pub(crate) fn created_db_path(&self) -> bool {
        self.created_db_path
    }

    fn init_db(path: &Path, db_info: &IndexedDBDescription) -> Result<Connection, Error> {
        let connection = Connection::open(path)?;
        if connection.table_exists(None, "database")? {
            // Database already exists, no need to initialize
            return Ok(connection);
        }
        info!("Initializing indexeddb database at {:?}", path);
        for stmt in DB_INIT_PRAGMAS {
            // FIXME(arihant2math): this fails occasionally
            let _ = connection.execute(stmt, ());
        }
        // Either all tables are there or none, should the browser stop here.
        let transaction = connection.unchecked_transaction()?;
        create::create_tables(&transaction)?;
        // From https://w3c.github.io/IndexedDB/#database-version:
        // "When a database is first created, its version is 0 (zero)."
        transaction.execute(
            "INSERT INTO database (name, origin, version) VALUES (?, ?, ?)",
            params![
                db_info.name.to_owned(),
                db_info.origin.ascii_serialization().into_owned(),
                i64::from_ne_bytes(0_u64.to_ne_bytes())
            ],
        )?;
        transaction.commit()?;
        Ok(connection)
    }

    /// Reads which object stores there are and the like. Does not wait for requests that change
    /// records.
    fn read<T>(&self, read: impl FnOnce(&Connection) -> Result<T, Error>) -> Result<T, Error> {
        if self.is_upgrade.get() || is_in_memory(&self.db_path) {
            return read(&lock(&self.writer));
        }
        let connection = take_reader(&self.readers, &self.db_path)?;
        let result = read(&connection);
        give_back_reader(&self.readers, connection);
        result
    }

    /// The object store, or the index of it, that a request reads from.
    fn source(
        connection: &Connection,
        store: &object_store_model::Model,
        index: Option<&str>,
    ) -> Result<Source, Error> {
        Ok(match index {
            Some(name) => Source::Index(Self::index_by_name(connection, store.id, name)?.id),
            None => Source::Store(store.id),
        })
    }

    fn put_item(
        connection: &Connection,
        store: &object_store_model::Model,
        key: IndexedDBKeyType,
        value: Vec<u8>,
        should_overwrite: bool,
        key_generator_current_number: Option<i64>,
        index_keys: Vec<IndexKeys>,
    ) -> Result<PutItemResult, Error> {
        let serialized_key: Vec<u8> = encoding::serialize(&key);
        let exists = connection
            .prepare_cached("SELECT 1 FROM object_data WHERE object_store_id = ? AND key = ?")?
            .exists(params![store.id, serialized_key])?;
        if exists && !should_overwrite {
            return Ok(PutItemResult::CannotOverwrite);
        }

        let indexes = Self::indexes_of_store(connection, store.id)?;
        let mut entries = Vec::new();
        for IndexKeys { index_name, keys } in &index_keys {
            // Script knows the same indexes, as it sends its requests in order.
            let Some(index) = indexes.iter().find(|index| index.name == *index_name) else {
                continue;
            };
            for key in keys {
                let value = encoding::serialize(key);
                if index.unique_index &&
                    Self::is_taken(connection, index.id, &value, &serialized_key)?
                {
                    return Ok(PutItemResult::CannotOverwrite);
                }
                entries.push((index.id, value));
            }
        }

        if exists && !indexes.is_empty() {
            connection
                .prepare_cached(
                    "DELETE FROM index_data WHERE object_store_id = ? AND object_data_key = ?",
                )?
                .execute(params![store.id, serialized_key])?;
        }
        connection
            .prepare_cached(
                "INSERT OR REPLACE INTO object_data (object_store_id, key, data) VALUES (?, ?, ?)",
            )?
            .execute(params![store.id, serialized_key, value])?;
        for (index_id, value) in entries {
            Self::add_to_index(connection, store.id, index_id, &value, &serialized_key)?;
        }

        if let Some(next_key_generator_current_number) = key_generator_current_number {
            // Another transaction may have used higher numbers since script read this one.
            connection
                .prepare_cached(
                    "UPDATE object_store SET auto_increment = MAX(auto_increment, ?) WHERE id = ?",
                )?
                .execute(params![next_key_generator_current_number, store.id])?;
        }
        Ok(PutItemResult::Key(key))
    }

    /// Whether another record has this key in the index.
    fn is_taken(
        connection: &Connection,
        index_id: i32,
        value: &[u8],
        primary_key: &[u8],
    ) -> Result<bool, Error> {
        connection
            .prepare_cached(
                "SELECT 1 FROM index_data \
                WHERE index_id = ? AND value = ? AND object_data_key != ?",
            )?
            .exists(params![index_id, value, primary_key])
    }

    fn add_to_index(
        connection: &Connection,
        store_id: i32,
        index_id: i32,
        value: &[u8],
        primary_key: &[u8],
    ) -> Result<(), Error> {
        connection
            .prepare_cached(
                "INSERT OR IGNORE INTO index_data \
                (index_id, value, object_data_key, object_store_id) VALUES (?, ?, ?, ?)",
            )?
            .execute(params![index_id, value, primary_key, store_id])?;
        Ok(())
    }

    /// Adds records to an index that was made after them.
    fn fill_index(
        connection: &Connection,
        store: &object_store_model::Model,
        index_name: &str,
        records: Vec<(IndexedDBKeyType, Vec<IndexedDBKeyType>)>,
    ) -> BackendResult<()> {
        let index = Self::index_by_name(connection, store.id, index_name)
            .map_err(backend_error_from_sqlite_error)?;
        for (primary_key, keys) in records {
            let primary_key = encoding::serialize(&primary_key);
            for key in keys {
                let value = encoding::serialize(&key);
                if index.unique_index &&
                    Self::is_taken(connection, index.id, &value, &primary_key)
                        .map_err(backend_error_from_sqlite_error)?
                {
                    return Err(BackendError::Constraint);
                }
                Self::add_to_index(connection, store.id, index.id, &value, &primary_key)
                    .map_err(backend_error_from_sqlite_error)?;
            }
        }
        Ok(())
    }

    fn delete_item(
        connection: &Connection,
        store: &object_store_model::Model,
        key_range: &IndexedDBKeyRange,
    ) -> Result<(), Error> {
        for (table, column) in [("index_data", "object_data_key"), ("object_data", "key")] {
            let mut values = vec![store.id.into()];
            let condition = key_condition(column, key_range, &mut values);
            connection
                .prepare_cached(&format!(
                    "DELETE FROM {table} WHERE object_store_id = ?{condition}"
                ))?
                .execute(rusqlite::params_from_iter(values))?;
        }
        Ok(())
    }

    fn clear(connection: &Connection, store: &object_store_model::Model) -> Result<(), Error> {
        for table in ["index_data", "object_data"] {
            connection.execute(
                &format!("DELETE FROM {table} WHERE object_store_id = ?"),
                params![store.id],
            )?;
        }
        Ok(())
    }

    fn create_store(
        connection: &Connection,
        store_name: &str,
        key_path: Option<KeyPath>,
        auto_increment: bool,
    ) -> Result<CreateObjectResult, Error> {
        let mut stmt = connection.prepare("SELECT * FROM object_store WHERE name = ?")?;
        if stmt.exists(params![store_name.to_string()])? {
            // Store already exists
            return Ok(CreateObjectResult::AlreadyExists);
        }
        connection.execute(
            "INSERT INTO object_store (name, key_path, auto_increment) VALUES (?, ?, ?)",
            params![
                store_name.to_string(),
                key_path.map(|v| postcard::to_stdvec(&v).unwrap()),
                auto_increment as i32
            ],
        )?;
        Ok(CreateObjectResult::Created)
    }

    fn delete_store(connection: &Connection, store_name: &str) -> Result<(), Error> {
        // https://www.w3.org/TR/IndexedDB-3/#dom-idbdatabase-deleteobjectstore
        // Step 7. Destroy store.
        let object_store = Self::object_store_by_name(connection, store_name)?;

        for table in ["index_data", "object_store_index", "object_data"] {
            connection.execute(
                &format!("DELETE FROM {table} WHERE object_store_id = ?"),
                params![object_store.id],
            )?;
        }
        let result = connection.execute(
            "DELETE FROM object_store WHERE id = ?",
            params![object_store.id],
        )?;
        if result == 0 {
            Err(Error::QueryReturnedNoRows)
        } else if result > 1 {
            Err(Error::QueryReturnedMoreThanOneRow)
        } else {
            Ok(())
        }
    }

    fn create_index(
        connection: &Connection,
        store_name: &str,
        index_name: String,
        key_path: KeyPath,
        unique: bool,
        multi_entry: bool,
    ) -> Result<CreateObjectResult, Error> {
        let object_store = Self::object_store_by_name(connection, store_name)?;

        let index_exists: bool = connection.query_row(
            "SELECT EXISTS(SELECT * FROM object_store_index WHERE name = ? AND object_store_id = ?)",
            params![index_name, object_store.id],
            |row| row.get(0),
        )?;
        if index_exists {
            return Ok(CreateObjectResult::AlreadyExists);
        }

        connection.execute(
            "INSERT INTO object_store_index (object_store_id, name, key_path, unique_index, multi_entry_index)\
            VALUES (?, ?, ?, ?, ?)",
            params![
                object_store.id,
                index_name,
                postcard::to_stdvec(&key_path).unwrap(),
                unique,
                multi_entry,
            ],
        )?;
        Ok(CreateObjectResult::Created)
    }

    fn rename_index(
        connection: &Connection,
        store_name: &str,
        index_name: &str,
        new_name: &str,
    ) -> Result<(), Error> {
        let object_store = Self::object_store_by_name(connection, store_name)?;

        // Rename the index if it exists
        let _ = connection.execute(
            "UPDATE object_store_index SET name = ? WHERE name = ? AND object_store_id = ?",
            params![new_name, index_name, object_store.id],
        )?;
        Ok(())
    }

    fn delete_index(
        connection: &Connection,
        store_name: &str,
        index_name: String,
    ) -> Result<(), Error> {
        let object_store = Self::object_store_by_name(connection, store_name)?;

        // Delete the index if it exists
        let Some(index) =
            Self::index_by_name(connection, object_store.id, &index_name).optional()?
        else {
            return Ok(());
        };
        connection.execute(
            "DELETE FROM index_data WHERE index_id = ?",
            params![index.id],
        )?;
        connection.execute(
            "DELETE FROM object_store_index WHERE id = ?",
            params![index.id],
        )?;
        Ok(())
    }

    fn run_request(
        connection: &Connection,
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
            if let Err(error) =
                Self::create_store(connection, &store_name, key_path, auto_increment)
            {
                let error = backend_error_from_sqlite_error(error);
                lock(failure).get_or_insert(error.clone());
                let _ = callback.send(error);
            }
            return;
        }

        let object_store = match Self::object_store_by_name(connection, &store_name) {
            Ok(store) => store,
            Err(Error::QueryReturnedNoRows) => {
                operation.notify_error(BackendError::StoreNotFound);
                return;
            },
            Err(error) => {
                operation.notify_error(backend_error_from_sqlite_error(error));
                return;
            },
        };
        match operation {
            AsyncOperation::ReadOnly(operation) => {
                Self::run_read(connection, &object_store, operation)
            },
            AsyncOperation::ReadWrite(operation) => {
                Self::run_write(connection, &object_store, operation)
            },
            AsyncOperation::Schema(operation) => {
                Self::run_schema_change(connection, &object_store, operation, failure)
            },
        }
    }

    fn run_read(
        connection: &Connection,
        store: &object_store_model::Model,
        operation: AsyncReadOnlyOperation,
    ) {
        let find = |index: Option<String>, range: &IndexedDBKeyRange, count, with_data| {
            Self::source(connection, store, index.as_deref())
                .and_then(|source| select(connection, source, range, None, count, with_data))
                .map_err(backend_error_from_sqlite_error)
        };
        match operation {
            AsyncReadOnlyOperation::GetItem {
                callback,
                index,
                key_range,
            } => {
                let _ = callback.send(
                    find(index, &key_range, 1, true)
                        .map(|found| found.into_iter().next().map(|found| found.data)),
                );
            },
            AsyncReadOnlyOperation::GetKey {
                callback,
                index,
                key_range,
            } => {
                let _ = callback.send(find(index, &key_range, 1, false).and_then(|found| {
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
            } => {
                let _ = callback.send(find(index, &key_range, count.unwrap_or(0), false).and_then(
                    |found| {
                        found
                            .iter()
                            .map(|found| decode_key(&found.primary_key))
                            .collect()
                    },
                ));
            },
            AsyncReadOnlyOperation::GetAllItems {
                callback,
                index,
                key_range,
                count,
            } => {
                let _ = callback.send(
                    find(index, &key_range, count.unwrap_or(0), true)
                        .map(|found| found.into_iter().map(|found| found.data).collect()),
                );
            },
            AsyncReadOnlyOperation::Count {
                callback,
                index,
                key_range,
            } => {
                let _ = callback.send(
                    Self::source(connection, store, index.as_deref())
                        .and_then(|source| query::count(connection, source, &key_range))
                        .map_err(backend_error_from_sqlite_error),
                );
            },
            AsyncReadOnlyOperation::Iterate {
                callback,
                index,
                key_range,
                step,
            } => {
                let found = Self::source(connection, store, index.as_deref())
                    .and_then(|source| {
                        select(
                            connection,
                            source,
                            &key_range,
                            Some(&step),
                            1,
                            !step.key_only,
                        )
                    })
                    .map_err(backend_error_from_sqlite_error);
                let to_record = |found: Found| {
                    Ok(IndexedDBRecord {
                        key: decode_key(&found.key)?,
                        primary_key: decode_key(&found.primary_key)?,
                        value: found.data,
                    })
                };
                let _ = callback
                    .send(found.and_then(|found| found.into_iter().map(to_record).collect()));
            },
        }
    }

    fn run_write(
        connection: &Connection,
        store: &object_store_model::Model,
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
                        if store.auto_increment == 0 {
                            if let Err(error) = callback.send(Err(BackendError::DbErr(
                                "Missing key for PutItem request".to_string(),
                            ))) {
                                warn!("Failed to send PutItem missing key error: {error:?}");
                            }
                            return;
                        }
                        let Some(next_key_generator_current_number) =
                            store.auto_increment.checked_add(1)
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
                            IndexedDBKeyType::Number(store.auto_increment as f64),
                            Some(next_key_generator_current_number),
                        )
                    },
                };
                let _ = callback.send(
                    Self::put_item(
                        connection,
                        store,
                        key,
                        value,
                        should_overwrite,
                        key_generator_current_number,
                        index_keys,
                    )
                    .map_err(backend_error_from_sqlite_error),
                );
            },
            AsyncReadWriteOperation::RemoveItem {
                callback,
                key_range,
            } => {
                let _ = callback.send(
                    Self::delete_item(connection, store, &key_range)
                        .map_err(backend_error_from_sqlite_error),
                );
            },
            AsyncReadWriteOperation::Clear(callback) => {
                let _ = callback
                    .send(Self::clear(connection, store).map_err(backend_error_from_sqlite_error));
            },
        }
    }

    fn run_schema_change(
        connection: &Connection,
        store: &object_store_model::Model,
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
                    select(connection, source, &range, None, count, true)
                        .map_err(backend_error_from_sqlite_error)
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
                if let Err(error) = Self::fill_index(connection, store, &index_name, records) {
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
                    connection,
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
                Self::delete_index(connection, &store.name, index_name),
            ),
            AsyncSchemaOperation::DeleteObjectStore { callback } => {
                (callback, Self::delete_store(connection, &store.name))
            },
            AsyncSchemaOperation::RenameIndex {
                index_name,
                new_name,
                callback,
            } => (
                callback,
                Self::rename_index(connection, &store.name, &index_name, &new_name),
            ),
            AsyncSchemaOperation::RenameObjectStore { callback, new_name } => (
                callback,
                connection
                    .execute(
                        "UPDATE object_store SET name = ? WHERE id = ?",
                        params![new_name, store.id],
                    )
                    .map(|_| ()),
            ),
        };
        if let Err(error) = result {
            let error = backend_error_from_sqlite_error(error);
            lock(failure).get_or_insert(error.clone());
            let _ = callback.send(error);
        }
    }
}

impl KvsEngine for SqliteEngine {
    type Error = Error;

    fn begin(&self, transaction: u64, mode: &IndexedDBTxnMode) -> Result<(), Self::Error> {
        if self.open_transaction.get() == Some(transaction) {
            return Ok(());
        }
        let connection = lock(&self.writer);
        if let Some(other) = self.open_transaction.take() {
            debug_assert!(false, "Transaction {other} should have ended.");
            connection.execute_batch("ROLLBACK")?;
        }
        connection.execute_batch("BEGIN IMMEDIATE")?;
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
        let result = match failure {
            Some(failure) => Err(failure),
            None => lock(&self.writer)
                .execute_batch("COMMIT")
                .map_err(backend_error_from_sqlite_error),
        };
        if result.is_err() {
            self.roll_back(transaction);
        } else {
            self.open_transaction.set(None);
            self.is_upgrade.set(false);
        }
        result
    }

    fn roll_back(&self, transaction: u64) {
        if self.open_transaction.get() != Some(transaction) {
            return;
        }
        let connection = lock(&self.writer);
        // SQLite does this by itself after some errors, such as a full disk.
        if !connection.is_autocommit() &&
            let Err(error) = connection.execute_batch("ROLLBACK")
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
        Self::create_store(&lock(&self.writer), store_name, key_path, auto_increment)
    }
    fn create_index(
        &self,
        store_name: &str,
        index_name: String,
        key_path: KeyPath,
        unique: bool,
        multi_entry: bool,
    ) -> Result<CreateObjectResult, Self::Error> {
        Self::create_index(
            &lock(&self.writer),
            store_name,
            index_name,
            key_path,
            unique,
            multi_entry,
        )
    }

    fn delete_store(&self, store_name: &str) -> Result<(), Self::Error> {
        Self::delete_store(&lock(&self.writer), store_name)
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
        if transaction.mode != IndexedDBTxnMode::Readonly || is_in_memory(&self.db_path) {
            let writer = self.writer.clone();
            let failure = self.failure.clone();
            self.write_pool.spawn(move || {
                let connection = lock(&writer);
                for request in transaction.requests {
                    Self::run_request(&connection, request, &failure);
                }
                drop(connection);
                on_complete();
            });
            return;
        }

        let path = self.db_path.clone();
        let readers = self.readers.clone();
        let failure = self.failure.clone();
        self.read_pool.spawn(move || {
            match take_reader(&readers, &path) {
                Ok(connection) => {
                    // In one transaction, SQLite takes its locks only once.
                    let _ = connection.execute_batch("BEGIN");
                    for request in transaction.requests {
                        Self::run_request(&connection, request, &failure);
                    }
                    let _ = connection.execute_batch("COMMIT");
                    give_back_reader(&readers, connection);
                },
                Err(error) => {
                    let error = backend_error_from_sqlite_error(error);
                    for request in transaction.requests {
                        request.operation.notify_error(error.clone());
                    }
                },
            }
            on_complete();
        });
    }

    fn key_generator_current_number(&self, store_name: &str) -> Option<i64> {
        self.read(|connection| Self::object_store_by_name(connection, store_name))
            .ok()
            .map(|store| store.auto_increment)
            .filter(|current_number| *current_number != 0)
    }

    fn set_key_generator_current_number(
        &self,
        store_name: &str,
        current_number: i64,
    ) -> Result<(), Self::Error> {
        let rows_affected = lock(&self.writer).execute(
            "UPDATE object_store SET auto_increment = ? WHERE name = ?",
            params![current_number, store_name],
        )?;
        match rows_affected {
            0 => Err(Error::QueryReturnedNoRows),
            1 => Ok(()),
            _ => Err(Error::QueryReturnedMoreThanOneRow),
        }
    }

    fn key_path(&self, store_name: &str) -> Option<KeyPath> {
        self.read(|connection| Self::object_store_by_name(connection, store_name))
            .ok()?
            .key_path
            .and_then(|key_path| postcard::from_bytes(&key_path).ok())
    }

    fn object_store_names(&self) -> Result<Vec<String>, Self::Error> {
        self.read(|connection| {
            connection
                .prepare_cached("SELECT name FROM object_store")?
                .query_map([], |row| row.get(0))?
                .collect()
        })
    }

    fn indexes(&self, store_name: &str) -> Result<Vec<IndexedDBIndex>, Self::Error> {
        self.read(|connection| {
            let object_store = Self::object_store_by_name(connection, store_name)?;
            Ok(Self::indexes_of_store(connection, object_store.id)?
                .into_iter()
                .map(|model| IndexedDBIndex {
                    name: model.name,
                    key_path: postcard::from_bytes(&model.key_path).unwrap(),
                    unique: model.unique_index,
                    multi_entry: model.multi_entry_index,
                })
                .collect())
        })
    }

    fn delete_index(&self, store_name: &str, index_name: String) -> Result<(), Self::Error> {
        Self::delete_index(&lock(&self.writer), store_name, index_name)
    }

    fn version(&self) -> Result<u64, Self::Error> {
        let version: i64 = self.read(|connection| {
            connection
                .prepare_cached("SELECT version FROM database LIMIT 1")?
                .query_row([], |row| row.get(0))
        })?;
        Ok(u64::from_ne_bytes(version.to_ne_bytes()))
    }

    fn set_version(&self, version: u64) -> Result<(), Self::Error> {
        let rows_affected = lock(&self.writer).execute(
            "UPDATE database SET version = ?",
            params![i64::from_ne_bytes(version.to_ne_bytes())],
        )?;
        if rows_affected == 0 {
            return Err(Error::QueryReturnedNoRows);
        }
        Ok(())
    }
}

fn get_db_status(connection: &Connection, op: i32) -> Result<i32, i32> {
    let mut p_curr = 0;
    let mut p_hiwater = 0;
    let res = unsafe {
        rusqlite::ffi::sqlite3_db_status(connection.handle(), op, &mut p_curr, &mut p_hiwater, 0)
    };
    if res != 0 { Err(res) } else { Ok(p_curr) }
}

impl MallocSizeOf for SqliteEngine {
    fn size_of(&self, ops: &mut MallocSizeOfOps) -> usize {
        // 48 KB (3.3.1 at https://sqlite.org/malloc.html)
        const DEFAULT_LOOKASIDE_SIZE: usize = 48 * 1024;
        let connection = lock(&self.writer);
        self.created_db_path.size_of(ops) +
            DEFAULT_LOOKASIDE_SIZE +
            get_db_status(
                &connection,
                rusqlite::ffi::SQLITE_DBSTATUS_CACHE_USED_SHARED,
            )
            .unwrap_or_default() as usize +
            get_db_status(&connection, rusqlite::ffi::SQLITE_DBSTATUS_SCHEMA_USED)
                .unwrap_or_default() as usize +
            get_db_status(&connection, rusqlite::ffi::SQLITE_DBSTATUS_STMT_USED).unwrap_or_default()
                as usize
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::Arc;

    use profile_traits::generic_callback::GenericCallback;
    use serde::{Deserialize, Serialize};
    use servo_base::generic_channel::{self, GenericReceiver, GenericSender};
    use servo_base::id::{PIPELINE_NAMESPACE, PipelineNamespace, PipelineNamespaceId, WebViewId};
    use servo_base::threadpool::ThreadPool;
    use servo_url::ImmutableOrigin;
    use storage_traits::client_storage::{
        ClientStorageThreadHandle, StorageIdentifier, StorageProxyMap, StorageType,
    };
    use storage_traits::indexeddb::{
        AsyncOperation, AsyncReadOnlyOperation, AsyncReadWriteOperation, CreateObjectResult,
        IndexedDBKeyRange, IndexedDBKeyType, IndexedDBTxnMode, KeyPath, PutItemResult,
    };
    use url::Host;

    use crate::ClientStorageThreadFactory;
    use crate::indexeddb::IndexedDBDescription;
    use crate::indexeddb::engines::sqlite::encoding;
    use crate::indexeddb::engines::sqlite::query::{Source, select};
    use crate::indexeddb::engines::{KvsEngine, KvsOperation, KvsTransaction, SqliteEngine};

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
        let storage_proxy_map = handle
            .obtain_a_storage_bottle_map(
                StorageType::Local,
                Some(WebViewId::new(servo_base::id::TEST_PAINTER_ID)),
                StorageIdentifier::IndexedDB,
                test_origin(),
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
            SqliteEngine::new(path.clone(), created, &info, get_pool()).unwrap()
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
        let db = SqliteEngine::new(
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
        let db = SqliteEngine::new(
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

    #[test]
    fn test_create_store() {
        let (_temp_dir, path, created, _proxy_map, _handle) = create_db("test_db".to_string());
        let thread_pool = get_pool();
        let db = SqliteEngine::new(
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
        let db = SqliteEngine::new(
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
        let db = SqliteEngine::new(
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
        let db = SqliteEngine::new(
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
        let db = SqliteEngine::new(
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
        let db = SqliteEngine::new(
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
        let object_store =
            SqliteEngine::object_store_by_name(&super::lock(&db.writer), "test_store")
                .expect("Failed to fetch store metadata");
        SqliteEngine::put_item(
            &super::lock(&db.writer),
            &object_store,
            IndexedDBKeyType::Number(1.0),
            vec![1, 2, 3],
            true,
            None,
            vec![],
        )
        .expect("Failed to insert item");

        let row_count_before: i64 = super::lock(&db.writer)
            .query_row(
                "SELECT COUNT(*) FROM object_data WHERE object_store_id = ?",
                rusqlite::params![object_store.id],
                |row| row.get(0),
            )
            .expect("Failed to count rows before delete");
        assert_eq!(row_count_before, 1);

        db.delete_store("test_store")
            .expect("Failed to delete store");

        let row_count_after: i64 = super::lock(&db.writer)
            .query_row(
                "SELECT COUNT(*) FROM object_data WHERE object_store_id = ?",
                rusqlite::params![object_store.id],
                |row| row.get(0),
            )
            .expect("Failed to count rows after delete");
        assert_eq!(row_count_after, 0);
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
        let db = SqliteEngine::new(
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
            let db = SqliteEngine::new(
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
            let store = SqliteEngine::object_store_by_name(&super::lock(&db.writer), store_name)
                .expect("Failed to get object store");

            for key in 1..=10 {
                SqliteEngine::put_item(
                    &super::lock(&db.writer),
                    &store,
                    IndexedDBKeyType::Number(key as f64),
                    vec![key as u8],
                    false,
                    None,
                    vec![],
                )
                .expect("Failed to seed object store");
            }

            SqliteEngine::delete_item(
                &super::lock(&db.writer),
                &store,
                &IndexedDBKeyRange::new(
                    Some(IndexedDBKeyType::Number(lower as f64)),
                    Some(IndexedDBKeyType::Number(upper as f64)),
                    lower_open,
                    upper_open,
                ),
            )
            .expect("Failed to delete key range");

            select(
                &super::lock(&db.writer),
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
