//! Keeps account of which SQLite files of Sanderling's first versions have been carried over.
//!
//! The old files stay where they are for some time, because an update that does not start is taken
//! back, and the version before can only read those. If it has run and changed them since, they
//! count again: they hold what the user did last.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use redb::{Error, ReadableTable, TableDefinition, TableError, WriteTransaction};

use crate::Store;
use crate::sqlite::files_of;

/// For each file, by a name that its owner chooses, what it looked like and when it was carried
/// over, in seconds since 1970. The time is 0 if it could not be read.
const EARLIER: TableDefinition<&str, (&str, u64)> = TableDefinition::new("earlier");

/// How long the old files stay.
const KEEP: Duration = Duration::from_secs(14 * 24 * 3600);

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs())
}

/// The sizes and times of the files. None if there is no database.
fn look(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    let [file, wal, _, journal] = files_of(path);
    let mut look = String::new();
    for file in [file, wal, journal] {
        if let Ok(about) = file.metadata() {
            let time = about.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
            look += &format!("{} {};", about.len(), time.as_nanos());
        }
    }
    Some(look)
}

/// Deletes an SQLite database and what belongs to it.
pub fn delete(path: &Path) {
    for file in files_of(path) {
        if let Err(error) = std::fs::remove_file(&file)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("could not delete {}: {error}", file.display());
        }
    }
}

/// Whether the SQLite file at this path is to be carried over now. Deletes it when that was long
/// ago.
pub fn is_due(store: &Store, name: &str, path: &Path) -> Result<bool, Error> {
    let Some(look) = look(path) else {
        return Ok(false);
    };
    let table = match store.read()?.open_table(EARLIER) {
        Ok(table) => table,
        Err(TableError::TableDoesNotExist(_)) => return Ok(true),
        Err(error) => return Err(error.into()),
    };
    let Some(entry) = table.get(name)? else {
        return Ok(true);
    };
    let (before, time) = entry.value();
    if before != look {
        return Ok(true);
    }
    // A version that seals files only follows one that does not need the old ones.
    let is_of_use = !sanderling_vault::seals();
    if time != 0 && (!is_of_use || now().saturating_sub(time) > KEEP.as_secs()) {
        delete(path);
    }
    Ok(false)
}

/// Notes in the same change that a file has been carried over, or that it is damaged.
pub fn note(
    change: &WriteTransaction,
    name: &str,
    path: &Path,
    is_damaged: bool,
) -> Result<(), Error> {
    if let Some(look) = look(path) {
        let time = if is_damaged { 0 } else { now() };
        let mut table = change.open_table(EARLIER)?;
        table.insert(name, (look.as_str(), time))?;
    }
    Ok(())
}

/// Forgets a file that is deleted with all it held.
pub fn forget(change: &WriteTransaction, name: &str) -> Result<(), Error> {
    change.open_table(EARLIER)?.remove(name)?;
    Ok(())
}
