/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: what the kinds of storage have in common. They used SQLite before.

use std::collections::HashMap;
use std::fmt;
use std::io::{Error as IoError, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use sanderling_store::redb::{self, CommitError, StorageError, TableError, TransactionError};
use sanderling_store::{Store, sqlite};

#[derive(Debug)]
pub enum StoreError {
    Redb(Box<redb::Error>),
    /// From the file of an earlier version.
    Earlier(sqlite::Error),
    /// The object store or the like is not there.
    NotFound,
    /// What is stored makes no sense.
    Damaged(&'static str),
}

impl fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Redb(error) => write!(formatter, "{error}"),
            Self::Earlier(error) => write!(formatter, "{error}"),
            Self::NotFound => write!(formatter, "Not found"),
            Self::Damaged(what) => write!(formatter, "Damaged: {what}"),
        }
    }
}

impl std::error::Error for StoreError {}

macro_rules! from_errors_of_redb {
    ($($error:ty),*) => {
        $(impl From<$error> for StoreError {
            fn from(error: $error) -> Self {
                Self::Redb(Box::new(error.into()))
            }
        })*
    };
}

from_errors_of_redb!(
    redb::Error,
    CommitError,
    StorageError,
    TableError,
    TransactionError
);

impl From<sqlite::Error> for StoreError {
    fn from(error: sqlite::Error) -> Self {
        Self::Earlier(error)
    }
}

impl StoreError {
    pub(crate) fn is_disk_full(&self) -> bool {
        let is_full = |error: &IoError| {
            matches!(
                error.kind(),
                ErrorKind::StorageFull | ErrorKind::QuotaExceeded
            )
        };
        match self {
            Self::Redb(error) => match &**error {
                redb::Error::Io(error) => is_full(error),
                _ => false,
            },
            Self::Earlier(sqlite::Error::Io(error)) => is_full(error),
            _ => false,
        }
    }

    /// Whether trying again cannot help.
    pub(crate) fn is_damage(&self) -> bool {
        match self {
            Self::Damaged(_) => true,
            Self::Earlier(error) => !matches!(error, sqlite::Error::Io(_)),
            _ => false,
        }
    }
}

/// The databases that are only in the memory of this process, for a browser without a
/// configuration folder. They last until they are deleted or the storage thread that made them
/// ends.
static IN_MEMORY: LazyLock<Mutex<HashMap<PathBuf, Arc<Store>>>> = LazyLock::new(Mutex::default);

pub(crate) const IN_MEMORY_FOLDER: &str = "in-memory:";

/// Makes a database in memory, and returns the path that it is known by.
pub(crate) fn make_in_memory() -> Result<PathBuf, StoreError> {
    let path = Path::new(IN_MEMORY_FOLDER).join(uuid::Uuid::new_v4().to_string());
    let mut all = IN_MEMORY.lock().unwrap_or_else(PoisonError::into_inner);
    all.insert(path.clone(), Store::in_memory()?);
    Ok(path)
}

pub(crate) fn delete_in_memory(path: &Path) {
    let mut all = IN_MEMORY.lock().unwrap_or_else(PoisonError::into_inner);
    all.remove(path);
}

/// None if the path is one of a file.
pub(crate) fn open_in_memory(path: &Path) -> Option<Result<Arc<Store>, StoreError>> {
    if !path.starts_with(IN_MEMORY_FOLDER) {
        return None;
    }
    let all = IN_MEMORY.lock().unwrap_or_else(PoisonError::into_inner);
    Some(match all.get(path) {
        Some(store) => Ok(store.clone()),
        // It has been deleted, while a page was about to open it.
        None => Store::in_memory().map_err(StoreError::from),
    })
}
