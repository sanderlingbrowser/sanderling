//! Machine code that lasts from one run of the program to the next.
//!
//! A program that loads the same scripts each time it starts, as a browser does with those of its extensions, compiles the
//! same functions each time. Here their machine code is kept in a file, and a function gets it at its first call. That is
//! as good as compiling it again: machine code has no addresses in it and tests the types that it goes by. What it does
//! depend on is the function's bytecode, by whose digest it is found, and the program itself, for which the file is
//! marked.

use core::hash::Hasher as _;
use core::ops::Range;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::string::{String, ToString};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Instant;
use std::vec::Vec;

use j8bytecode::{Code, Constant};
use j8executor::{Helpers, Machine, Nature, Shelf, Site, Source};
use j8framework::ScriptText;
use rustc_hash::FxHasher;
use sha2::{Digest as _, Sha256};

use crate::script::Merged;
use crate::{Executable, stats};

type Digest = [u8; 32];

/// What tells the script of a page: a hash of its text, and its length. Some addresses are another one each time. Two scripts under the same would only
/// share a shelf, on which each function is found by its bytecode.
type Key = (u64, usize);

/// Where the files are, and the scripts they are for.
struct Library {
    folder: PathBuf,
    scheme: String,
    shelves: Mutex<HashMap<String, Arc<Kept>>>,
}

/// What the embedder does with the code of [`give`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lasting {
    /// Whether some of it is there for the next run of the program too. Then [`Gift::lasting`] is that of the scripts for which it may be, see
    /// [`from_a_file`], and a script that was only seen is remembered as well.
    pub is_on: bool,
    /// Whether code that is not worth its room is left out of that.
    pub is_choosy: bool,
    /// The scheme of the scripts that this is for: `https://`, or that of extensions in a process of theirs.
    pub scheme: &'static str,
}

/// What [`give`] gives.
pub struct Gift {
    /// Of all scripts, for other processes while the program runs.
    pub all: Vec<u8>,
    /// Of those that may last, if [`Lasting::is_on`].
    pub lasting: Option<Vec<u8>>,
    /// How long it took to compile what is in `lasting`.
    pub cost: core::time::Duration,
}

std::thread_local! {
    static FROM_A_FILE: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

/// Scripts that `load` loads are from a file of their own, not part of a page or made by another script.
pub fn from_a_file<R>(load: impl FnOnce() -> R) -> R {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            FROM_A_FILE.set(self.0);
        }
    }
    let _back = Back(FROM_A_FILE.replace(true));
    load()
}

/// The site wants no copies of the file at `address`: nothing made of it lasts.
pub fn never_keep(address: &str) {
    Again::get().unwanted.insert(hash(address));
}

fn hash(text: &str) -> u64 {
    let mut hash = FxHasher::default();
    hash.write(text.as_bytes());
    hash.finish()
}

static LIBRARY: OnceLock<Library> = OnceLock::new();

/// Keeps the machine code of all scripts whose address begins with `scheme`, such as `extension://`, in `folder`: one file for
/// each host. For scripts that the user installed, as it tells which ones ran. Only the first call counts.
///
/// Whoever can write to the folder can have the program run any code.
pub fn keep(folder: PathBuf, scheme: &str) {
    LIBRARY.get_or_init(|| Library { folder, scheme: scheme.to_string(), shelves: Mutex::default() });
}

/// The machine code of scripts that pages load again and again while the program runs: those of a site have most of their scripts in common. Of a
/// script that was loaded once nothing is kept, see [`shelf`]. What is made from the second time on is.
#[derive(Default)]
struct Again {
    scripts: HashMap<Key, Loads>,
    /// Has the machine code that another process made, once a page loads a script: see [`take_later`].
    ask: Option<Ask>,
    /// What that was, for scripts that were not loaded since.
    given: Option<Given>,
    /// How many scripts were loaded.
    clock: u64,
    lasting: Lasting,
    /// Whether there is a script that is to be remembered as seen.
    is_new: bool,
    /// Hashes of addresses, see [`never_keep`].
    unwanted: HashSet<u64>,
}

/// What [`give`] gave in another process.
pub type Bytes = Box<dyn AsRef<[u8]> + Send + Sync>;

/// Gives [`Bytes`], or nothing.
pub type Ask = Box<dyn FnOnce() -> (Option<Bytes>, Lasting) + Send>;

/// Machine code that another process made.
struct Given {
    bytes: Bytes,
    /// Where in `bytes` the functions of each script are, after [`Again::LASTS`] and [`Again::NEVER`].
    scripts: Vec<(Key, usize, Range<usize>)>,
}

impl Given {
    fn new(bytes: Bytes) -> Self {
        let all = (*bytes).as_ref();
        let mut scripts = Vec::new();
        let build = build().filter(|build| all.starts_with(*build));
        if build.is_none() {
            std::eprintln!("The machine code of an earlier process is not from this build");
            stats::add(&stats::GIVEN_REFUSED, 1);
        }
        let mut at = build.map_or(all.len(), |build| build.len());
        while let Some((head, _)) = all.get(at..).and_then(<[u8]>::split_first_chunk::<{ Again::HEAD }>) {
            let (hash, rest) = head.split_first_chunk().expect("8 of 20 bytes");
            let (length, size) = rest.split_first_chunk().expect("8 of 12 bytes");
            let size = number(size).expect("4 bytes").0;
            let place = at + Again::HEAD..at + Again::HEAD + (size & Again::SIZES);
            at = place.end;
            if at <= all.len() {
                scripts.push(((u64::from_le_bytes(*hash), u64::from_le_bytes(*length) as usize), size & !Again::SIZES, place));
            }
        }
        Self { bytes, scripts }
    }
}

struct Loads {
    kept: Arc<Kept>,
    /// Whether it may last. Not if that was not so for one of the times it was loaded.
    lasts: bool,
    /// Whether its site has said so at any time, also in another process. Then none of its code lasts, wherever it goes.
    never: bool,
    /// Whether there was a second one.
    again: bool,
    last: u64,
}

impl Again {
    /// So many scripts are remembered. Those that were not loaded for the longest time go.
    const MOST: usize = 512;
    /// And so many of them with machine code.
    const KEPT: usize = 64;
    /// All that machine code takes no more than this, once the next script with some is loaded.
    const SIZE: usize = 32 << 20;
    /// And that of scripts that were loaded once no more than this.
    const FIRST: usize = 8 << 20;
    /// Shorter ones hardly have functions that are worth it.
    const SHORT: usize = 1000;

    /// Before the functions of a script that another process gets: its key, and how many bytes there are.
    const HEAD: usize = 20;

    /// In that number, for a script that may last.
    const LASTS: usize = 1 << 31;

    /// And for one whose site wants no copies.
    const NEVER: usize = 1 << 30;

    /// The rest of the number.
    const SIZES: usize = Self::NEVER - 1;

    fn get() -> MutexGuard<'static, Self> {
        static AGAIN: OnceLock<Mutex<Again>> = OnceLock::new();
        AGAIN.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn load(&mut self, key: Key, address: &str) -> Arc<Kept> {
        self.clock += 1;
        let last = self.clock;
        if let Some(ask) = self.ask.take() {
            let started = Instant::now();
            let (bytes, lasting) = ask();
            stats::time(&stats::GIVEN_WAIT_NS, started);
            stats::add(&stats::GIVEN_BYTES, bytes.as_ref().map_or(0, |bytes| (**bytes).as_ref().len() as u64));
            self.lasting = lasting;
            self.given = bytes.map(Given::new);
        }
        let never = self.unwanted.contains(&hash(address));
        let lasts = self.lasting.is_on && FROM_A_FILE.get() && address.starts_with(self.lasting.scheme) && !never;
        stats::add(&stats::SCRIPTS, 1);
        stats::add(&stats::SCRIPTS_LASTING, u64::from(lasts));
        if let Some((functions, flags)) = self.take_given(key) {
            stats::add(&stats::SCRIPTS_GIVEN, 1);
            let never = never || flags & Self::NEVER != 0;
            let lasts = lasts && !never;
            self.scripts.insert(key, Loads { kept: Arc::new(Kept { file: None, functions: Mutex::new(functions) }), lasts, never, again: true, last });
        }
        if lasts
            && !self.scripts.contains_key(&key)
            && let Some(functions) = self.version_before(key.1)
        {
            stats::add(&stats::SCRIPTS_CHANGED, 1);
            self.is_new = true;
            self.scripts.insert(key, Loads { kept: Arc::new(Kept { file: None, functions: Mutex::new(functions) }), lasts, never, again: true, last });
        }
        if let Some(loads) = self.scripts.get_mut(&key) {
            stats::add(&stats::SCRIPTS_KNOWN, 1);
            loads.last = last;
            loads.lasts &= lasts;
            loads.never |= never;
            if !core::mem::replace(&mut loads.again, true) {
                let mut functions = loads.kept.functions();
                // Others get what there is from now on.
                let new = functions.all.as_ref().is_some_and(|all| !all.is_empty());
                (functions.first, functions.before, functions.gone, functions.new) = (false, 1, false, new);
            }
            let kept = Arc::clone(&loads.kept);
            self.make_room(Self::KEPT, |loads| loads.again);
            while self.size() > Self::SIZE {
                self.make_room(0, |loads| loads.again && loads.kept.functions().size > 0);
            }
            return kept;
        }
        self.forget_first();
        let kept = Arc::new(Kept::for_now());
        self.scripts.insert(key, Loads { kept: Arc::clone(&kept), lasts, never, again: false, last });
        self.is_new |= self.lasting.is_on;
        self.make_room(Self::MOST, |_| true);
        kept
    }

    /// A site changes its scripts from time to time, and most of their functions stay as they were. These are found by their bytecode, which does not even
    /// have the names in it that a tool for shorter scripts gives anew each time. So a script of `length` that nobody knows gets the functions of the one among
    /// those from the disk that is as long as it, more or less, and was not loaded here. That one keeps them as well: it may still come.
    fn version_before(&self, length: usize) -> Option<Functions> {
        let Given { bytes, scripts } = self.given.as_ref()?;
        let near = |&&((_, other), flags, ref place): &&(Key, usize, Range<usize>)| flags & Self::LASTS != 0 && !place.is_empty() && other.abs_diff(length) <= length / 8;
        let (_, _, place) = scripts.iter().filter(near).min_by_key(|((_, other), ..)| other.abs_diff(length))?;
        Self::functions(bytes, place.clone())
    }

    fn functions(bytes: &Bytes, place: Range<usize>) -> Option<Functions> {
        let started = Instant::now();
        let all = Kept::parse((**bytes).as_ref().get(place)?);
        stats::time(&stats::PARSE_NS, started);
        let Some(all) = all else {
            stats::add(&stats::PARSE_FAILED, 1);
            return None;
        };
        stats::add(&stats::PARSED_FUNCTIONS, all.len() as u64);
        stats::add(&stats::PARSED_BYTES, all.values().map(|function| function.size as u64).sum());
        let memories = all.values().map(|function| (function.memory.base(), function.memory.bytes().len())).collect();
        Some(Functions { size: all.values().map(|function| function.size).sum(), all: Some(all), memories, before: 1, ..Functions::default() })
    }

    /// The functions of a script that is loaded for the first time here, if another process made some.
    /// Also what was noted of the script where the code is from.
    fn take_given(&mut self, key: Key) -> Option<(Functions, usize)> {
        let Given { bytes, scripts } = self.given.as_mut()?;
        let (_, flags, place) = scripts.swap_remove(scripts.iter().position(|(of, ..)| *of == key)?);
        Some((Self::functions(bytes, place)?, flags))
    }

    /// See [`give`].
    fn give(&mut self, most: usize) -> Option<Gift> {
        let is_new = core::mem::take(&mut self.is_new);
        if !is_new && !self.scripts.values().any(|loads| loads.again && loads.kept.functions().new) {
            return None;
        }
        let started = Instant::now();
        let Lasting { is_on, is_choosy, .. } = self.lasting;
        let mut order: Vec<_> = self.scripts.iter().collect();
        order.sort_unstable_by_key(|(_, loads)| core::cmp::Reverse(loads.last));
        let mut all = build()?.to_vec();
        let mut lasting = is_on.then(|| all.clone());
        let mut cost = 0;
        for (&key, loads) in order {
            let mut functions = loads.kept.functions();
            functions.new = false;
            let room = |to: &Vec<u8>| most.saturating_sub(to.len() + Self::HEAD);
            // That a script was loaded once is all that others get to know of it.
            let written = if functions.first { (Vec::new(), 0) } else { functions.write(room(&all), false) };
            if is_on || !written.0.is_empty() {
                Self::add(&mut all, most, key, if loads.never { Self::NEVER } else if loads.lasts { Self::LASTS } else { 0 }, &written.0);
            }
            if let Some(to) = lasting.as_mut().filter(|_| loads.lasts) {
                let written = if is_choosy && !functions.first { functions.write(room(to), true) } else { written };
                cost += written.1;
                Self::add(to, most, key, Self::LASTS, &written.0);
            }
        }
        // The next page may be one that loads these. None if there is only the mark of the build, as when all noted code is gone.
        if let Some(Given { bytes, scripts }) = &self.given {
            for (key, flags, place) in scripts {
                let functions = &(**bytes).as_ref()[place.clone()];
                Self::add(&mut all, most, *key, *flags, functions);
                if let Some(to) = lasting.as_mut().filter(|_| flags & Self::LASTS != 0) {
                    Self::add(to, most, *key, Self::LASTS, functions);
                }
            }
        }
        let lasting = lasting.filter(|bytes| bytes.len() > size_of::<Digest>());
        stats::time(&stats::GIVE_NS, started);
        stats::add(&stats::GIVES, 1);
        stats::add(&stats::GAVE_BYTES, all.len() as u64);
        stats::add(&stats::GAVE_LASTING_BYTES, lasting.as_ref().map_or(0, |bytes| bytes.len() as u64));
        (all.len() > size_of::<Digest>()).then_some(Gift { all, lasting, cost: core::time::Duration::from_micros(cost) })
    }

    fn add(to: &mut Vec<u8>, most: usize, (hash, length): Key, flags: usize, functions: &[u8]) {
        if to.len() + Self::HEAD + functions.len() <= most.min(Self::SIZES) {
            let size = functions.len() | flags;
            to.extend_from_slice(&hash.to_le_bytes());
            to.extend_from_slice(&(length as u64).to_le_bytes());
            to.extend_from_slice(&(size as u32).to_le_bytes());
            to.extend_from_slice(functions);
        }
    }

    /// Of all memory with the code of these scripts. One function keeps what was made at the same time, for other scripts too.
    fn size(&self) -> usize {
        let mut memories = HashMap::new();
        for kept in self.scripts.values().filter(|loads| loads.again).map(|loads| &loads.kept) {
            memories.extend(&kept.functions().memories);
        }
        memories.values().sum()
    }

    /// Most scripts that were loaded once do not come again: of the code for the next time, all but the newest goes.
    fn forget_first(&self) {
        let mut scripts: Vec<_> = self.scripts.values().filter(|loads| !loads.again).collect();
        scripts.sort_unstable_by_key(|loads| core::cmp::Reverse(loads.last));
        let mut size = 0;
        for loads in scripts {
            let mut functions = loads.kept.functions();
            size += functions.size;
            if size > Self::FIRST {
                *functions = Functions { all: Some(HashMap::new()), first: true, gone: true, ..Functions::default() };
            }
        }
    }

    /// Leaves `most` of those that `counts` is so for.
    fn make_room(&mut self, most: usize, counts: impl Fn(&Loads) -> bool) {
        if self.scripts.values().filter(|loads| counts(loads)).count() > most
            && let Some(oldest) = self.scripts.iter().filter(|(_, loads)| counts(loads)).min_by_key(|(_, loads)| loads.last).map(|(&key, _)| key)
        {
            if let Some(loads) = self.scripts.remove(&oldest) {
                loads.kept.functions().gone = true;
            }
        }
    }
}

/// The code of the scripts that belong together with `text` from `address`, if it is to be kept.
pub fn shelf(address: &str, text: &ScriptText) -> Option<Arc<Kept>> {
    // Not those of extensions: one that runs in a page would be in what the page's site gets.
    if ["https://", "http://"].iter().any(|scheme| address.starts_with(scheme)) {
        if text.len() < Again::SHORT {
            return None;
        }
        let mut hash = FxHasher::default();
        hash.write(text.read().as_bytes());
        return Some(Again::get().load((hash.finish(), text.len()), address));
    }
    let library = LIBRARY.get()?;
    let host = address.strip_prefix(&library.scheme)?.split('/').next()?;
    // It becomes the name of a file.
    if !(1..=64).contains(&host.len()) || !host.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let mut shelves = library.shelves.lock().unwrap_or_else(PoisonError::into_inner);
    let new = || Arc::new(Kept::new(library.folder.join(host).with_extension("code")));
    Some(Arc::clone(shelves.entry(host.to_string()).or_insert_with(new)))
}

/// The code of the engine's own functions in place of native ones. No page has anything in it, and nobody else gets it.
pub fn own_shelf() -> Arc<Kept> {
    static OWN: OnceLock<Arc<Kept>> = OnceLock::new();
    let new = || Kept { file: None, functions: Mutex::new(Functions { all: Some(HashMap::new()), ..Functions::default() }) };
    Arc::clone(OWN.get_or_init(|| Arc::new(new())))
}

/// To be called when there is more code of scripts that were loaded once: of too much, the oldest goes.
pub(crate) fn forget_first() {
    Again::get().forget_first();
}

/// Writes what is new to the files. This also happens each time there was nothing to compile for a while.
pub fn save() {
    let Some(library) = LIBRARY.get() else { return };
    let shelves: Vec<_> = library.shelves.lock().unwrap_or_else(PoisonError::into_inner).values().cloned().collect();
    for shelf in shelves {
        // Without the file the next run compiles again.
        let _ = shelf.save();
    }
}

/// The machine code that this process has of the scripts of pages, in at most `most` bytes, for [`take_later`] in another process of the same program. What was used
/// last comes first. None if there is nothing new since the last time.
///
/// Of a script that was loaded once there is none. Another build of the program takes none of it.
pub fn give(most: usize) -> Option<Gift> {
    Again::get().give(most)
}

/// Takes what [`give`] gave in another process, for the scripts that pages load from now on. `ask` is called when the first one is loaded. A script's code is only
/// read when a page loads that script.
///
/// # Safety
/// It is machine code, which this process will run: it is from the same program on the same machine, and nobody changed it or does so now.
pub unsafe fn take_later(ask: Ask) {
    Again::get().ask = Some(ask);
}

/// The machine code of the functions that belong together, by the digest of their bytecode.
pub struct Kept {
    /// None if it is only kept while the program runs.
    file: Option<PathBuf>,
    functions: Mutex<Functions>,
}

#[derive(Default)]
struct Functions {
    /// None until the file was read.
    all: Option<HashMap<Digest, Function>>,
    /// Whether there are some that the file does not have.
    new: bool,
    /// Of the code that was made while the program runs.
    size: usize,
    /// Where it is, and how much is there, if there is no file.
    memories: HashMap<usize, usize>,
    /// Whether the script was loaded once: the code is for the next time.
    first: bool,
    /// Whether there was no room for it, so that nothing more is to be made for the next time.
    gone: bool,
    /// How many pages loaded the script before it was noted here what they looked for.
    before: u32,
    /// How many pages looked for functions that there is no code of, by the first bytes of their digests.
    missed: HashMap<u64, u32>,
}

impl Functions {
    /// One more page looks for a function that there is no code of. Gives how many did so before.
    fn looked_for(&mut self, digest: &Digest) -> u32 {
        /// A script with more functions than these has most of them run only once.
        const MOST: usize = 1 << 14;
        let key = u64::from_le_bytes(*digest.first_chunk().expect("8 of 32 bytes"));
        if self.missed.len() >= MOST && !self.missed.contains_key(&key) {
            return 0;
        }
        let pages = self.missed.entry(key).or_default();
        let before = *pages;
        *pages = before.saturating_add(1);
        before
    }

    /// The functions that are still there and were called not too long ago, for [`Kept::parse`], as far as `most` bytes last.
    ///
    /// Also gives how many microseconds it took to compile these. With `choosy` those come first that save the most for their room, and those that
    /// save less than it takes to keep them are left out.
    fn write(&self, most: usize, choosy: bool) -> (Vec<u8>, u64) {
        /// How long a function took to compile, in microseconds, that is worth looking for it and copying it.
        const LEAST: u32 = 100;
        /// So many writers did not call a function that is hardly called again.
        const RARE: u8 = 3;
        let mut order: Vec<_> = self.all.iter().flatten().filter(|(_, f)| f.age < Kept::OLD).collect();
        if choosy {
            let count = order.len();
            order.retain(|(_, f)| f.age < RARE && f.cost >= LEAST);
            stats::add(&stats::NOT_WORTH, (count - order.len()) as u64);
            // Microseconds for each KiB, half as many for each writer that did not call it.
            order.sort_unstable_by_key(|&(digest, f)| (core::cmp::Reverse((u64::from(f.cost) << 10) / (f.size as u64 + 1) >> f.age), *digest));
        } else {
            order.sort_unstable_by_key(|&(digest, f)| (f.age, *digest));
        }
        let mut cost = 0;
        let mut bytes = Vec::new();
        for (digest, f) in order {
            if bytes.len() + 53 + 4 * (f.entries.len() + f.unrun.len()) + 36 * f.merged.len() + f.size > most {
                break;
            }
            bytes.extend_from_slice(digest);
            bytes.push(f.age + 1 | if f.better { Kept::BETTER } else { 0 });
            cost += u64::from(f.cost);
            bytes.extend_from_slice(&f.cost.to_le_bytes());
            for n in [f.entries.len(), f.unrun.len(), f.merged.len(), f.size] {
                bytes.extend_from_slice(&u32::try_from(n).unwrap_or(u32::MAX).to_le_bytes());
            }
            bytes.extend(f.entries.iter().chain(&f.unrun).flat_map(|n| n.to_le_bytes()));
            for (pc, digest) in &f.merged {
                bytes.extend_from_slice(&pc.to_le_bytes());
                bytes.extend_from_slice(digest);
            }
            bytes.extend_from_slice(&f.memory.bytes()[f.at..f.at + f.size]);
        }
        (bytes, cost)
    }
}

struct Function {
    memory: Arc<Executable>,
    /// Where in `memory`.
    at: usize,
    size: usize,
    entries: Box<[u32]>,
    /// The functions merged into it: the instruction that calls, and the digest of the bytecode.
    merged: Box<[(u32, Digest)]>,
    /// See [`Source::all_unrun`]: what is made after this is to have what any page ran.
    unrun: Box<[u32]>,
    /// How often the file was written since a run called it.
    age: u8,
    /// How long it took to compile, in microseconds.
    cost: u32,
    /// Whether it was made after the function was seen to run often.
    better: bool,
}

impl Kept {
    /// All the code of one file. One extension's takes one or two megabytes.
    const MOST: usize = 16 << 20;

    /// All that is made of one script of a page.
    const MOST_FOR_NOW: usize = 16 << 20;

    /// The file loses functions that so many writers of it did not call.
    const OLD: u8 = 8;

    /// In the number for the age, for better code.
    const BETTER: u8 = 1 << 7;

    fn new(file: PathBuf) -> Self {
        Self { file: Some(file), functions: Mutex::default() }
    }

    fn for_now() -> Self {
        Self { file: None, functions: Mutex::new(Functions { all: Some(HashMap::new()), first: true, ..Functions::default() }) }
    }

    fn functions(&self) -> MutexGuard<'_, Functions> {
        self.functions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The machine code of `source`, and the instructions it can be entered at, which are at `at` in `memory`, for the next run. It has the
    /// functions `merged` in it, as the sites from number `first`.
    #[expect(clippy::too_many_arguments, reason = "the parts of a function's machine code")]
    pub(crate) fn keep(&self, source: &Source, entries: &[u32], first: usize, merged: &[Merged<'_>], memory: &Arc<Executable>, at: usize, size: usize, cost: u32, better: bool) {
        // No function has that digest, so that nothing is merged at those before.
        let before = std::iter::repeat_n((u32::MAX, [0; 32]), first);
        let merged = before.chain(merged.iter().map(|Merged { called, .. }| (called.pc, digest(&called.source.code, called.source.nature())))).collect();
        let digest = digest(&source.code, source.nature());
        let mut functions = self.functions();
        let Functions { all: Some(all), new, size: sum, memories, first, .. } = &mut *functions else { return };
        // Another page of the process can be behind.
        if !better && all.get(&digest).is_some_and(|before| before.better) {
            return;
        }
        if self.file.is_none() {
            if *sum + size > if *first { Again::FIRST } else { Self::MOST_FOR_NOW } {
                return;
            }
            *sum += size;
            memories.insert(memory.base(), memory.bytes().len());
        }
        if let Some(before) = all.insert(digest, Function { memory: Arc::clone(memory), at, size, entries: entries.into(), merged, unrun: source.all_unrun().into(), age: 0, cost, better })
            && self.file.is_none()
        {
            *sum -= before.size;
        }
        *new = true;
    }

    /// Whether code that nobody waits for is still worth making.
    pub(crate) fn wants(&self, source: &Source) -> bool {
        let digest = digest(&source.code, source.nature());
        let functions = self.functions();
        let most = if functions.first { Again::FIRST } else { Self::MOST_FOR_NOW };
        // Most functions find no room in the last of it.
        let is_full = functions.size >= most - most / 64;
        !functions.gone && !is_full && functions.all.as_ref().is_some_and(|all| !all.contains_key(&digest))
    }

    fn save(&self) -> std::io::Result<()> {
        let Some(file) = &self.file else { return Ok(()) };
        let mut functions = self.functions();
        if functions.all.is_none() || !core::mem::take(&mut functions.new) {
            return Ok(());
        }
        let (bytes, _) = functions.write(Self::MOST, false);
        drop(functions);
        let Some(mark) = mark(&bytes) else { return Ok(()) };
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder)?;
        }
        // Another program may read the file meanwhile, or write to it.
        let part = file.with_extension(std::format!("{}.part", std::process::id()));
        fs::write(&part, [&mark[..], &bytes].concat())?;
        fs::rename(&part, file).inspect_err(|_| {
            let _ = fs::remove_file(&part);
        })
    }

    /// What the file has, if this program wrote it and it is whole.
    fn read(file: &Path) -> Option<HashMap<Digest, Function>> {
        let bytes = fs::read(file).ok()?;
        let (marked, bytes) = bytes.split_first_chunk::<32>()?;
        if mark(bytes)? != *marked {
            return None;
        }
        Self::parse(bytes)
    }

    /// What [`Functions::write`] wrote.
    fn parse(bytes: &[u8]) -> Option<HashMap<Digest, Function>> {
        let mut found = Vec::new();
        let mut rest = bytes;
        while !rest.is_empty() {
            let (digest, after) = rest.split_first_chunk::<32>()?;
            let (&age, after) = after.split_first()?;
            let (age, better) = (age & !Self::BETTER, age & Self::BETTER != 0);
            let (cost, after) = number(after)?;
            let (entries, after) = number(after)?;
            let (unrun, after) = number(after)?;
            let (merged, after) = number(after)?;
            let (size, after) = number(after)?;
            let (entries, after) = after.split_at_checked(entries.checked_mul(4)?)?;
            let (unrun, after) = after.split_at_checked(unrun.checked_mul(4)?)?;
            let (merged, after) = after.split_at_checked(merged.checked_mul(36)?)?;
            let (code, after) = after.split_at_checked(size)?;
            let merged = merged.as_chunks::<36>().0.iter().map(|m| Some((number(m)?.0 as u32, *m.last_chunk::<32>()?))).collect::<Option<Box<[_]>>>()?;
            let [entries, unrun] = [entries, unrun].map(|all| all.as_chunks::<4>().0.iter().map(|n| u32::from_le_bytes(*n)).collect::<Box<[u32]>>());
            found.push((*digest, (age, better), cost as u32, [entries, unrun], merged, code));
            rest = after;
        }
        if found.is_empty() {
            return Some(HashMap::new());
        }
        let memory = Arc::new(Executable::new(&found.iter().map(|f| f.5).collect::<Vec<_>>())?);
        let mut at = 0;
        let functions = found.into_iter().map(|(digest, (age, better), cost, [entries, unrun], merged, code)| {
            let function = Function { memory: Arc::clone(&memory), at, size: code.len(), entries, merged, unrun, age, cost, better };
            at += code.len().next_multiple_of(Executable::ALIGN);
            (digest, function)
        });
        Some(functions.collect())
    }
}

impl Shelf for Kept {
    fn find(&self, code: &Code, nature: Nature) -> Result<Machine, u32> {
        let mut functions = self.functions();
        let digest = digest(code, nature);
        let found = self.look(&mut functions, &digest, code);
        found.ok_or_else(|| if self.file.is_some() { 0 } else { functions.before + functions.looked_for(&digest) })
    }

    fn keeps(&self) -> bool {
        !self.functions().first
    }

    fn lasts(&self) -> bool {
        self.file.is_some()
    }

    fn as_any(self: Arc<Self>) -> Arc<dyn core::any::Any + Send + Sync> {
        self
    }
}

impl Kept {
    fn look(&self, functions: &mut Functions, of: &Digest, code: &Code) -> Option<Machine> {
        let all = functions.all.get_or_insert_with(|| self.file.as_deref().and_then(Self::read).unwrap_or_default());
        let started = Instant::now();
        let function = all.get_mut(of);
        stats::time(&stats::FIND_NS, started);
        stats::add(&stats::LOOKUPS, 1);
        let function = function.filter(|f| f.entries.is_sorted() && f.entries.last().is_some_and(|&last| (last as usize) < code.insns.len()))?;
        function.age = 0;
        let memory = Arc::clone(&function.memory);
        stats::add(&stats::HITS, 1);
        stats::add(&stats::AVOIDED_CPU_NS, u64::from(function.cost) * 1000);
        stats::first(&stats::FIRST_FOUND_NS);
        let sites = function.merged.iter().map(|&(pc, merged)| Site::later(pc, Arc::new(move |code: &Code, nature| digest(code, nature) == merged))).collect();
        // SAFETY: a program that is the same one made it for the same bytecode, see `mark` and `digest`.
        unsafe { Machine::new(crate::launcher()?, memory.base() + function.at, &function.entries, sites, Box::new(memory)) }.map(|machine| machine.into_better(function.better).without(function.unrun.clone()))
    }
}

fn number(bytes: &[u8]) -> Option<(usize, &[u8])> {
    let (n, rest) = bytes.split_first_chunk::<4>()?;
    Some((u32::from_le_bytes(*n) as usize, rest))
}

/// Of all that the machine code of a function depends on. What the compiler goes by besides, such as how properties were found,
/// the code tests when it runs.
fn digest(code: &Code, nature: Nature) -> Digest {
    let mut all = Vec::with_capacity(16 + code.insns.len() * 8);
    let mut word = |w: u64| all.extend_from_slice(&w.to_le_bytes());
    word(u64::from(code.registers) << 32 | u64::from(code.params));
    word(u64::from(nature.wraps_this) << 1 | u64::from(nature.derived));
    word(code.insns.len() as u64);
    code.insns.iter().for_each(|w| word(w.bits()));
    word(code.handlers.len() as u64);
    for h in &*code.handlers {
        word(u64::from(h.start) << 32 | u64::from(h.end));
        word(u64::from(h.handler));
    }
    for constant in &*code.constants {
        match constant {
            Constant::Number(n) => {
                word(0);
                word(n.to_bits());
            }
            // The names of properties, some of which it treats in their own way.
            Constant::String(s) => word(match &**s {
                "length" => 1,
                "charCodeAt" => 6,
                name if !Source::is_common(name) => 7,
                _ => 2,
            }),
            Constant::Utf16(_) => word(3),
            Constant::JumpTable(cases) => {
                word(4);
                word(cases.len() as u64);
                cases.iter().for_each(|&c| word(u64::from(c)));
            }
            // The interpreter does what needs these.
            _ => word(5),
        }
    }
    Sha256::digest(&all).into()
}

/// What tells this build of the program from others, which can have other helpers at the same places of their table. The program's file can be replaced by a newer
/// one while the program runs, and a process that starts then is of that one. Such a process may be unable to look at the file, so this goes by what is in memory.
fn build() -> Option<&'static Digest> {
    static BUILD: OnceLock<Option<Digest>> = OnceLock::new();
    let make = || {
        let mut all = Sha256::new();
        // The code between compiled functions and the rest: how the compiler makes it, and which places it knows.
        all.update(crate::launcher_code()?.1.bytes());
        let own = [shelf as fn(&'static str, &'static ScriptText) -> _ as usize, mark as fn(_) -> _ as usize, give as fn(_) -> _ as usize];
        let first = own[0];
        own.into_iter().map(|function| function.wrapping_sub(first)).chain(Helpers::distances()).for_each(|n| all.update(n.to_le_bytes()));
        Some(all.finalize().into())
    };
    BUILD.get_or_init(make).as_ref()
}

/// What the machine code of scripts is made for: the processor with its features, and the settings of the compiler.
pub fn target() -> Option<String> {
    let isa = crate::isa(true)?;
    let processor: Vec<String> = isa.isa_flags().iter().map(ToString::to_string).collect();
    Some(std::format!("{} {processor:?} {}", isa.triple(), isa.flags()))
}

/// The digest that a file with these bytes begins with. It is another one for another program or another processor.
fn mark(bytes: &[u8]) -> Option<Digest> {
    static PROGRAM: OnceLock<Option<Digest>> = OnceLock::new();
    let program = PROGRAM.get_or_init(|| {
        let file = fs::metadata(std::env::current_exe().ok()?).ok()?;
        let written = file.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
        // Raw per-script files can outlive the executable. Distinguish the helper-table ABI even when an update preserves file metadata.
        let text = std::format!("{} {} {} {} {}", env!("CARGO_PKG_VERSION"), file.len(), written.as_nanos(), target()?, size_of::<Helpers>());
        Some(Sha256::digest(text).into())
    });
    Some(Sha256::new().chain_update((*program)?).chain_update(bytes).finalize().into())
}
