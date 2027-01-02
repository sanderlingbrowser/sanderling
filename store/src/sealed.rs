//! Files that are encrypted, see `vault/`. For redb they look like any other storage.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use redb::backends::FileBackend;
use redb::{BackendError, StorageBackend};
use sanderling_vault::{Failure, HEAD, Pages, is_sealed};

const BLOCK: u64 = 16;
/// How much is encrypted or copied at once.
const PART: usize = 1 << 20;

type Result<T> = std::result::Result<T, BackendError>;

/// The part of the file after the head, decrypted.
#[derive(Debug)]
pub struct Sealed {
    file: FileBackend,
    pages: Pages,
    /// For what does not start or end between two blocks, which is read before it is written.
    edges: Mutex<()>,
}

fn open_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    options.open(path)
}

impl Sealed {
    pub fn is_at(path: &Path) -> io::Result<bool> {
        let mut head = Vec::new();
        File::open(path)?.take(HEAD as u64).read_to_end(&mut head)?;
        Ok(is_sealed(&head))
    }

    /// None if the file is there and not sealed.
    pub fn open(path: &Path) -> io::Result<Option<Self>> {
        let mut file = open_file(path)?;
        let mut head = Vec::new();
        (&mut file).take(HEAD as u64).read_to_end(&mut head)?;
        if !is_sealed(&head) {
            return Ok(None);
        }
        let pages = Pages::of(&head)?;
        if head.len() < HEAD {
            return Err(Failure::Lost.into());
        }
        Ok(Some(Self::with(file, pages)))
    }

    /// Puts a head into a file that is empty.
    pub fn new(path: &Path) -> io::Result<Self> {
        let mut file = open_file(path)?;
        let (pages, head) = Pages::new()?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&head)?;
        // Without it, everything that comes after it is of no use.
        file.sync_all()?;
        Ok(Self::with(file, pages))
    }

    fn with(file: File, pages: Pages) -> Self {
        Self {
            file: FileBackend::new(file),
            pages,
            edges: Mutex::default(),
        }
    }

    /// The whole blocks that a part of the content is in, and where it starts in them.
    fn around(offset: u64, length: usize) -> (u64, usize, usize) {
        let start = offset - offset % BLOCK;
        let skipped = (offset - start) as usize;
        let whole = (skipped + length).next_multiple_of(BLOCK as usize);
        (start, skipped, whole)
    }

    fn read_blocks(&self, start: u64, out: &mut [u8]) -> Result<()> {
        self.file.read(HEAD as u64 + start, out)?;
        self.pages.decrypt(start, out);
        Ok(())
    }
}

impl StorageBackend for Sealed {
    fn len(&self) -> Result<u64> {
        Ok(self.file.len()?.saturating_sub(HEAD as u64))
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> Result<()> {
        let (start, skipped, whole) = Self::around(offset, out.len());
        if whole == out.len() {
            return self.read_blocks(start, out);
        }
        let mut blocks = vec![0; whole];
        self.read_blocks(start, &mut blocks)?;
        out.copy_from_slice(&blocks[skipped..skipped + out.len()]);
        Ok(())
    }

    fn set_len(&self, len: u64) -> Result<()> {
        // redb's files consist of pages.
        if !len.is_multiple_of(BLOCK) {
            return Err(BackendError::Io(io::ErrorKind::InvalidInput.into()));
        }
        // New parts are zeros, which `Pages` leaves as they are.
        self.file.set_len(HEAD as u64 + len)
    }

    fn sync_data(&self) -> Result<()> {
        self.file.sync_data()
    }

    fn write(&self, offset: u64, data: &[u8]) -> Result<()> {
        let (start, skipped, whole) = Self::around(offset, data.len());
        let mut blocks = vec![0; whole];
        let _edges = (whole != data.len())
            .then(|| self.edges.lock().unwrap_or_else(PoisonError::into_inner));
        if whole != data.len() {
            let last = whole - BLOCK as usize;
            self.read_blocks(start, &mut blocks[..BLOCK as usize])?;
            self.read_blocks(start + last as u64, &mut blocks[last..])?;
        }
        blocks[skipped..skipped + data.len()].copy_from_slice(data);
        self.pages.encrypt(start, &mut blocks);
        self.file.write(HEAD as u64 + start, &blocks)
    }

    fn close(&self) -> Result<()> {
        self.file.close()
    }

    // The ranges are only names for locks, far behind the end of any file.

    fn try_lock_range(&self, start: Bound<u64>, end: Bound<u64>) -> Result<bool> {
        self.file.try_lock_range(start, end)
    }

    fn try_lock_shared_range(&self, start: Bound<u64>, end: Bound<u64>) -> Result<bool> {
        self.file.try_lock_shared_range(start, end)
    }

    fn lock_range(&self, start: Bound<u64>, end: Bound<u64>) -> Result<()> {
        self.file.lock_range(start, end)
    }

    fn lock_shared_range(&self, start: Bound<u64>, end: Bound<u64>) -> Result<()> {
        self.file.lock_shared_range(start, end)
    }

    fn unlock_range(&self, start: Bound<u64>, end: Bound<u64>) -> Result<()> {
        self.file.unlock_range(start, end)
    }

    fn query_lock_range(&self, start: Bound<u64>, end: Bound<u64>) -> Result<bool> {
        self.file.query_lock_range(start, end)
    }
}

fn unfinished(path: &Path) -> PathBuf {
    path.with_extension("sealing")
}

/// Seals a file of an earlier version that nobody has open. If that fails, such as on a full disk,
/// the file stays as it is.
pub fn convert(path: &Path) -> io::Result<()> {
    let new = unfinished(path);
    // From a time when this was cut short.
    let _ = std::fs::remove_file(&new);
    let result = copy(path, &new).and_then(|()| std::fs::rename(&new, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    result
}

fn copy(from: &Path, to: &Path) -> io::Result<()> {
    let mut from = File::open(from)?;
    let mut to = File::create_new(to)?;
    let (pages, head) = Pages::new()?;
    to.write_all(&head)?;
    let mut place = 0;
    loop {
        let mut part = Vec::with_capacity(PART);
        (&mut from).take(PART as u64).read_to_end(&mut part)?;
        if part.is_empty() {
            break;
        }
        if !part.len().is_multiple_of(BLOCK as usize) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        pages.encrypt(place, &mut part);
        to.write_all(&part)?;
        place += part.len() as u64;
    }
    to.sync_all()
}
