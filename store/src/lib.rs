//! Files that keep records, on top of redb, which is written in Rust. Sanderling's first versions
//! used SQLite. `sqlite` reads what they have left, and `earlier` keeps account of it. With
//! `leveldb` and `snappy` it also reads what other browsers have stored.

pub mod earlier;
pub mod leveldb;
pub mod snappy;
pub mod sqlite;

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, Once, PoisonError, RwLock, Weak};
use std::thread;
use std::time::{Duration, Instant};

pub use redb;
use redb::backends::InMemoryBackend;
use redb::{
    CompactionMode, Database, DatabaseError, Durability, Error, ReadTransaction, ReadableDatabase,
    StorageError, TransactionError, WriteTransaction,
};

/// How long changes wait until they are safe from a power cut or a crash, so that many of them
/// cost one wait for the disk.
const SAVE_AFTER: Duration = Duration::from_millis(200);
/// How long to wait for another process that is about to close the file.
const LONGEST_WAIT: Duration = Duration::from_secs(2);
/// How much larger a file has to be than it was for `compact` to do something. It waits for the disk
/// ten times and more, which on Windows made closing the browser take a second longer.
const LARGER: u64 = 64 << 20;

type Result<T> = std::result::Result<T, Error>;

/// A file with tables. Whoever opens the same file in this process gets the same `Store`. Another
/// process cannot open it at the same time.
///
/// A committed change can be read at once, and is all there or not at all after a crash. It gets
/// to the disk a moment later, with those that came after it, unless `commit_now` is used.
pub struct Store {
    /// None if it is only in memory.
    path: Option<PathBuf>,
    cache_size: usize,
    /// The size of the file when it was opened or last made compact.
    size: AtomicU64,
    /// None after `close`, or if it could not be opened again.
    database: RwLock<Option<Database>>,
    is_closed: AtomicBool,
    /// Whether there are changes that are not on the disk yet.
    has_changes: AtomicBool,
}

static OPEN: LazyLock<Mutex<HashMap<PathBuf, Weak<Store>>>> = LazyLock::new(Mutex::default);
/// Tells those who want to open a file that it has been closed.
static CLOSED: Condvar = Condvar::new();

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn size_of(path: &Path) -> u64 {
    path.metadata().map_or(0, |metadata| metadata.len())
}

/// Whether the file is of no use as it is.
fn is_damaged(error: &DatabaseError) -> bool {
    match error {
        DatabaseError::Storage(StorageError::Corrupted(_)) | DatabaseError::UpgradeRequired(_) => {
            true
        }
        DatabaseError::Storage(StorageError::Io(error)) => matches!(
            error.kind(),
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
        ),
        _ => false,
    }
}

fn open_file(path: &Path, cache_size: usize) -> std::result::Result<Database, DatabaseError> {
    let started = Instant::now();
    loop {
        let result = Database::builder().set_cache_size(cache_size).create(path);
        match result {
            Err(DatabaseError::DatabaseAlreadyOpen) if started.elapsed() < LONGEST_WAIT => {
                thread::sleep(Duration::from_millis(10));
            }
            result => return result,
        }
    }
}

impl Store {
    /// Opens a file, or makes it. A damaged one is put aside, and not deleted, because it may
    /// still be of use to someone. `cache_size` is the most memory that it takes, in bytes.
    pub fn open(path: &Path, cache_size: usize) -> Result<Arc<Self>> {
        let mut all = lock(&OPEN);
        all.retain(|_, store| store.strong_count() > 0);
        while let Some(store) = all.get(path).and_then(Weak::upgrade) {
            if !store.is_closed.load(Ordering::Acquire) {
                return Ok(store);
            }
            all = CLOSED.wait(all).unwrap_or_else(PoisonError::into_inner);
        }
        let database = match open_file(path, cache_size) {
            Err(error) if is_damaged(&error) => {
                let aside = path.with_extension("damaged.redb");
                log::error!(
                    "{} is damaged and now in {}: {error}",
                    path.display(),
                    aside.display()
                );
                std::fs::rename(path, aside)?;
                open_file(path, cache_size)?
            }
            result => result?,
        };
        let store = Self::with(Some(path.to_owned()), cache_size, database);
        all.insert(path.to_owned(), Arc::downgrade(&store));
        Ok(store)
    }

    /// Makes one that nobody else sees and that never reaches the disk.
    pub fn in_memory() -> Result<Arc<Self>> {
        // What is read is in memory already.
        let cache_size = 1 << 20;
        let database = Database::builder()
            .set_cache_size(cache_size)
            .create_with_backend(InMemoryBackend::new())?;
        Ok(Self::with(None, cache_size, database))
    }

    fn with(path: Option<PathBuf>, cache_size: usize, database: Database) -> Arc<Self> {
        let size = path.as_deref().map_or(0, size_of);
        Arc::new(Self {
            path,
            cache_size,
            size: AtomicU64::new(size),
            database: RwLock::new(Some(database)),
            is_closed: AtomicBool::new(false),
            has_changes: AtomicBool::new(false),
        })
    }

    pub fn is_in_memory(&self) -> bool {
        self.path.is_none()
    }

    /// The memory that it takes, in bytes.
    pub fn memory(&self) -> usize {
        let database = self.database.read().unwrap_or_else(PoisonError::into_inner);
        database
            .as_ref()
            .map_or(0, |database| database.cache_stats().used_bytes())
    }

    /// After an error of the disk, such as a full one, redb refuses everything until the file is
    /// opened again.
    fn run<T>(
        &self,
        run: impl Fn(&Database) -> std::result::Result<T, TransactionError>,
    ) -> Result<T> {
        {
            let database = self.database.read().unwrap_or_else(PoisonError::into_inner);
            if self.is_closed.load(Ordering::Acquire) {
                return Err(Error::DatabaseClosed);
            }
            match database.as_ref().map(&run) {
                None
                | Some(Err(TransactionError::Storage(
                    StorageError::PreviousIo | StorageError::DatabaseClosed,
                ))) => {}
                Some(result) => return Ok(result?),
            }
        }
        let Some(path) = &self.path else {
            return Err(Error::DatabaseClosed);
        };
        let mut database = self
            .database
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if self.is_closed.load(Ordering::Acquire) {
            return Err(Error::DatabaseClosed);
        }
        *database = None;
        let new = open_file(path, self.cache_size)?;
        let result = run(&new);
        *database = Some(new);
        Ok(result?)
    }

    pub fn read(&self) -> Result<ReadTransaction> {
        self.run(ReadableDatabase::begin_read)
    }

    /// Starts a change, once there is no other. Without a commit, all of it is undone.
    pub fn change(&self) -> Result<WriteTransaction> {
        self.run(Database::begin_write)
    }

    pub fn commit(self: &Arc<Self>, mut change: WriteTransaction) -> Result<()> {
        if self.is_in_memory() || change.set_durability(Durability::None).is_err() {
            return self.commit_now(change);
        }
        change.commit()?;
        if !self.has_changes.swap(true, Ordering::AcqRel) {
            save_later(self);
        }
        Ok(())
    }

    /// Sanderling: commits with `Durability::None` without scheduling a periodic `StoreSaver`
    /// `FlushFileBuffers` (`fsync`). Changes are visible to readers immediately and become durable
    /// when `save()` is called or when the `Store` is cleanly closed/dropped. Intended for
    /// throwaway caches such as the HTTP disk cache.
    pub fn commit_non_durable(&self, mut change: WriteTransaction) -> Result<()> {
        if self.is_in_memory() || change.set_durability(Durability::None).is_err() {
            return self.commit_now(change);
        }
        change.commit()?;
        self.has_changes.store(true, Ordering::Release);
        Ok(())
    }

    /// Returns once the change is on the disk.
    pub fn commit_now(&self, mut change: WriteTransaction) -> Result<()> {
        // This is the default, so there is nothing to do if it fails.
        let _ = change.set_durability(Durability::Immediate);
        self.has_changes.store(false, Ordering::Release);
        Ok(change.commit()?)
    }

    /// Returns once all changes are on the disk. Waits for a change that has not been committed.
    pub fn save(&self) -> Result<()> {
        if self.is_in_memory() || !self.has_changes.load(Ordering::Acquire) {
            return Ok(());
        }
        self.commit_now(self.change()?)
    }

    /// Saves everything and lets go of the file, so that it can be deleted. Others who have this
    /// `Store` get errors from then on. One in memory stays as long as someone has it.
    pub fn close(&self) {
        let Some(path) = &self.path else { return };
        self.is_closed.store(true, Ordering::Release);
        // Without the lock, so that many can close at the same time. This waits for the disk.
        self.let_go();
        let mut all = lock(&OPEN);
        if all
            .get(path)
            .is_some_and(|store| std::ptr::eq(store.as_ptr(), self))
        {
            all.remove(path);
        }
        drop(all);
        CLOSED.notify_all();
    }

    /// Gives back the space that a file has too much if it has grown a lot: it doubles in size when
    /// it is full. `close` does this too. Does nothing while someone reads or changes something.
    pub fn compact(&self) {
        let mut database = self
            .database
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        self.make_compact(&mut database);
    }

    fn make_compact(&self, database: &mut Option<Database>) {
        let (Some(database), Some(path)) = (database, &self.path) else {
            return;
        };
        if size_of(path) <= self.size.load(Ordering::Relaxed) + LARGER {
            return;
        }
        match database.compact(CompactionMode::Balanced) {
            Ok(_) => self.size.store(size_of(path), Ordering::Relaxed),
            // It only stays as large as it is.
            Err(error) => log::warn!("could not make {} compact: {error}", path.display()),
        }
    }

    fn let_go(&self) {
        let mut database = self
            .database
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        self.make_compact(&mut database);
        *database = None;
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        self.let_go();
    }
}

/// What a thread of its own is to save soon.
static WAITING: (Mutex<Vec<Weak<Store>>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());

fn save_later(store: &Arc<Store>) {
    static START: Once = Once::new();
    START.call_once(|| {
        let thread = thread::Builder::new().name("StoreSaver".into());
        if let Err(error) = thread.spawn(save_waiting) {
            log::error!("could not start saving: {error}");
        }
    });
    lock(&WAITING.0).push(Arc::downgrade(store));
    WAITING.1.notify_one();
}

fn save_waiting() {
    loop {
        let mut waiting = lock(&WAITING.0);
        while waiting.is_empty() {
            waiting = WAITING
                .1
                .wait(waiting)
                .unwrap_or_else(PoisonError::into_inner);
        }
        drop(waiting);
        thread::sleep(SAVE_AFTER);
        let stores = std::mem::take(&mut *lock(&WAITING.0));
        for store in stores.iter().filter_map(Weak::upgrade) {
            if !store.has_changes.load(Ordering::Acquire) {
                continue;
            }
            // A page can keep a change open for long, and other files should not wait for it.
            match store.run(Database::try_begin_write) {
                Ok(change) => {
                    if let Err(error) = store.commit_now(change) {
                        log::error!("could not save: {error}");
                    }
                }
                Err(Error::WouldBlock) => lock(&WAITING.0).push(Arc::downgrade(&store)),
                Err(Error::DatabaseClosed) => {}
                Err(error) => log::error!("could not save: {error}"),
            }
        }
    }
}
