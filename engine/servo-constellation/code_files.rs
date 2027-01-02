/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: machine code of the scripts of sites, on the disk for the next run of the browser.
//! Off unless the embedder calls [`keep_machine_code_on_disk`].
//!
//! Only the browser process reads and writes here, which page processes cannot. It takes the code as
//! bytes that it never looks into. docs/persistent-machine-code.md says what this protects against
//! and what not. In short:
//!
//! - One file for each site, sealed with AES-256-GCM under a key of this profile. What is not whole,
//!   or was written for another site, profile, build or processor, does not open.
//! - The name of a file is a keyed hash, so that a list of the files does not tell which sites were
//!   visited, and the sealed index has only the day on which the code of a site began.
//! - Files of another build are deleted at the start.
//! - This proves that the browser wrote the bytes for this site, not that the process they are from
//!   was honest. A process that was taken over can leave code for later processes of its own site.
//! - That ends after [`MOST_DAYS`]: code that a process leaves is as old as the code that it was
//!   given, however often it is stored anew. Only a process that was given none begins again.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use hmac::Mac;
use log::warn;
use parking_lot::{Mutex, MutexGuard};
use sanderling_vault::Failure;
use sanderling_vault::cookies::{Protected, protect, unprotect};
use sha2::{Digest, Sha256};

use crate::code_store::MOST_FOR_A_SITE;

/// Changes when what is in the files does.
const FORMAT: &[u8] = b"sanderling machine code 2";

const KEY_FILE: &str = "key";
const INDEX_FILE: &str = "index";
const ENDING: &str = "code";
const NONCE_LEN: usize = 12;
/// Of the name of a file, in bytes.
const NAME_LEN: usize = 16;
const ENTRY_LEN: usize = NAME_LEN + 5 * 8;

/// New code waits so long for newer code of the same site. The end of the browser writes it at once.
const WAIT: Duration = Duration::from_secs(10);

/// The most writes for one site in one run of the browser.
const MOST_WRITES: u32 = 16;

/// A page process says how long it took to compile its code. No site counts for more than this, in
/// microseconds.
const MOST_COST: u64 = 60_000_000;

/// Code is used for so many days after its line has begun, see [`Day`].
const MOST_DAYS: u64 = 14;

static FILES: OnceLock<Files> = OnceLock::new();
static WRITER: OnceLock<thread::Thread> = OnceLock::new();
static HAS_STOPPED: AtomicBool = AtomicBool::new(false);
static COUNTS: AtomicBool = AtomicBool::new(false);
/// How often something was forgotten. Processes from before leave nothing any more.
static EPOCH: AtomicU64 = AtomicU64::new(0);
/// What versions of extensions there are, by id. Others get no code from the disk and leave none.
static EXTENSIONS: LazyLock<Mutex<HashMap<String, [u8; 32]>>> = LazyLock::new(Default::default);

/// The day on which a line of code began: that on which a process without any from here made the
/// first of it. What later processes make of it, or beside it, belongs to the same line, as it can
/// be the work of bad code among it. Counted from 1970 by the clock of the browser.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Day(u64);

impl Day {
    pub(crate) fn today() -> Self {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        Self(now.map_or(0, |now| now.as_secs() / (24 * 60 * 60)))
    }

    /// Whether code of this line may be used. If it is from the future, a clock was wrong, and
    /// nobody knows how old it is.
    pub(crate) fn is_current(self) -> bool {
        Self::today().0.checked_sub(self.0).is_some_and(|days| days < MOST_DAYS)
    }

    /// What the file with code of this line is for. The index and the file are not written at the same
    /// time, and one must not have the day of another.
    fn seal(self, subject: &[u8]) -> Vec<u8> {
        [subject, &self.0.to_le_bytes()].concat()
    }

    #[cfg(test)]
    pub(crate) fn ago(days: i64) -> Self {
        Self(Self::today().0.checked_add_signed(-days).unwrap())
    }
}

/// How machine code is kept, see [`keep_machine_code_on_disk`].
#[derive(Clone, Debug)]
pub struct MachineCodeOnDisk {
    /// Nobody else may use this folder. All in it is deleted when it is not for this build.
    pub folder: PathBuf,
    /// Whatever the code depends on: the build of the program and the features of the processor.
    pub build: Vec<u8>,
    /// How much there may be, in bytes.
    pub budget: u64,
    /// Whether code that saves little is left out, and goes first when there is no more room.
    pub is_choosy: bool,
}

/// Has machine code outlive the browser from now on. Only the first call counts.
///
/// Whoever can change the program or the memory of the browser process can have it run any code. That
/// is so without this too.
///
/// If this fails, what there was is gone: nobody could delete it at the user's wish until the next
/// start, when it would be used again.
pub fn keep_machine_code_on_disk(options: MachineCodeOnDisk) -> io::Result<()> {
    let files = open_or_delete(options)?;
    if FILES.set(files).is_ok() {
        thread::Builder::new()
            .name("Machine code files".into())
            .spawn(|| {
                let Some(files) = FILES.get() else { return };
                _ = WRITER.set(thread::current());
                loop {
                    // Nothing wakes the processor while there is nothing to write.
                    if files.queue.lock().waiting.is_empty() {
                        thread::park();
                    } else {
                        thread::sleep(WAIT / 4);
                        files.write(Some(WAIT));
                    }
                }
            })?;
    }
    Ok(())
}

fn open_or_delete(options: MachineCodeOnDisk) -> io::Result<Files> {
    let folder = options.folder.clone();
    Files::open(options).inspect_err(|_| _ = fs::remove_dir_all(folder))
}

/// Deletes all code that lasts, and keeps no more until the next start.
pub fn stop_keeping_machine_code() {
    HAS_STOPPED.store(true, Ordering::Relaxed);
    forget_all();
}

/// Writes what is not written yet. To be called before the browser ends.
pub fn save_machine_code() {
    if let Some(files) = FILES.get() {
        files.write(None);
        if COUNTS.load(Ordering::Relaxed) {
            eprintln!("machine code files: {}", files.report());
        }
    }
}

/// Has processes write what compiling cost them to their error output, for measurements.
pub fn count_machine_code() {
    COUNTS.store(true, Ordering::Relaxed);
}

pub(crate) fn counts() -> bool {
    COUNTS.load(Ordering::Relaxed)
}

pub(crate) fn is_on() -> bool {
    FILES.get().is_some() && !HAS_STOPPED.load(Ordering::Relaxed)
}

pub(crate) fn is_choosy() -> bool {
    FILES.get().is_some_and(|files| files.is_choosy)
}

pub(crate) fn epoch() -> u64 {
    EPOCH.load(Ordering::SeqCst)
}

/// To be called before something is forgotten. Whoever puts code anywhere compares the epoch under
/// the lock of that place. So it is there before it is all forgotten, or not at all.
pub(crate) fn next_epoch() {
    EPOCH.fetch_add(1, Ordering::SeqCst);
}

/// An extension with this id runs from now on. Only code that was made for the same `version` of it
/// is used: an update may have closed the hole through which someone got at its process.
pub fn note_extension_version(id: &str, version: &[u8]) {
    let version = Sha256::digest(version).into();
    let before = EXTENSIONS.lock().insert(id.to_owned(), version);
    if before.is_some_and(|before| before != version) {
        forget(&Owner::Extension(id.to_owned()));
    }
}

/// The extension was replaced, removed or switched off, and leaves nothing.
pub fn forget_extension_version(id: &str) {
    EXTENSIONS.lock().remove(id);
    forget(&Owner::Extension(id.to_owned()));
}

/// `epoch` is that from when the process began.
pub(crate) fn put(owner: &Owner, code: &[u8], began: Day, cost: u64, epoch: u64) {
    if let Some(files) = FILES.get() {
        files.put(owner, code, began, cost, || epoch == self::epoch());
        if let Some(writer) = WRITER.get() {
            writer.unpark();
        }
    }
}

pub(crate) fn get(owner: &Owner) -> Option<(Arc<Vec<u8>>, Day)> {
    FILES.get()?.get(owner)
}

/// A process with this code has crashed.
pub(crate) fn distrust(owner: &Owner) {
    if let Some(files) = FILES.get() {
        files.distrust(owner);
    }
}

/// The user deletes what it keeps.
pub(crate) fn forget(owner: &Owner) {
    next_epoch();
    if let Some(files) = FILES.get() {
        files.forget(owner);
    }
}

pub(crate) fn forget_all() {
    next_epoch();
    if let Some(files) = FILES.get() {
        files.forget_all();
    }
}

/// Whose code it is. Web sites and extensions never share any.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Owner {
    /// The site of the tab, which is also that of the process: see `Rights::owner_of_lasting_code`.
    Site(String),
    /// The id.
    Extension(String),
}

type Name = [u8; NAME_LEN];

/// What the index has of a file.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Entry {
    size: u64,
    /// When it was used last, counted in uses of any file.
    last: u64,
    uses: u64,
    /// How long it took to compile, in microseconds.
    cost: u64,
    /// When the line of this code began.
    began: Day,
}

struct Waiting {
    code: Arc<Vec<u8>>,
    began: Day,
    /// See [`Files::subject`].
    subject: Vec<u8>,
    cost: u64,
    since: Instant,
}

struct Files {
    folder: PathBuf,
    content_key: Aes256Gcm,
    name_key: [u8; 32],
    /// What a file must be for, beside its site.
    mark: [u8; 32],
    budget: u64,
    is_choosy: bool,
    /// Held while files are written. Lock this one first where both are needed.
    state: Mutex<State>,
    /// Never held for long: the thread that takes the messages of all page processes waits for it.
    queue: Mutex<Queue>,
}

/// What is not written yet.
#[derive(Default)]
struct Queue {
    waiting: HashMap<Name, Waiting>,
    /// Those that had a process with code from here which crashed. That can be the fault of the code.
    distrusted: HashSet<Name>,
}

impl Queue {
    /// Takes something out that has waited for at least `wait`, or anything.
    fn next(&mut self, wait: Option<Duration>) -> Option<(Name, Waiting)> {
        let is_due = |waiting: &Waiting| wait.is_none_or(|wait| waiting.since.elapsed() >= wait);
        let name = *self.waiting.iter().find(|(_, waiting)| is_due(waiting))?.0;
        self.waiting.remove_entry(&name)
    }
}

#[derive(Default)]
struct State {
    entries: HashMap<Name, Entry>,
    writes: HashMap<Name, u32>,
    clock: u64,
    /// Whether the file with the index is out of date.
    is_changed: bool,
    counts: Counts,
}

/// For measurements.
#[derive(Default)]
struct Counts {
    asked: u64,
    found: u64,
    refused: u64,
    read_bytes: u64,
    read_ns: u128,
    writes: u64,
    written_bytes: u64,
    write_ns: u128,
    evicted: u64,
    evicted_bytes: u64,
    /// Everything of another build or profile, or damaged.
    discarded: u64,
    open_ns: u128,
}

impl Files {
    fn open(options: MachineCodeOnDisk) -> io::Result<Self> {
        let started = Instant::now();
        let MachineCodeOnDisk { folder, build, budget, is_choosy } = options;
        fs::create_dir_all(&folder)?;
        only_for_the_user(&folder)?;
        let key = match read_key(&folder.join(KEY_FILE))? {
            Some(key) => key,
            None => new_key(&folder)?,
        };
        let mark = Sha256::new().chain_update(FORMAT).chain_update(&build).finalize();
        let mut files = Self {
            content_key: Aes256Gcm::new(&derive(&key, b"content").into()),
            name_key: derive(&key, b"names"),
            mark: mark.into(),
            folder,
            budget,
            is_choosy,
            state: Mutex::default(),
            queue: Mutex::default(),
        };
        let state = files.state.get_mut();
        let index = fs::read(files.folder.join(INDEX_FILE)).ok();
        if let Some(index) = index.and_then(|index| unseal(&files.content_key, &files.mark, b"index", &index)) {
            (state.clock, state.entries) = read_index(&index).unwrap_or_default();
        }
        // What the index does not have is of another build, or the browser ended while it wrote it.
        let mut there = HashMap::new();
        for file in fs::read_dir(&files.folder)?.flatten() {
            let path = file.path();
            let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
            if matches!(name, KEY_FILE | INDEX_FILE) {
                continue;
            }
            let size = file.metadata().map_or(0, |data| data.len());
            match parse_name(name).filter(|name| state.entries.get(name).is_some_and(|e| e.size == size)) {
                Some(name) => _ = there.insert(name, ()),
                None => {
                    state.counts.discarded += 1;
                    _ = fs::remove_file(path);
                },
            }
        }
        state.entries.retain(|name, _| there.contains_key(name));
        state.counts.open_ns = started.elapsed().as_nanos();
        files.make_room();
        Ok(files)
    }

    fn name(&self, owner: &Owner) -> Name {
        let (kind, of) = match owner {
            Owner::Site(site) => (b's', site),
            Owner::Extension(id) => (b'e', id),
        };
        let all = derive(&self.name_key, &[&[kind], of.as_bytes()].concat());
        *all.first_chunk().expect("it is longer")
    }

    fn path(&self, name: &Name) -> PathBuf {
        let name: String = name.iter().map(|byte| format!("{byte:02x}")).collect();
        self.folder.join(name).with_extension(ENDING)
    }

    /// What the file of this owner is for: of an extension, also the version. None if nothing may last.
    fn subject(&self, owner: &Owner) -> Option<Vec<u8>> {
        let name = self.name(owner);
        Some(match owner {
            Owner::Site(_) => name.to_vec(),
            Owner::Extension(id) => [name.as_slice(), EXTENSIONS.lock().get(id)?].concat(),
        })
    }

    /// `is_current` says whether nothing was forgotten since the process with this code began.
    fn put(&self, owner: &Owner, code: &[u8], began: Day, cost: u64, is_current: impl FnOnce() -> bool) {
        if code.is_empty() || code.len() > MOST_FOR_A_SITE || !began.is_current() {
            return;
        }
        let name = self.name(owner);
        let Some(subject) = self.subject(owner) else { return };
        // A copy: whoever gave the memory can still write to it.
        let code = Arc::new(code.to_vec());
        let mut queue = self.queue.lock();
        if !is_current() || queue.distrusted.contains(&name) {
            return;
        }
        // The first one decides how long they wait, so that a busy site does not put it off for ever.
        let since = queue.waiting.get(&name).map_or_else(Instant::now, |waiting| waiting.since);
        queue.waiting.insert(name, Waiting { code, began, subject, cost: cost.min(MOST_COST), since });
    }

    fn get(&self, owner: &Owner) -> Option<(Arc<Vec<u8>>, Day)> {
        let name = self.name(owner);
        let subject = self.subject(owner)?;
        let began;
        {
            let mut state = self.state.lock();
            self.delete_old(&mut state);
            state.counts.asked += 1;
            state.clock += 1;
            let clock = state.clock;
            let waiting = self.queue.lock().waiting.get(&name).map(|waiting| (waiting.code.clone(), waiting.began));
            let entry = state.entries.get_mut(&name);
            let day = entry.as_ref().map(|entry| entry.began);
            if let Some(entry) = entry {
                entry.last = clock;
                entry.uses += 1;
                state.is_changed = true;
            }
            match day {
                Some(day) if waiting.is_none() => began = day,
                _ => {
                    state.counts.found += u64::from(waiting.is_some());
                    return waiting;
                },
            }
        }
        let started = Instant::now();
        let code = fs::read(self.path(&name))
            .ok()
            .and_then(|sealed| unseal(&self.content_key, &self.mark, &began.seal(&subject), &sealed))
            .filter(|code| code.len() <= MOST_FOR_A_SITE);
        let mut state = self.state.lock();
        state.counts.read_ns += started.elapsed().as_nanos();
        let Some(code) = code else {
            state.counts.refused += 1;
            state.entries.remove(&name);
            state.is_changed = true;
            drop(state);
            _ = fs::remove_file(self.path(&name));
            return None;
        };
        // It was deleted meanwhile, or is another one.
        if state.entries.get(&name).is_none_or(|entry| entry.began != began) {
            return None;
        }
        state.counts.found += 1;
        state.counts.read_bytes += code.len() as u64;
        Some((Arc::new(code), began))
    }

    /// Writes what waits for at least `wait`, or all of it.
    fn write(&self, wait: Option<Duration>) {
        let mut has_written = false;
        loop {
            // It is held from when something is taken out until it is written: what is deleted
            // meanwhile is deleted afterwards, and does not come back. Between files it is free.
            let mut state = self.state.lock();
            let Some((name, waiting)) = self.queue.lock().next(wait) else { break };
            let Waiting { code, began, subject, cost, .. } = waiting;
            let started = Instant::now();
            has_written = true;
            let writes = state.writes.entry(name).or_default();
            if *writes >= MOST_WRITES {
                continue;
            }
            *writes += 1;
            let Some(sealed) = seal(&self.content_key, &self.mark, &began.seal(&subject), &code) else { continue };
            if let Err(error) = write_whole(&self.path(&name), &sealed) {
                warn!("Could not keep machine code: {error}");
                continue;
            }
            state.counts.writes += 1;
            state.counts.written_bytes += sealed.len() as u64;
            state.clock += 1;
            let uses = state.entries.get(&name).map_or(0, |entry| entry.uses);
            let entry = Entry { size: sealed.len() as u64, last: state.clock, uses, cost, began };
            state.entries.insert(name, entry);
            state.counts.write_ns += started.elapsed().as_nanos();
            MutexGuard::unlock_fair(state);
        }
        let mut state = self.state.lock();
        if !has_written && (wait.is_some() || !state.is_changed) {
            return;
        }
        let started = Instant::now();
        self.evict(&mut state);
        self.write_index(&mut state);
        state.counts.write_ns += started.elapsed().as_nanos();
    }

    fn write_index(&self, state: &mut State) {
        let index = index(state.clock, &state.entries);
        if let Some(sealed) = seal(&self.content_key, &self.mark, b"index", &index) {
            match write_whole(&self.folder.join(INDEX_FILE), &sealed) {
                Ok(()) => {
                    state.is_changed = false;
                    state.counts.written_bytes += sealed.len() as u64;
                },
                Err(error) => warn!("Could not keep the index of machine code: {error}"),
            }
        }
    }

    fn make_room(&self) {
        let mut state = self.state.lock();
        self.evict(&mut state);
    }

    /// Of lines that began too long ago.
    fn delete_old(&self, state: &mut State) {
        self.queue.lock().waiting.retain(|_, waiting| waiting.began.is_current());
        let State { entries, is_changed, .. } = state;
        entries.retain(|name, entry| {
            let is_current = entry.began.is_current();
            if !is_current {
                *is_changed = true;
                _ = fs::remove_file(self.path(name));
            }
            is_current
        });
    }

    fn evict(&self, state: &mut State) {
        self.delete_old(state);
        let mut size: u64 = state.entries.values().map(|entry| entry.size).sum();
        while size > self.budget {
            let clock = state.clock;
            let rank = |entry: &Entry| if self.is_choosy { value(entry, clock) } else { entry.last };
            let Some(name) = state.entries.iter().min_by_key(|(_, entry)| rank(entry)).map(|(name, _)| *name) else {
                return;
            };
            let entry = state.entries.remove(&name).expect("it was just there");
            size -= entry.size;
            state.counts.evicted += 1;
            state.counts.evicted_bytes += entry.size;
            state.is_changed = true;
            _ = fs::remove_file(self.path(&name));
        }
    }

    fn distrust(&self, owner: &Owner) {
        self.queue.lock().distrusted.insert(self.name(owner));
        self.forget(owner);
    }

    fn forget(&self, owner: &Owner) {
        let name = self.name(owner);
        let mut state = self.state.lock();
        self.queue.lock().waiting.remove(&name);
        if state.entries.remove(&name).is_some() {
            _ = fs::remove_file(self.path(&name));
            self.write_index(&mut state);
        }
    }

    fn forget_all(&self) {
        let mut state = self.state.lock();
        self.queue.lock().waiting.clear();
        for (name, _) in state.entries.drain() {
            _ = fs::remove_file(self.path(&name));
        }
        state.clock = 0;
        self.write_index(&mut state);
    }

    fn report(&self) -> String {
        let state = self.state.lock();
        let size: u64 = state.entries.values().map(|entry| entry.size).sum();
        let Counts { asked, found, refused, read_bytes, read_ns, writes, written_bytes, write_ns, evicted, evicted_bytes, discarded, open_ns } = &state.counts;
        format!(
            "{{\"files\":{},\"size\":{size},\"asked\":{asked},\"found\":{found},\"refused\":{refused},\"read_bytes\":{read_bytes},\"read_ns\":{read_ns},\"writes\":{writes},\"written_bytes\":{written_bytes},\"write_ns\":{write_ns},\"evicted\":{evicted},\"evicted_bytes\":{evicted_bytes},\"discarded\":{discarded},\"open_ns\":{open_ns}}}",
            state.entries.len()
        )
    }
}

/// How many microseconds of compiling the file saves for each MiB, the less the longer ago it was
/// used, and the more the more often.
fn value(entry: &Entry, clock: u64) -> u64 {
    /// After so many uses of other files it is worth half as much.
    const HALF: u64 = 128;
    let for_size = (entry.cost << 20) / entry.size.max(1);
    let age = clock.saturating_sub(entry.last) / HALF;
    (for_size.saturating_mul(1 + entry.uses.min(31))) >> age.min(63)
}

fn index(clock: u64, entries: &HashMap<Name, Entry>) -> Vec<u8> {
    let mut all = clock.to_le_bytes().to_vec();
    for (name, Entry { size, last, uses, cost, began }) in entries {
        all.extend_from_slice(name);
        [size, last, uses, cost, &began.0].into_iter().for_each(|n| all.extend_from_slice(&n.to_le_bytes()));
    }
    all
}

fn read_index(bytes: &[u8]) -> Option<(u64, HashMap<Name, Entry>)> {
    let (clock, rest) = bytes.split_first_chunk::<8>()?;
    let (entries, []) = rest.as_chunks::<ENTRY_LEN>() else { return None };
    let entries = entries.iter().map(|entry| {
        let (name, numbers) = entry.split_first_chunk().expect("the name is shorter");
        let n = |i: usize| u64::from_le_bytes(numbers.as_chunks::<8>().0[i]);
        (*name, Entry { size: n(0), last: n(1), uses: n(2), cost: n(3), began: Day(n(4)) })
    });
    Some((u64::from_le_bytes(*clock), entries.collect()))
}

fn parse_name(file: &str) -> Option<Name> {
    let name = file.strip_suffix(ENDING)?.strip_suffix('.')?;
    if name.len() != 2 * NAME_LEN || !name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut all = [0; NAME_LEN];
    for (byte, digits) in all.iter_mut().zip(name.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(str::from_utf8(digits).ok()?, 16).ok()?;
    }
    Some(all)
}

fn derive(key: &[u8; 32], text: &[u8]) -> [u8; 32] {
    let mut mac = <hmac::Hmac<Sha256> as hmac::KeyInit>::new_from_slice(key).expect("any length will do");
    mac.update(text);
    mac.finalize().into_bytes().into()
}

/// What a file is for cannot be read from it, but it opens only for that.
fn purpose(mark: &[u8; 32], name: &[u8]) -> Vec<u8> {
    [mark.as_slice(), name].concat()
}

fn seal(key: &Aes256Gcm, mark: &[u8; 32], name: &[u8], bytes: &[u8]) -> Option<Vec<u8>> {
    let mut nonce = [0; NONCE_LEN];
    getrandom::fill(&mut nonce).ok()?;
    let payload = Payload { msg: bytes, aad: &purpose(mark, name) };
    let sealed = key.encrypt(&Nonce::from(nonce), payload).ok()?;
    Some([nonce.as_slice(), &sealed].concat())
}

fn unseal(key: &Aes256Gcm, mark: &[u8; 32], name: &[u8], bytes: &[u8]) -> Option<Vec<u8>> {
    let (nonce, sealed) = bytes.split_first_chunk::<NONCE_LEN>()?;
    let payload = Payload { msg: sealed, aad: &purpose(mark, name) };
    key.decrypt(&Nonce::from(*nonce), payload).ok()
}

/// The key is encrypted as cookies are, with one that the system keeps. Where there is none for it,
/// only the user can read the file. An error if the system's key cannot be had now.
fn read_key(file: &Path) -> io::Result<Option<[u8; 32]>> {
    let Ok(bytes) = fs::read(file) else { return Ok(None) };
    let key = match bytes.split_first() {
        Some((1, protected)) => match unprotect(protected) {
            Ok(key) => key,
            Err(Failure::Locked) => return Err(io::Error::other("the key is locked")),
            Err(Failure::Lost) => return Ok(None),
        },
        Some((0, key)) => key.to_vec(),
        _ => return Ok(None),
    };
    Ok(key.try_into().ok())
}

fn new_key(folder: &Path) -> io::Result<[u8; 32]> {
    let mut key = [0; 32];
    getrandom::fill(&mut key).map_err(io::Error::other)?;
    let bytes = match protect(&key) {
        Ok(Protected::Yes(protected)) => [&[1], protected.as_slice()].concat(),
        Ok(Protected::No) => [&[0], key.as_slice()].concat(),
        Err(_) => return Err(io::Error::other("the key could not be protected")),
    };
    write_whole(&folder.join(KEY_FILE), &bytes)?;
    Ok(key)
}

/// The file is never there half written.
fn write_whole(file: &Path, bytes: &[u8]) -> io::Result<()> {
    let part = file.with_extension("part");
    let write = || {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(&part)?.write_all(bytes)?;
        fs::rename(&part, file)
    };
    write().inspect_err(|_| _ = fs::remove_file(&part))
}

fn only_for_the_user(_folder: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(_folder, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("code-files-{}-{name}", std::process::id()));
            _ = fs::remove_dir_all(&folder);
            Self(folder)
        }

        fn open(&self, build: &str) -> Files {
            self.open_with(build, 1 << 30, false)
        }

        fn open_with(&self, build: &str, budget: u64, is_choosy: bool) -> Files {
            let build = build.as_bytes().to_vec();
            Files::open(MachineCodeOnDisk { folder: self.0.clone(), build, budget, is_choosy }).unwrap()
        }

        fn files(&self) -> Vec<PathBuf> {
            let files = fs::read_dir(&self.0).unwrap().map(|file| file.unwrap().path());
            files.filter(|path| path.extension().is_some_and(|end| end == ENDING)).collect()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            _ = fs::remove_dir_all(&self.0);
        }
    }

    fn site(name: &str) -> Owner {
        Owner::Site(name.into())
    }

    fn has(files: &Files, owner: &Owner) -> Option<Vec<u8>> {
        files.get(owner).map(|(code, _)| code.to_vec())
    }

    #[test]
    fn code_is_there_after_a_restart_for_its_owner_only() {
        let folder = Folder::new("restart");
        let files = folder.open("1");
        files.put(&site("a.com"), &[1, 2], Day::today(), 5, || true);
        assert_eq!(has(&files, &site("a.com")).unwrap(), [1, 2], "while it waits");
        files.write(None);
        drop(files);
        let files = folder.open("1");
        assert_eq!(has(&files, &site("a.com")).unwrap(), [1, 2]);
        assert_eq!(has(&files, &site("b.com")), None);
        assert_eq!(has(&files, &Owner::Extension("a.com".into())), None);
        assert!(!folder.files()[0].to_str().unwrap().contains("a.com"));
    }

    #[test]
    fn another_build_begins_with_nothing() {
        let folder = Folder::new("build");
        let files = folder.open("1");
        files.put(&site("a.com"), &[1], Day::today(), 5, || true);
        files.write(None);
        drop(files);
        assert_eq!(has(&folder.open("2"), &site("a.com")), None);
        assert!(folder.files().is_empty());
    }

    #[test]
    fn what_was_changed_does_not_open() {
        for (name, change) in [
            ("bit", (|bytes: &mut Vec<u8>| bytes[20] ^= 1) as fn(&mut Vec<u8>)),
            ("nonce", |bytes| bytes[0] ^= 1),
            ("end", |bytes| *bytes.last_mut().unwrap() ^= 128),
            ("cut", |bytes| bytes.truncate(15)),
            ("empty", |bytes| bytes.clear()),
        ] {
            let folder = Folder::new(name);
            let files = folder.open("1");
            files.put(&site("a.com"), &[7; 100], Day::today(), 5, || true);
            files.write(None);
            let file = &folder.files()[0];
            let mut bytes = fs::read(file).unwrap();
            change(&mut bytes);
            fs::write(file, bytes).unwrap();
            assert_eq!(has(&files, &site("a.com")), None, "{name}");
            assert!(folder.files().is_empty(), "{name}");
        }
    }

    #[test]
    fn files_of_other_sites_and_profiles_do_not_open() {
        let (folder, other) = (Folder::new("one"), Folder::new("other"));
        let (files, others) = (folder.open("1"), other.open("1"));
        files.put(&site("a.com"), &[1], Day::today(), 5, || true);
        files.put(&site("b.com"), &[2], Day::today(), 5, || true);
        others.put(&site("a.com"), &[3], Day::today(), 5, || true);
        files.write(None);
        others.write(None);
        let [a, b] = ["a.com", "b.com"].map(|name| files.path(&files.name(&site(name))));
        fs::copy(&a, &b).unwrap();
        assert_eq!(has(&files, &site("b.com")), None);
        let theirs = others.path(&others.name(&site("a.com")));
        assert_ne!(theirs.file_name(), a.file_name());
        fs::copy(&a, &theirs).unwrap();
        assert_eq!(has(&others, &site("a.com")), None);
    }

    #[test]
    fn there_is_no_more_than_the_budget() {
        let folder = Folder::new("budget");
        let files = folder.open_with("1", 3500, false);
        for n in 0..4 {
            files.put(&site(&n.to_string()), &[n; 1000], Day::today(), 5, || true);
            files.write(None);
            files.get(&site("0"));
        }
        assert!(has(&files, &site("0")).is_some() && has(&files, &site("1")).is_none());
        assert!(has(&files, &site("3")).is_some());
        drop(files);
        let files = folder.open_with("1", 1500, false);
        assert!(has(&files, &site("3")).is_some() && has(&files, &site("0")).is_none());
        assert_eq!(folder.files().len(), 1);
    }

    #[test]
    fn choosy_ones_keep_what_saves_most() {
        let folder = Folder::new("choosy");
        let files = folder.open_with("1", 2500, true);
        for (name, cost) in [("dear", 9000), ("cheap", 10), ("new", 500)] {
            files.put(&site(name), &[1; 1000], Day::today(), cost, || true);
            files.write(None);
        }
        assert!(has(&files, &site("dear")).is_some() && has(&files, &site("new")).is_some());
        assert!(has(&files, &site("cheap")).is_none());
    }

    #[test]
    fn forgotten_code_is_gone_from_the_disk() {
        let folder = Folder::new("forget");
        let files = folder.open("1");
        for name in ["a.com", "b.com", "c.com"] {
            files.put(&site(name), &[1], Day::today(), 5, || true);
        }
        files.write(None);
        files.put(&site("a.com"), &[2], Day::today(), 5, || true);
        files.forget(&site("a.com"));
        files.write(None);
        assert_eq!(has(&files, &site("a.com")), None);
        assert_eq!(folder.files().len(), 2);
        files.forget_all();
        assert!(folder.files().is_empty());
        drop(files);
        assert_eq!(has(&folder.open("1"), &site("b.com")), None);
    }

    #[test]
    fn nobody_waits_for_the_disk_to_leave_code() {
        let folder = Folder::new("wait");
        let files = folder.open("1");
        // As while a file is written.
        let state = files.state.lock();
        files.put(&site("a.com"), &[1], Day::today(), 5, || true);
        drop(state);
        assert_eq!(has(&files, &site("a.com")).unwrap(), [1]);
    }

    #[test]
    fn one_site_is_not_written_without_end() {
        let folder = Folder::new("writes");
        let files = folder.open("1");
        for n in 0..=MOST_WRITES as u8 + 3 {
            files.put(&site("a.com"), &[n + 1], Day::today(), 5, || true);
            files.write(None);
        }
        assert_eq!(has(&files, &site("a.com")).unwrap(), [MOST_WRITES as u8]);
        files.put(&site("a.com"), &vec![1; MOST_FOR_A_SITE + 1], Day::today(), 5, || true);
        assert!(files.queue.lock().waiting.is_empty());
    }

    #[test]
    fn a_process_from_before_leaves_nothing_after_all_is_forgotten() {
        let folder = Folder::new("epoch");
        let files = folder.open("1");
        files.put(&site("a.com"), &[1], Day::today(), 5, || false);
        files.write(None);
        assert_eq!(has(&files, &site("a.com")), None);
        assert!(folder.files().is_empty());
    }

    #[test]
    fn nothing_is_kept_after_a_crash() {
        note_extension_version("crashes", b"1");
        let folder = Folder::new("crash");
        let files = folder.open("1");
        for owner in [site("a.com"), Owner::Extension("crashes".into())] {
            files.put(&owner, &[1], Day::today(), 5, || true);
            files.write(None);
            files.distrust(&owner);
            files.put(&owner, &[1], Day::today(), 5, || true);
            files.write(None);
            assert_eq!(has(&files, &owner), None);
            assert!(folder.files().is_empty());
        }
    }

    #[test]
    fn an_extension_has_only_code_of_its_own_version() {
        let owner = Owner::Extension("updated".into());
        let folder = Folder::new("version");
        let files = folder.open("1");
        files.put(&owner, &[1], Day::today(), 5, || true);
        assert_eq!(has(&files, &owner), None, "one that nobody has loaded");
        note_extension_version("updated", b"1");
        files.put(&owner, &[1], Day::today(), 5, || true);
        files.write(None);
        assert_eq!(has(&files, &owner).unwrap(), [1]);
        // Not `note_extension_version`, which begins an epoch: other tests run at the same time.
        EXTENSIONS.lock().insert("updated".into(), [2; 32]);
        assert_eq!(has(&files, &owner), None);
        assert!(folder.files().is_empty());
    }

    #[test]
    fn code_ends_with_its_line() {
        let folder = Folder::new("old");
        let files = folder.open("1");
        let (a, b, c) = (site("a.com"), site("b.com"), site("c.com"));
        files.put(&a, &[1], Day::ago(13), 5, || true);
        files.put(&b, &[2], Day::ago(14), 5, || true);
        files.put(&c, &[3], Day::ago(-1), 5, || true);
        let given = files.get(&a).unwrap();
        assert_eq!((given.0.as_slice(), given.1), ([1].as_slice(), Day::ago(13)));
        assert!(files.get(&b).is_none() && files.get(&c).is_none());
        files.write(None);
        drop(files);
        let files = folder.open("1");
        assert_eq!(files.get(&a).unwrap().1, Day::ago(13), "the index has the day");
        // Two days later.
        files.state.lock().entries.values_mut().for_each(|entry| entry.began = Day::ago(15));
        assert!(files.get(&a).is_none());
        assert!(folder.files().is_empty());
        // The browser ended before it wrote the index.
        files.put(&b, &[2], Day::ago(13), 5, || true);
        files.write(None);
        files.state.lock().entries.values_mut().for_each(|entry| entry.began = Day::today());
        assert!(files.get(&b).is_none() && folder.files().is_empty());
        // A new line begins.
        files.put(&a, &[4], Day::today(), 5, || true);
        assert_eq!(has(&files, &a).unwrap(), [4]);
        files.write(None);
        files.state.lock().entries.values_mut().for_each(|entry| entry.began = Day::ago(15));
        files.write_index(&mut files.state.lock());
        drop(files);
        folder.open("1");
        assert!(folder.files().is_empty(), "it is gone without being asked for");
    }

    #[test]
    fn nothing_stays_if_the_key_cannot_be_had() {
        let folder = Folder::new("locked");
        let files = folder.open("1");
        files.put(&site("a.com"), &[1], Day::today(), 5, || true);
        files.write(None);
        drop(files);
        // No key can be written there, as when the system refuses its own.
        fs::remove_file(folder.0.join(KEY_FILE)).unwrap();
        fs::create_dir(folder.0.join(KEY_FILE)).unwrap();
        let options = MachineCodeOnDisk { folder: folder.0.clone(), build: b"1".to_vec(), budget: 1 << 30, is_choosy: false };
        assert!(open_or_delete(options).is_err());
        assert!(!folder.0.exists());
    }
}
