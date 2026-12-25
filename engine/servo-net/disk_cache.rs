/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use log::error;
use malloc_size_of_derive::MallocSizeOf;
use rusqlite::Row;
use rustc_hash::{FxHashMap, FxHashSet};
use sea_query::{
    ColumnDef, Expr, ExprTrait, Iden, OnConflict, Order, Query, SqliteQueryBuilder, Table,
};
use sea_query_rusqlite::RusqliteBinder;
use servo_config::pref;
use servo_url::ServoUrl;
use tokio::sync::{Mutex as TokioMutex, RwLock as TokioRwLock};

use crate::http_cache::{
    CacheEntry, CacheKey, CachedResource, HttpCacheAssignment, MemoryCacheLifecycle,
};

/// Changed for Sanderling: how long the rows of entries that went to memory stay. By then, the page
/// that wanted them has most of them, and one transaction deletes all.
const DELETE_AFTER: Duration = Duration::from_secs(5);

#[derive(MallocSizeOf)]
pub(crate) struct DiskCacheMetadata {
    key: CacheKey,
    /// The size of the serialization or the exact size from the cache metadata.
    size: usize,
}

impl TryFrom<&Row<'_>> for DiskCacheMetadata {
    type Error = rusqlite::Error;

    fn try_from(row: &Row) -> Result<Self, Self::Error> {
        let s: String = row.get("key")?;
        let url = ServoUrl::parse(&s).map_err(|_| rusqlite::Error::InvalidQuery)?;
        Ok(Self {
            key: CacheKey::from_url(url),
            size: row.get("size")?,
        })
    }
}

/// This data structure will be per [`HttpCacheAssignment`]. Currently, we only store HttpCacheAssignment::Public and otherwise return zero.
/// As this data structure stores the state of the cache, if other instances share the same sqlite database, special care has to be taken
/// to ensure conistency.
#[derive(MallocSizeOf)]
struct DiskCacheInner {
    index: DiskCacheIndex,
    /// Entries that are in memory now, and whose rows are still to be deleted.
    taken: FxHashSet<CacheKey>,
    #[ignore_malloc_size_of = "Find a better way"]
    db: rusqlite::Connection,
    cache_assignment: HttpCacheAssignment,
}

/// Changed for Sanderling: what is in the database, so that nothing has to be asked for or added up
/// there. SQLite finds the size of an entry behind its data. Adding up the sizes read all of the file,
/// and that happened for each entry that a page wanted.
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
    fn insert(&mut self, DiskCacheMetadata { key, size }: DiskCacheMetadata) {
        self.remove(&key);
        self.entries.insert(key.clone(), (self.next_place, size));
        self.by_age.insert(self.next_place, key);
        self.next_place += 1;
        self.size += size;
    }

    fn remove(&mut self, key: &CacheKey) -> bool {
        let Some((place, size)) = self.entries.remove(key) else {
            return false;
        };
        self.by_age.remove(&place);
        self.size -= size;
        true
    }

    fn remove_oldest(&mut self) -> Option<CacheKey> {
        let key = self.by_age.first_key_value()?.1.clone();
        self.remove(&key);
        Some(key)
    }
}

impl DiskCacheInner {
    fn delete(&self, keys: impl IntoIterator<Item = CacheKey>) {
        let keys: Vec<_> = keys.into_iter().collect();
        if keys.is_empty() {
            return;
        }
        let (query, values) = Query::delete()
            .from_table(DiskCacheTable::Table)
            .and_where(Expr::col(DiskCacheTable::Key).is_in(keys.iter().map(|key| key.as_ref())))
            .build_rusqlite(SqliteQueryBuilder);
        if self
            .db
            .execute(query.as_str(), &*values.as_params())
            .is_err()
        {
            error!("Could not delete disk cache entries");
        }
    }

    fn delete_taken(&mut self) {
        let taken = std::mem::take(&mut self.taken);
        self.delete(taken);
    }
}

#[derive(MallocSizeOf)]
/// A struct representing the disk cache.
pub(crate) struct DiskCache {
    path: PathBuf,
    max_size: usize,
    // the non constant data.
    inner: TokioMutex<DiskCacheInner>,
}

/// Identifications for sea_query of the cache table.
enum DiskCacheTable {
    Table,
    Key,
    Data,
    Size,
    InsertionTimestamp,
}

// Mapping between Enum variant and its corresponding string value
impl Iden for DiskCacheTable {
    fn unquoted(&self) -> &str {
        match self {
            DiskCacheTable::Table => "disk_cache",
            DiskCacheTable::Key => "key",
            DiskCacheTable::Data => "data",
            DiskCacheTable::Size => "size",
            DiskCacheTable::InsertionTimestamp => "insertion_timestamp",
        }
    }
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
            path.set_file_name("cache.sqlite3");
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
    /// Creates the sqlite table if it does not exist and starts the db connection.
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

            let Ok(db) = rusqlite::Connection::open(&disk_cache_path) else {
                error!("Could not open disk cache database");
                return (None, MemoryCacheLifecycle::empty());
            };

            // Changed for Sanderling: `execute` refuses statements that return something. Losing
            // the latest entries in a power cut is fine, and much faster than waiting for the disk.
            let _ = db.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;");
            let query = Table::create()
                .table(DiskCacheTable::Table)
                .if_not_exists()
                .col(
                    ColumnDef::new(DiskCacheTable::Key)
                        .text()
                        .not_null()
                        .primary_key(),
                )
                .col(ColumnDef::new(DiskCacheTable::Data).blob().not_null())
                .col(ColumnDef::new(DiskCacheTable::Size).integer().not_null())
                .col(
                    ColumnDef::new(DiskCacheTable::InsertionTimestamp)
                        .integer()
                        .not_null(),
                )
                .build(SqliteQueryBuilder);
            if let Err(e) = db.execute(query.as_str(), ()) {
                error!("Could not create table. DB Error {:?}", e);
                return (None, MemoryCacheLifecycle::empty());
            }

            // Changed for Sanderling: with this index, the query below does not read the data.
            let _ = db.execute_batch(
                "CREATE INDEX IF NOT EXISTS disk_cache_index \
                 ON disk_cache (insertion_timestamp, key, size)",
            );

            let (query, values) = Query::select()
                .columns([DiskCacheTable::Key, DiskCacheTable::Size])
                .from(DiskCacheTable::Table)
                // Changed for Sanderling: the oldest come first, and go first.
                .order_by(DiskCacheTable::InsertionTimestamp, Order::Asc)
                .build_rusqlite(SqliteQueryBuilder);

            let mut index = DiskCacheIndex::default();
            {
                let Ok(mut st) = db.prepare(query.as_str()) else {
                    error!("Could not get disk data");
                    return (None, MemoryCacheLifecycle::empty());
                };
                // Changed for Sanderling: a damaged file must not keep the browser from starting.
                let Ok(rows) =
                    st.query_map(&*values.as_params(), |row| DiskCacheMetadata::try_from(row))
                else {
                    error!("Could not read disk data");
                    return (None, MemoryCacheLifecycle::empty());
                };
                for entry in rows.filter_map(Result::ok) {
                    index.insert(entry);
                }
            }
            let inner = DiskCacheInner {
                index,
                taken: FxHashSet::default(),
                db,
                cache_assignment,
            };
            let disk_cache_data = std::sync::Arc::new(DiskCache {
                inner: TokioMutex::new(inner),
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

    /// Restores a cache entry from the disk if it exists, and removes it there.
    #[servo_tracing::instrument(skip(self))]
    pub(crate) async fn get(
        self: &Arc<Self>,
        key: CacheKey,
    ) -> Option<Arc<TokioRwLock<Vec<CachedResource>>>> {
        let bytes = {
            let mut inner = self.inner.lock().await;
            if !inner.index.remove(&key) {
                return None;
            }
            let _span = profile_traits::trace_span!("query disk cache").entered();
            let (query, query_values) = Query::select()
                .columns([DiskCacheTable::Data])
                .from(DiskCacheTable::Table)
                .and_where(Expr::col(DiskCacheTable::Key).eq(key.as_ref()))
                .build_rusqlite(SqliteQueryBuilder);
            let bytes: Option<Vec<u8>> = inner
                .db
                .prepare_cached(query.as_str())
                .and_then(|mut statement| {
                    statement.query_one(&*query_values.as_params(), |row| row.get("data"))
                })
                .ok();
            if inner.taken.is_empty() {
                let this = self.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(DELETE_AFTER).await;
                    this.inner.lock().await.delete_taken();
                });
            }
            inner.taken.insert(key);
            bytes?
        };
        let _span = profile_traits::trace_span!("deserialize cache request").entered();
        let Ok(value) = postcard::from_bytes(&bytes) else {
            error!("Could not deserialize cached resource");
            return None;
        };
        let deserialized_vec_cached_response = std::sync::Arc::new(TokioRwLock::new(value));

        Some(deserialized_vec_cached_response)
    }

    /// Stores a [`CacheEntry`]` to disk.
    #[servo_tracing::instrument(skip(self))]
    pub(crate) async fn store(&self, key: CacheKey, entry: CacheEntry) {
        let entry = entry.read().await;
        let data_to_serialize: Vec<&CachedResource> = entry
            .iter()
            .filter(|cached_resource| cached_resource.may_be_saved())
            .collect();
        let Ok(data) = postcard::to_stdvec(&*data_to_serialize) else {
            error!("Could not deserialize value");
            return;
        };

        {
            let mut inner = self.inner.lock().await;
            let data_size = data.len();

            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_secs())
                .unwrap_or(0);
            let (query, params) = Query::insert()
                .into_table(DiskCacheTable::Table)
                .columns([
                    DiskCacheTable::Key,
                    DiskCacheTable::Data,
                    DiskCacheTable::Size,
                    DiskCacheTable::InsertionTimestamp,
                ])
                .on_conflict(
                    OnConflict::column(DiskCacheTable::Key)
                        .update_columns([
                            DiskCacheTable::Data,
                            DiskCacheTable::Data,
                            DiskCacheTable::Size,
                            DiskCacheTable::InsertionTimestamp,
                        ])
                        .to_owned(),
                )
                .values_panic([
                    key.as_ref().into(),
                    data.into(),
                    (data_size as u32).into(),
                    timestamp.into(),
                ])
                .build_rusqlite(SqliteQueryBuilder);

            if let Err(e) = inner.db.execute(query.as_str(), &*params.as_params()) {
                error!("Could not insert cache data. Error {}", e);
            }
            inner.taken.remove(&key);
            inner.index.insert(DiskCacheMetadata {
                key,
                size: data_size,
            });
        }
        self.delete_until_cache_size().await;
    }

    /// Deletes data from the cache until the size is <= max_size
    #[servo_tracing::instrument(skip(self))]
    async fn delete_until_cache_size(&self) {
        let mut inner = self.inner.lock().await;
        let mut keys_to_delete = vec![];
        while self.max_size < inner.index.size &&
            let Some(key) = inner.index.remove_oldest()
        {
            keys_to_delete.push(key);
        }
        inner.delete(keys_to_delete);
    }

    /// Deletes the rows of entries that are in memory, when the browser closes.
    pub(crate) async fn delete_taken(&self) {
        self.inner.lock().await.delete_taken();
    }

    /// Clears the disk cache.
    /// Should only be called in sync context and will panic.
    #[servo_tracing::instrument(skip(self))]
    pub(crate) fn clear(&self) {
        let mut inner = self.inner.blocking_lock();
        let (query, params) = Query::delete()
            .from_table(DiskCacheTable::Table)
            .build_rusqlite(SqliteQueryBuilder);
        if inner
            .db
            .execute(query.as_str(), &*params.as_params())
            .is_err()
        {
            error!("Could not clear disk cache");
        }
        inner.index = DiskCacheIndex::default();
        inner.taken.clear();
    }
}
