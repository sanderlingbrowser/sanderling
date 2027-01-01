//! Machine code that lasts from one run of the program to the next.
//!
//! A program that loads the same scripts each time it starts, as a browser does with those of its extensions, compiles the
//! same functions each time. Here their machine code is kept in a file, and a function gets it at its first call. That is
//! as good as compiling it again: machine code has no addresses in it and tests the types that it goes by. What it does
//! depend on is the function's bytecode, by whose digest it is found, and the program itself, for which the file is
//! marked.

use core::hash::Hasher as _;
use core::ops::Range;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::string::{String, ToString};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::vec::Vec;

use j8bytecode::{Code, Constant};
use j8executor::{Helpers, Machine, Nature, Shelf, Site, Source};
use j8framework::ScriptText;
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use sha2::{Digest as _, Sha256};

use crate::Executable;
use crate::script::Merged;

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

static LIBRARY: OnceLock<Library> = OnceLock::new();

/// Keeps the machine code of all scripts whose address begins with `scheme`, such as `extension://`, in `folder`: one file for
/// each host. For scripts that the user installed, as it tells which ones ran. Only the first call counts.
///
/// Whoever can write to the folder can have the program run any code.
pub fn keep(folder: PathBuf, scheme: &str) {
    LIBRARY.get_or_init(|| Library { folder, scheme: scheme.to_string(), shelves: Mutex::default() });
}

/// The machine code of scripts that pages load: those of a site (and installed extensions in
/// sandboxed content processes) are kept from the first visit on so reloads and restarts reuse
/// compiled code immediately.
#[derive(Default)]
struct Again {
    scripts: HashMap<Key, Loads>,
    /// Sanderling: in-flight background fetch + digest indexing started by [`take_later`].
    pending: Option<Arc<PendingAsk>>,
    /// What that was, indexed by script key and site-wide function bytecode digest.
    given: Option<Given>,
    /// How many scripts were loaded.
    clock: u64,
}

/// Sanderling: generation bumped by [`take_later`] so `Kept::find` lazily hydrates its script
/// on first hit (including scripts precompiled before `take_later` arrived) without locking `AGAIN`
/// on every lookup.
static GIVEN_GEN: AtomicU64 = AtomicU64::new(0);

/// Sanderling: fast-path flag indicating `Again::given` has site-wide bytecode digests available
/// for fallback lookup when a script key misses (e.g. nonce-bearing inline scripts or `eval`).
static HAS_GIVEN: AtomicBool = AtomicBool::new(false);

/// What [`give`] gave in another process.
pub type Bytes = Box<dyn AsRef<[u8]> + Send + Sync>;

/// Gives [`Bytes`], or nothing.
pub type Ask = Box<dyn FnOnce() -> Option<Bytes> + Send>;

/// Sanderling: asynchronous state for receiving [`Bytes`] and scanning script/digest headers off
/// `Script#1`. Lock order is strictly `AGAIN -> PendingAsk::state`.
struct PendingAsk {
    state: Mutex<AskState>,
    ready: Condvar,
}

enum AskState {
    Deferred(Option<Ask>),
    Loading,
    Done(Option<Given>),
}

impl PendingAsk {
    fn new(ask: Ask) -> Self {
        Self {
            state: Mutex::new(AskState::Deferred(Some(ask))),
            ready: Condvar::new(),
        }
    }

    fn resolve(&self) {
        let ask = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            match &mut *state {
                AskState::Deferred(slot) => {
                    let ask = slot.take();
                    *state = AskState::Loading;
                    ask
                }
                AskState::Loading | AskState::Done(_) => return,
            }
        };
        let given = ask.and_then(|f| f()).map(Given::new);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        *state = AskState::Done(given);
        self.ready.notify_all();
    }

    fn wait_ready(&self) {
        self.resolve();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        while matches!(*state, AskState::Loading) {
            state = self.ready.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn take_if_done(&self) -> Option<Given> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *state {
            AskState::Done(given) => given.take(),
            AskState::Deferred(_) | AskState::Loading => None,
        }
    }
}

/// One script's serialized functions inside [`Given::bytes`], hydrated into executable pages
/// lazily on first `Kept::find()` hit rather than eagerly inside `Again::load()`.
struct GivenScript {
    key: Key,
    /// Where in `Given::bytes` the serialized functions of this script are.
    place: Range<usize>,
    /// True once an exact `Key` match moved this script's functions into a `Kept`.
    taken_by_key: bool,
    /// Lazily materialized functions for site-wide `Digest` fallback hits.
    materialized: Option<HashMap<Digest, Function>>,
}

/// Machine code that another process made.
struct Given {
    bytes: Bytes,
    scripts: Vec<GivenScript>,
    /// Exact script `(hash, len)` -> index into `scripts`.
    by_key: FxHashMap<Key, usize>,
    /// Sanderling: site-wide bytecode `Digest` -> `(script_idx, raw_age_and_flags)` across all
    /// scripts in `Given` so unchanged functions inside nonce-bearing inline scripts, `blob:`,
    /// `about:blank`, and `eval` hit cached machine code safely.
    by_digest: FxHashMap<Digest, (usize, u8)>,
    /// Sanderling: immutable 64-bit structural fingerprint set across all scripts in `Given`,
    /// shared via `Arc` with hydrated `Kept` shelves so cold `Kept::find()` misses skip `Sha256`
    /// and never contend on `AGAIN`.
    fingerprints: Arc<FxHashSet<u64>>,
}

impl Given {
    fn new(bytes: Bytes) -> Self {
        let all = (*bytes).as_ref();
        let mut scripts = Vec::new();
        let mut by_key = FxHashMap::default();
        let mut by_digest = FxHashMap::default();
        let mut fingerprints = FxHashSet::default();
        let build = build().filter(|build| all.starts_with(*build));
        if build.is_none() {
            std::eprintln!("The machine code of an earlier process is not from this build");
        }
        let mut at = build.map_or(all.len(), |build| build.len());
        while let Some((head, _)) = all.get(at..).and_then(<[u8]>::split_first_chunk::<{ Again::HEAD }>) {
            let (hash, rest) = head.split_first_chunk().expect("8 of 20 bytes");
            let (length, size) = rest.split_first_chunk().expect("8 of 12 bytes");
            let Some(start) = at.checked_add(Again::HEAD) else { break };
            let Some(end) = start.checked_add(number(size).expect("4 bytes").0) else { break };
            at = end;
            if let Some(slice) = all.get(start..end) {
                let key = (u64::from_le_bytes(*hash), u64::from_le_bytes(*length) as usize);
                let script_idx = scripts.len();
                Self::scan_digests(slice, script_idx, &mut by_digest, &mut fingerprints);
                by_key.entry(key).or_insert(script_idx);
                scripts.push(GivenScript {
                    key,
                    place: start..end,
                    taken_by_key: false,
                    materialized: None,
                });
            }
        }
        Self { bytes, scripts, by_key, by_digest, fingerprints: Arc::new(fingerprints) }
    }

    /// Sanderling: lightweight header scan over one script's serialized function records.
    /// Allocates zero `Executable` memory and zero per-function buffers.
    fn scan_digests(
        slice: &[u8],
        script_idx: usize,
        by_digest: &mut FxHashMap<Digest, (usize, u8)>,
        fingerprints: &mut FxHashSet<u64>,
    ) {
        let mut rest = slice;
        while !rest.is_empty() {
            let Some((digest, after)) = rest.split_first_chunk::<32>() else { break };
            let Some((&raw_age, after)) = after.split_first() else { break };
            let Some((fp_bytes, after)) = after.split_first_chunk::<8>() else { break };
            let Some((entries, after)) = number(after) else { break };
            let Some((merged, after)) = number(after) else { break };
            let Some((size, after)) = number(after) else { break };
            let Some(skip) = entries
                .checked_mul(4)
                .and_then(|n| merged.checked_mul(36).and_then(|m| n.checked_add(m)))
                .and_then(|n| n.checked_add(size))
            else {
                break;
            };
            let Some((_, after)) = after.split_at_checked(skip) else { break };
            fingerprints.insert(u64::from_le_bytes(*fp_bytes));
            let new_opted = (raw_age & Kept::OPTED) != 0;
            let new_age = raw_age & Kept::AGE_MASK;
            by_digest
                .entry(*digest)
                .and_modify(|entry| {
                    let old_opted = (entry.1 & Kept::OPTED) != 0;
                    let old_age = entry.1 & Kept::AGE_MASK;
                    if (new_opted && !old_opted) || (new_opted == old_opted && new_age < old_age) {
                        *entry = (script_idx, raw_age);
                    }
                })
                .or_insert((script_idx, raw_age));
            rest = after;
        }
    }
}

struct Loads {
    kept: Arc<Kept>,
    last: u64,
}

impl Again {
    /// So many scripts are remembered. Those that were not loaded for the longest time go.
    const MOST: usize = 512;
    /// And so many of them with compiled machine code.
    // Sanderling: raised from 128 to 256 for large multi-bundle web apps like Gmail.
    const KEPT: usize = 256;
    /// All that machine code takes no more than this, once the next script with some is loaded.
    // Sanderling: raised from 48 MiB to 128 MiB so 64 MiB warm caches plus Tier-2 Ion upgrade
    // headroom never trigger premature eviction of main application bundles.
    const SIZE: usize = 128 << 20;
    /// Shorter ones hardly have functions that are worth it.
    const SHORT: usize = 1000;

    /// Before the functions of a script that another process gets: its key, and how many bytes there are.
    const HEAD: usize = 20;

    /// Sanderling: minimum new Tier-1 functions required before rewriting a warm cache when no
    /// Tier-2 `opted` upgrades occurred (cold runs with `given.is_none()` always save).
    const MIN_WARM_NEW: usize = 8;

    fn get() -> MutexGuard<'static, Self> {
        static AGAIN: OnceLock<Mutex<Again>> = OnceLock::new();
        AGAIN.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sanderling: installs a finished background [`PendingAsk`] if it is still current.
    fn install_pending(pending: &Arc<PendingAsk>) {
        let mut again = Self::get();
        if again.pending.as_ref().is_some_and(|p| Arc::ptr_eq(p, pending)) {
            again.pending = None;
            again.given = pending.take_if_done();
            let has_given = again.given.as_ref().is_some_and(|g| !g.by_digest.is_empty());
            HAS_GIVEN.store(has_given, Ordering::Release);
        }
    }

    /// Sanderling: acquires `AGAIN` after ensuring any in-flight `PendingAsk` has completed and
    /// been installed, without ever holding `AGAIN` while waiting on IPC or header scanning.
    fn lock_with_given() -> MutexGuard<'static, Self> {
        loop {
            let again = Self::get();
            let Some(pending) = again.pending.clone() else {
                return again;
            };
            drop(again);
            pending.wait_ready();
            let mut again = Self::get();
            if again.pending.as_ref().is_some_and(|p| Arc::ptr_eq(p, &pending)) {
                again.pending = None;
                again.given = pending.take_if_done();
                let has_given = again.given.as_ref().is_some_and(|g| !g.by_digest.is_empty());
                HAS_GIVEN.store(has_given, Ordering::Release);
                return again;
            }
        }
    }

    /// Sanderling: lazily hydrates `kept` from an exact `Key` match in `Given` on first `find()`
    /// hit, maintaining strict lock order `AGAIN -> kept.functions`.
    fn hydrate_script(key: Option<Key>, kept: &Kept, target_gen: u64) {
        let mut again = Self::lock_with_given();
        let given_fps = again
            .given
            .as_ref()
            .filter(|g| !g.fingerprints.is_empty())
            .map(|g| Arc::clone(&g.fingerprints));
        let mut parsed_to_install = None;
        if let Some(key) = key
            && let Some(given) = again.given.as_mut()
            && let Some(&script_idx) = given.by_key.get(&key)
        {
            let bytes = (*given.bytes).as_ref();
            let script = &mut given.scripts[script_idx];
            if !script.taken_by_key {
                script.taken_by_key = true;
                parsed_to_install = script
                    .materialized
                    .take()
                    .or_else(|| bytes.get(script.place.clone()).and_then(Kept::parse));
            }
        }
        {
            let mut functions = kept.functions();
            functions.given_fingerprints = given_fps;
            if let Some(parsed) = parsed_to_install {
                let all = functions.all.get_or_insert_with(HashMap::new);
                for (digest, func) in parsed {
                    all.entry(digest)
                        .and_modify(|existing| {
                            if !existing.opted && func.opted {
                                *existing = func.clone();
                            }
                        })
                        .or_insert(func);
                }
                functions.hold();
            }
            if functions.given_fingerprints.is_some() || !functions.fingerprints.is_empty() {
                kept.has_entries.store(true, Ordering::Release);
            }
        }
        kept.hydrated_gen.store(target_gen, Ordering::Release);
    }

    /// Sanderling: site-wide bytecode-`Digest` lookup across all `Given` scripts, materializing
    /// the owning `GivenScript`'s executable pages lazily on first hit.
    fn find_in_given(digest: &Digest) -> Option<Function> {
        let mut again = Self::lock_with_given();
        let (script_idx, taken_key) = {
            let given = again.given.as_ref()?;
            let &(script_idx, _) = given.by_digest.get(digest)?;
            let script = &given.scripts[script_idx];
            (script_idx, script.taken_by_key.then_some(script.key))
        };
        if let Some(key) = taken_key
            && let Some(loads) = again.scripts.get(&key)
            && let Some(func) = loads.kept.functions().all.as_ref().and_then(|all| all.get(digest)).cloned()
        {
            return Some(func);
        }
        let given = again.given.as_mut()?;
        let bytes = (*given.bytes).as_ref();
        let script = &mut given.scripts[script_idx];
        let map = script
            .materialized
            .get_or_insert_with(|| bytes.get(script.place.clone()).and_then(Kept::parse).unwrap_or_default());
        map.get(digest).cloned()
    }

    fn load(&mut self, key: Key) -> Arc<Kept> {
        self.clock += 1;
        let last = self.clock;
        if let Some(loads) = self.scripts.get_mut(&key) {
            loads.last = last;
            let kept = Arc::clone(&loads.kept);
            self.evict_excess();
            return kept;
        }
        // Sanderling: do not call `Executable::new()` synchronously inside `load()`; functions are
        // hydrated lazily from `Given` on first `Kept::find()` hit.
        let kept = Arc::new(Kept::for_now(key));
        self.scripts.insert(key, Loads { kept: Arc::clone(&kept), last });
        self.evict_excess();
        kept
    }

    fn evict_excess(&mut self) {
        // Sanderling: evict scripts with zero compiled code before evicting scripts holding code.
        if self.scripts.len() > Self::MOST
            && !self.make_room(0, |functions| functions.size == 0)
        {
            self.make_room(Self::MOST, |_| true);
        }
        self.make_room(Self::KEPT, |functions| functions.size > 0);
        while self.size() > Self::SIZE {
            if !self.make_room(0, |functions| functions.size > 0) {
                break;
            }
        }
    }

    /// See [`give`].
    fn give(&mut self, most: usize) -> Option<Vec<u8>> {
        let mut any_new = false;
        let mut total_new_count = 0usize;
        let mut any_new_opted = false;
        for loads in self.scripts.values() {
            let functions = loads.kept.functions();
            if functions.new {
                any_new = true;
                total_new_count = total_new_count.saturating_add(functions.new_count);
                any_new_opted |= functions.new_opted;
            }
        }
        if !any_new {
            return None;
        }
        // Sanderling: on warm runs that already received cached code (`given.is_some()`), avoid
        // rewriting a multi-megabyte blob for minor cold-tail churn (< 8 Tier-1 functions and no
        // Tier-2 `opted` upgrades). Cold runs (`given.is_none()`) always persist even 1 function.
        if self.given.is_some() && !any_new_opted && total_new_count < Self::MIN_WARM_NEW {
            return None;
        }
        // Sanderling: prioritize scripts by descending `(total_hits, total_compiled_size)` so core
        // application bundles (e.g. Gmail's main JS) are never truncated by late secondary scripts.
        let mut order: Vec<(Key, u64, usize, Arc<Kept>)> = self
            .scripts
            .iter()
            .map(|(&key, loads)| {
                let functions = loads.kept.functions();
                let total_hits: u64 = functions.all.iter().flatten().map(|(_, f)| u64::from(f.hits)).sum();
                (key, total_hits, functions.size, Arc::clone(&loads.kept))
            })
            .collect();
        order.sort_unstable_by_key(|&(_, total_hits, total_size, _)| {
            (core::cmp::Reverse(total_hits), core::cmp::Reverse(total_size))
        });
        // Sanderling: deduplicate by `Digest` across all `self.scripts`, ensuring the best copy
        // (`opted == true` preferred over `false`, then highest `hits`, then lowest `age`) is
        // emitted once under the highest-priority script that references it.
        let mut best_info: FxHashMap<Digest, (usize, usize, bool, u32, u8)> = FxHashMap::default();
        for (idx, (_, _, _, kept)) in order.iter().enumerate() {
            let functions = kept.functions();
            for (&digest, f) in functions.all.iter().flatten() {
                if f.age >= Kept::OLD {
                    continue;
                }
                best_info
                    .entry(digest)
                    .and_modify(|entry| {
                        let cand = (f.opted, f.hits, core::cmp::Reverse(f.age));
                        let cur = (entry.2, entry.3, core::cmp::Reverse(entry.4));
                        if cand > cur {
                            entry.1 = idx;
                            entry.2 = f.opted;
                            entry.3 = f.hits;
                            entry.4 = f.age;
                        }
                    })
                    .or_insert((idx, idx, f.opted, f.hits, f.age));
            }
        }
        let mut upgrades_by_owner: FxHashMap<usize, Vec<Digest>> = FxHashMap::default();
        for (&digest, &(first_idx, best_idx, ..)) in &best_info {
            if best_idx != first_idx {
                upgrades_by_owner.entry(best_idx).or_default().push(digest);
            }
        }
        let mut upgrades: FxHashMap<Digest, Function> = FxHashMap::default();
        for (best_idx, digests) in upgrades_by_owner {
            let functions = order[best_idx].3.functions();
            if let Some(all_fns) = &functions.all {
                for digest in digests {
                    if let Some(f) = all_fns.get(&digest) {
                        upgrades.insert(digest, f.clone());
                    }
                }
            }
        }

        let mut seen_digests: FxHashSet<Digest> = FxHashSet::default();
        let mut all = build()?.to_vec();
        for (key, _, _, kept) in order {
            let mut functions = kept.functions();
            functions.new = false;
            functions.new_count = 0;
            functions.new_opted = false;
            let budget = most.saturating_sub(all.len().saturating_add(Self::HEAD));
            let encoded = functions.write_dedup(budget, &mut seen_digests, &upgrades);
            Self::add(&mut all, most, key, &encoded);
        }
        // The next page may be one that loads these. None if there is only the mark of the build, as when all noted code is gone.
        // Sanderling: stream-scan un-taken `given.scripts` record headers (zero `Executable`
        // allocations), skipping digests already written or age-expired (`age >= Kept::OLD`) and
        // bumping the serialized `age` byte on surviving records.
        if let Some(given) = &self.given {
            let bytes = (*given.bytes).as_ref();
            let mut script_buf = Vec::new();
            for (script_idx, script) in given.scripts.iter().enumerate() {
                if script.taken_by_key {
                    continue;
                }
                let budget = most.saturating_sub(all.len().saturating_add(Self::HEAD));
                if budget < Kept::RECORD_HEAD {
                    break;
                }
                let Some(slice) = bytes.get(script.place.clone()) else {
                    continue;
                };
                script_buf.clear();
                let mut rest = slice;
                while !rest.is_empty() {
                    let record_start = rest;
                    let Some((digest, after)) = rest.split_first_chunk::<32>() else { break };
                    let Some((&raw_age, after)) = after.split_first() else { break };
                    let Some((_, after)) = after.split_first_chunk::<8>() else { break };
                    let Some((entries, after)) = number(after) else { break };
                    let Some((merged, after)) = number(after) else { break };
                    let Some((size, after)) = number(after) else { break };
                    let Some(skip) = entries
                        .checked_mul(4)
                        .and_then(|n| merged.checked_mul(36).and_then(|m| n.checked_add(m)))
                        .and_then(|n| n.checked_add(size))
                    else {
                        break;
                    };
                    let Some((_, next)) = after.split_at_checked(skip) else { break };
                    let record_len = record_start.len() - next.len();
                    rest = next;

                    let age = (raw_age & Kept::AGE_MASK).saturating_add(1);
                    if age >= Kept::OLD || seen_digests.contains(digest) {
                        continue;
                    }
                    // Prefer a fresher / `opted` non-expired copy in another un-taken script if one exists.
                    if given.by_digest.get(digest).is_some_and(|&(best_idx, best_raw_age)| {
                        best_idx != script_idx
                            && !given.scripts[best_idx].taken_by_key
                            && (best_raw_age & Kept::AGE_MASK).saturating_add(1) < Kept::OLD
                    }) {
                        continue;
                    }
                    if script_buf.len().saturating_add(record_len) > budget {
                        continue;
                    }
                    seen_digests.insert(*digest);
                    let new_raw_age = (raw_age & Kept::OPTED) | age;
                    script_buf.extend_from_slice(&record_start[..32]);
                    script_buf.push(new_raw_age);
                    script_buf.extend_from_slice(&record_start[33..record_len]);
                }
                Self::add(&mut all, most, script.key, &script_buf);
            }
        }
        (all.len() > size_of::<Digest>()).then_some(all)
    }

    fn add(to: &mut Vec<u8>, most: usize, (hash, length): Key, functions: &[u8]) {
        if !functions.is_empty() && to.len().saturating_add(Self::HEAD).saturating_add(functions.len()) <= most {
            to.extend_from_slice(&hash.to_le_bytes());
            to.extend_from_slice(&(length as u64).to_le_bytes());
            to.extend_from_slice(&u32::try_from(functions.len()).unwrap_or(u32::MAX).to_le_bytes());
            to.extend_from_slice(functions);
        }
    }

    /// Of all memory with the code of these scripts. One function keeps what was made at the same time, for other scripts too.
    fn size(&self) -> usize {
        let mut memories = HashMap::new();
        for kept in self.scripts.values().map(|loads| &loads.kept) {
            memories.extend(&kept.functions().memories);
        }
        memories.values().sum()
    }

    /// Leaves `most` of those that `counts` is so for. Returns whether an entry was removed.
    fn make_room(&mut self, most: usize, counts: impl Fn(&Functions) -> bool) -> bool {
        // Sanderling: evict least-useful scripts `(total_hits, opted_count, last)` rather than
        // dropping earliest-loaded main bundles (`clock = 1`) first.
        let mut matched = 0usize;
        let mut victim: Option<(Key, (u64, usize, u64))> = None;
        for (&key, loads) in &self.scripts {
            let functions = loads.kept.functions();
            if !counts(&functions) {
                continue;
            }
            matched += 1;
            let (total_hits, opted_count) = functions
                .all
                .iter()
                .flatten()
                .fold((0u64, 0usize), |(hits, opted), (_, f)| {
                    (hits.saturating_add(u64::from(f.hits)), opted + usize::from(f.opted))
                });
            let score = (total_hits, opted_count, loads.last);
            if victim.is_none_or(|(_, best)| score < best) {
                victim = Some((key, score));
            }
        }
        if matched > most
            && let Some((key, _)) = victim
        {
            self.scripts.remove(&key);
            // Sanderling: clear `taken_by_key` in `Given` so `Again::give()` never drops an
            // evicted script's previously persisted code from both `self.scripts` and `self.given`.
            if let Some(given) = self.given.as_mut()
                && let Some(&script_idx) = given.by_key.get(&key)
                && let Some(script) = given.scripts.get_mut(script_idx)
            {
                script.taken_by_key = false;
            }
            return true;
        }
        false
    }
}

/// The code of the scripts that belong together with `text` from `address`, if it is to be kept.
pub fn shelf(address: &str, text: &ScriptText) -> Option<Arc<Kept>> {
    // Sanderling: when direct file storage (`LIBRARY`) is configured (e.g. single-process mode),
    // keep matching-scheme scripts (such as `chrome-extension://`) in their own file as before.
    if let Some(library) = LIBRARY.get()
        && let Some(host) = address.strip_prefix(&library.scheme).and_then(|rest| rest.split('/').next())
    {
        // It becomes the name of a file.
        if !(1..=64).contains(&host.len()) || !host.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        let mut shelves = library.shelves.lock().unwrap_or_else(PoisonError::into_inner);
        let new = || Arc::new(Kept::new(library.folder.join(host).with_extension("code")));
        return Some(Arc::clone(shelves.entry(host.to_string()).or_insert_with(new)));
    }
    // Sanderling: in sandboxed multiprocess mode (`LIBRARY` unset), `gateway.rs` strictly isolates
    // each process to a single verified `CodeKey::Site` or `CodeKey::Extension`, so accept all
    // script addresses (`https://`, `http://`, `chrome-extension://`, `blob:`, `about:blank`,
    // `[eval]`, inline scripts, etc.) above `Again::SHORT`.
    if LIBRARY.get().is_none() || ["https://", "http://", "chrome-extension://"].iter().any(|scheme| address.starts_with(scheme)) {
        if text.len() < Again::SHORT {
            return None;
        }
        let mut hash = FxHasher::default();
        hash.write(text.read().as_bytes());
        return Some(Again::get().load((hash.finish(), text.len())));
    }
    None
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
/// Another build of the program takes none of it.
pub fn give(most: usize) -> Option<Vec<u8>> {
    Again::lock_with_given().give(most)
}

/// Takes what [`give`] gave in another process, for the scripts that pages load from now on. `ask` is called when the first one is loaded. A script's code is only
/// read when a page loads that script.
///
/// # Safety
/// It is machine code, which this process will run: it is from the same program on the same machine, and nobody changed it or does so now.
pub unsafe fn take_later(ask: Ask) {
    let pending = Arc::new(PendingAsk::new(ask));
    {
        let mut again = Again::get();
        again.pending = Some(Arc::clone(&pending));
        GIVEN_GEN.fetch_add(1, Ordering::AcqRel);
    }
    // Sanderling: fetch `Bytes` and scan script/digest headers on a helper thread while the page
    // fetches/parses HTML and JS, keeping `Script#1` free of IPC waits and metadata scans.
    let worker_pending = Arc::clone(&pending);
    let _ = std::thread::Builder::new()
        .name(String::from("CodeHydrate"))
        .spawn(move || {
            worker_pending.resolve();
            Again::install_pending(&worker_pending);
        });
}

/// The machine code of the functions that belong together, by the digest of their bytecode.
pub struct Kept {
    /// None if it is only kept while the program runs.
    file: Option<PathBuf>,
    /// Sanderling: script key in `Again` when `file.is_none()`, for lazy hydration from `Given`.
    key: Option<Key>,
    /// Sanderling: last `GIVEN_GEN` checked against `Given::by_key` for this script.
    hydrated_gen: AtomicU64,
    /// Sanderling: fast-path flag cleared on empty transient shelves until at least one local
    /// function or `Given` fingerprint set is available, avoiding even locking `functions` on
    /// cold first-visit `find()` misses.
    has_entries: AtomicBool,
    functions: Mutex<Functions>,
}

#[derive(Default)]
struct Functions {
    /// None until the file was read.
    all: Option<HashMap<Digest, Function>>,
    /// Sanderling: 64-bit structural fingerprints of all functions currently in `all`.
    fingerprints: FxHashSet<u64>,
    /// Sanderling: shared site-wide fingerprint pre-filter from `Again::given` (if any).
    given_fingerprints: Option<Arc<FxHashSet<u64>>>,
    /// Whether there are some that the file does not have.
    new: bool,
    /// Sanderling: count of newly compiled functions recorded since the last `give()`.
    new_count: usize,
    /// Sanderling: whether any Tier-2 `opted` function was recorded since the last `give()`.
    new_opted: bool,
    /// Of the code that was made while the program runs.
    size: usize,
    /// Where it is, and how much is there, if there is no file.
    memories: HashMap<usize, usize>,
}

impl Functions {
    /// Accounts for the executable memory and fingerprints held by all parsed functions.
    fn hold(&mut self) {
        self.size = 0;
        self.memories.clear();
        self.fingerprints.clear();
        let Self { all: Some(all), size, memories, fingerprints, .. } = self else { return };
        fingerprints.reserve(all.len());
        for function in all.values() {
            *size += function.size;
            memories.insert(function.memory.base(), function.memory.bytes().len());
            fingerprints.insert(function.fingerprint);
        }
    }

    /// Sanderling: populates `fingerprints` from `all` after reading a persisted `.code` file.
    fn hold_fingerprints(&mut self) {
        self.fingerprints.clear();
        let Self { all: Some(all), fingerprints, .. } = self else { return };
        fingerprints.reserve(all.len());
        for function in all.values() {
            fingerprints.insert(function.fingerprint);
        }
    }

    /// The functions that are still there and were called not too long ago, for [`Kept::parse`], as far as `most` bytes last.
    fn write(&self, most: usize) -> Vec<u8> {
        let mut seen = FxHashSet::default();
        let upgrades = FxHashMap::default();
        self.write_dedup(most, &mut seen, &upgrades)
    }

    /// Sanderling: writes non-expired functions not already in `seen` (substituting any better
    /// cross-script copy from `upgrades`), recording emitted digests into `seen`.
    fn write_dedup(&self, most: usize, seen: &mut FxHashSet<Digest>, upgrades: &FxHashMap<Digest, Function>) -> Vec<u8> {
        if most < Kept::RECORD_HEAD {
            return Vec::new();
        }
        let mut order: Vec<(&Digest, &Function)> = self
            .all
            .iter()
            .flatten()
            .filter(|&(digest, _)| !seen.contains(digest))
            .map(|(digest, f)| (digest, upgrades.get(digest).unwrap_or(f)))
            .filter(|&(_, f)| f.age < Kept::OLD)
            .collect();
        // Sanderling: preserve freshest, Tier-2 `opted`, hottest, and most compact functions first,
        // using `*digest` only as a final deterministic tie-breaker instead of random truncation.
        order.sort_unstable_by_key(|&(digest, f)| (f.age, core::cmp::Reverse(f.opted), core::cmp::Reverse(f.hits), f.size, *digest));
        let mut bytes = Vec::new();
        for (digest, f) in order {
            let record_len = Kept::RECORD_HEAD + 4 * f.entries.len() + 36 * f.merged.len() + f.size;
            if bytes.len() + record_len > most {
                if bytes.len() + Kept::RECORD_HEAD > most {
                    break;
                }
                continue;
            }
            seen.insert(*digest);
            bytes.extend_from_slice(digest);
            let raw_age = ((f.age + 1) & Kept::AGE_MASK) | if f.opted { Kept::OPTED } else { 0 };
            bytes.push(raw_age);
            bytes.extend_from_slice(&f.fingerprint.to_le_bytes());
            for n in [f.entries.len(), f.merged.len(), f.size] {
                bytes.extend_from_slice(&u32::try_from(n).unwrap_or(u32::MAX).to_le_bytes());
            }
            bytes.extend(f.entries.iter().flat_map(|n| n.to_le_bytes()));
            for (pc, digest) in &*f.merged {
                bytes.extend_from_slice(&pc.to_le_bytes());
                bytes.extend_from_slice(digest);
            }
            bytes.extend_from_slice(&f.memory.bytes()[f.at..f.at + f.size]);
        }
        bytes
    }
}

#[derive(Clone)]
struct Function {
    memory: Arc<Executable>,
    /// Where in `memory`.
    at: usize,
    size: usize,
    entries: Arc<[u32]>,
    /// The functions merged into it: the instruction that calls, and the digest of the bytecode.
    merged: Arc<[(u32, Digest)]>,
    /// Sanderling: 64-bit structural pre-filter fingerprint serialized in each record header.
    fingerprint: u64,
    /// How often the file was written since a run called it.
    age: u8,
    /// Sanderling: whether compiled with Tier-2 Ion (`IsaKind::ScriptOpt`) rather than Tier-1 Fastalloc.
    opted: bool,
    /// Sanderling: number of `Kept::find()` hits (or 1 on compile) in this run for cache priority.
    hits: u32,
}

impl Kept {
    /// All the code of one file. One extension's takes one or two megabytes.
    // Sanderling: raised from 32 MiB to 64 MiB to match `code_store::MOST_FOR_A_SITE`.
    const MOST: usize = 64 << 20;

    /// All that is made of one script of a page.
    // Sanderling: raised from 32 MiB to 64 MiB for large single-bundle apps like Gmail.
    const MOST_FOR_NOW: usize = 64 << 20;

    /// The file loses functions that so many writers of it did not call.
    const OLD: u8 = 8;

    /// Sanderling: serialized function record header size: 32B digest + 1B age/flags + 8B
    /// structural fingerprint + 12B `(entries, merged, code_size)`.
    const RECORD_HEAD: usize = 32 + 1 + 8 + 12;

    /// Sanderling: bit 7 of the serialized `age` byte marks Tier-2 Ion (`opted`) machine code.
    const OPTED: u8 = 0x80;
    const AGE_MASK: u8 = 0x7F;

    fn new(file: PathBuf) -> Self {
        Self {
            file: Some(file),
            key: None,
            hydrated_gen: AtomicU64::new(0),
            has_entries: AtomicBool::new(true),
            functions: Mutex::default(),
        }
    }

    fn for_now(key: Key) -> Self {
        Self {
            file: None,
            key: Some(key),
            hydrated_gen: AtomicU64::new(0),
            has_entries: AtomicBool::new(false),
            functions: Mutex::new(Functions { all: Some(HashMap::new()), ..Functions::default() }),
        }
    }

    fn functions(&self) -> MutexGuard<'_, Functions> {
        self.functions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn entries_valid(function: &Function, code: &Code) -> bool {
        function.entries.is_sorted() && function.entries.last().is_some_and(|&last| (last as usize) < code.insns.len())
    }

    /// The machine code of `source`, and the instructions it can be entered at, which are at `at` in `memory`, for the next run. It has the
    /// functions `merged` in it, as the sites from number `first`.
    #[expect(clippy::too_many_arguments, reason = "the parts of a function's machine code")]
    pub(crate) fn keep(&self, source: &Source, entries: &[u32], first: usize, merged: &[Merged<'_>], memory: &Arc<Executable>, at: usize, size: usize, opted: bool) {
        // No function has that digest, so that nothing is merged at those before.
        let before = std::iter::repeat_n((u32::MAX, [0; 32]), first);
        let merged: Arc<[(u32, Digest)]> = before.chain(merged.iter().map(|Merged { called, .. }| (called.pc, digest(&called.source.code, called.source.nature())))).collect();
        let nature = source.nature();
        let digest = digest(&source.code, nature);
        let fingerprint = fast_fingerprint(&source.code, nature);
        let mut functions = self.functions();
        let Functions { all: Some(all), fingerprints, size: sum, memories, .. } = &mut *functions else { return };
        // Sanderling: never downgrade a persisted Tier-2 `opted` entry with Tier-1 (`!opted`),
        // while allowing a Tier-2 `opted` compile to upgrade an existing Tier-1 entry.
        let (is_existing, existing_size, existing_hits) = match all.get(&digest) {
            Some(existing) if existing.opted && !opted => return,
            Some(existing) => (true, existing.size, existing.hits),
            None => (false, 0, 0),
        };
        let mut evicted = false;
        if self.file.is_none() {
            let projected = sum.saturating_sub(existing_size).saturating_add(size);
            if projected > Self::MOST_FOR_NOW {
                if is_existing {
                    // Sanderling: updating an existing digest (e.g. Tier-1 -> Tier-2 Ion upgrade)
                    // always replaces the older entry even at `MOST_FOR_NOW`; if `opted`, also trim
                    // cold/large Tier-1 entries when possible to stay within cap.
                    if opted {
                        while sum.saturating_sub(existing_size).saturating_add(size) > Self::MOST_FOR_NOW {
                            let Some(victim) = all
                                .iter()
                                .filter(|&(&d, f)| d != digest && !f.opted)
                                .min_by_key(|(_, f)| (f.hits, core::cmp::Reverse(f.size)))
                                .map(|(&d, _)| d)
                            else {
                                break;
                            };
                            if let Some(removed) = all.remove(&victim) {
                                *sum = sum.saturating_sub(removed.size);
                                evicted = true;
                            }
                        }
                    }
                } else if opted && size <= Self::MOST_FOR_NOW {
                    // Sanderling: inserting a new Tier-2 Ion function at `MOST_FOR_NOW` may evict
                    // cold/large Tier-1 entries instead of silently dropping Tier-2 code.
                    let evictable: usize = all.iter().filter(|(_, f)| !f.opted).map(|(_, f)| f.size).sum();
                    if sum.saturating_sub(evictable).saturating_add(size) > Self::MOST_FOR_NOW {
                        return;
                    }
                    while sum.saturating_add(size) > Self::MOST_FOR_NOW {
                        let Some(victim) = all
                            .iter()
                            .filter(|(_, f)| !f.opted)
                            .min_by_key(|(_, f)| (f.hits, core::cmp::Reverse(f.size)))
                            .map(|(&d, _)| d)
                        else {
                            break;
                        };
                        if let Some(removed) = all.remove(&victim) {
                            *sum = sum.saturating_sub(removed.size);
                            evicted = true;
                        }
                    }
                } else {
                    return;
                }
            }
            *sum = sum.saturating_sub(existing_size).saturating_add(size);
            memories.insert(memory.base(), memory.bytes().len());
        }
        all.insert(
            digest,
            Function {
                memory: Arc::clone(memory),
                at,
                size,
                entries: entries.into(),
                merged,
                fingerprint,
                age: 0,
                opted,
                hits: existing_hits.max(1),
            },
        );
        fingerprints.insert(fingerprint);
        if evicted {
            // Sanderling: rebuild `memories` and `fingerprints` accurately after Tier-1 evictions.
            functions.hold();
        }
        functions.new = true;
        functions.new_count += 1;
        if opted {
            functions.new_opted = true;
        }
        self.has_entries.store(true, Ordering::Release);
    }

    fn save(&self) -> std::io::Result<()> {
        let Some(file) = &self.file else { return Ok(()) };
        let mut functions = self.functions();
        if functions.all.is_none() || !core::mem::take(&mut functions.new) {
            return Ok(());
        }
        functions.new_count = 0;
        functions.new_opted = false;
        let bytes = functions.write(Self::MOST);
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
            let (&raw_age, after) = after.split_first()?;
            let (fp_bytes, after) = after.split_first_chunk::<8>()?;
            let fingerprint = u64::from_le_bytes(*fp_bytes);
            let age = raw_age & Self::AGE_MASK;
            let opted = (raw_age & Self::OPTED) != 0;
            let (entries, after) = number(after)?;
            let (merged, after) = number(after)?;
            let (size, after) = number(after)?;
            let (entries, after) = after.split_at_checked(entries.checked_mul(4)?)?;
            let (merged, after) = after.split_at_checked(merged.checked_mul(36)?)?;
            let (code, after) = after.split_at_checked(size)?;
            let merged = merged.as_chunks::<36>().0.iter().map(|m| Some((number(m)?.0 as u32, *m.last_chunk::<32>()?))).collect::<Option<Arc<[_]>>>()?;
            found.push((*digest, fingerprint, age, opted, entries.as_chunks::<4>().0.iter().map(|n| u32::from_le_bytes(*n)).collect::<Arc<[u32]>>(), merged, code));
            rest = after;
        }
        if found.is_empty() {
            return Some(HashMap::new());
        }
        let memory = Arc::new(Executable::new(&found.iter().map(|f| f.6).collect::<Vec<_>>())?);
        let mut at = 0;
        let functions = found.into_iter().map(|(digest, fingerprint, age, opted, entries, merged, code)| {
            let function = Function { memory: Arc::clone(&memory), at, size: code.len(), entries, merged, fingerprint, age, opted, hits: 0 };
            at += code.len().next_multiple_of(Executable::ALIGN);
            (digest, function)
        });
        Some(functions.collect())
    }
}

impl Shelf for Kept {
    fn find(&self, code: &Code, nature: Nature) -> Option<Machine> {
        // Sanderling: lazily hydrate this script from `Given` on first `find()` hit instead of
        // calling `Executable::new()` synchronously inside `Again::load()`.
        if self.file.is_none() {
            let generation = GIVEN_GEN.load(Ordering::Acquire);
            if generation != 0 && self.hydrated_gen.load(Ordering::Acquire) != generation {
                Again::hydrate_script(self.key, self, generation);
            }
            // Sanderling: skip locking `self.functions` and hashing altogether when neither this
            // script nor `Given` has any cached functions (cold Pass 1 fast path).
            if !self.has_entries.load(Ordering::Acquire) {
                return None;
            }
        }
        // Sanderling: 64-bit structural fingerprint pre-filter (~5 ns) skips cryptographic
        // `Sha256` on guaranteed misses while preserving full 256-bit SHA-256 verification on hits.
        let (in_local, in_given) = {
            let mut functions = self.functions();
            if functions.all.is_none() {
                let loaded = self.file.as_deref().and_then(Self::read).unwrap_or_default();
                functions.all = Some(loaded);
                functions.hold_fingerprints();
            }
            if functions.fingerprints.is_empty() && functions.given_fingerprints.is_none() {
                return None;
            }
            let fp = fast_fingerprint(code, nature);
            let in_local = functions.fingerprints.contains(&fp);
            let in_given = functions.given_fingerprints.as_ref().is_some_and(|g| g.contains(&fp));
            if !in_local && !in_given {
                return None;
            }
            (in_local, in_given)
        };
        let d = digest(code, nature);
        let hit = if in_local {
            let mut functions = self.functions();
            if let Some(function) = functions.all.as_mut().and_then(|all| all.get_mut(&d)).filter(|f| Self::entries_valid(f, code)) {
                function.age = 0;
                function.hits = function.hits.saturating_add(1);
                Some(function.clone())
            } else {
                None
            }
        } else {
            None
        };
        let function = match hit {
            Some(function) => function,
            // Sanderling: site-wide bytecode-`Digest` fallback across all `Given` scripts so
            // unchanged functions inside nonce-bearing inline `<script>`s or `about:blank`/`eval`
            // hit cached machine code safely and get promoted into this script.
            None if self.file.is_none() && in_given && HAS_GIVEN.load(Ordering::Acquire) => {
                let mut function = Again::find_in_given(&d)?;
                if !Self::entries_valid(&function, code) {
                    return None;
                }
                function.age = 0;
                function.hits = 1;
                let mut functions = self.functions();
                if let Functions { all: Some(all), fingerprints, size: sum, memories, .. } = &mut *functions {
                    let existing_size = all.get(&d).map_or(0, |f| f.size);
                    if sum.saturating_sub(existing_size) + function.size <= Self::MOST_FOR_NOW {
                        *sum = sum.saturating_sub(existing_size) + function.size;
                        memories.insert(function.memory.base(), function.memory.bytes().len());
                        fingerprints.insert(function.fingerprint);
                        all.insert(d, function.clone());
                    }
                }
                function
            }
            None => return None,
        };
        let memory = Arc::clone(&function.memory);
        let sites = function.merged.iter().map(|&(pc, merged)| Site::later(pc, Arc::new(move |code: &Code, nature| digest(code, nature) == merged))).collect();
        // SAFETY: a program that is the same one made it for the same bytecode, see `mark` and `digest`.
        unsafe { Machine::new(crate::launcher()?, memory.base() + function.at, &function.entries, sites, Box::new(memory)) }
            .map(|m| m.with_opted(function.opted))
    }

    fn lasts(&self) -> bool {
        self.file.is_some()
    }

    fn as_any(self: Arc<Self>) -> Arc<dyn core::any::Any + Send + Sync> {
        self
    }
}

fn number(bytes: &[u8]) -> Option<(usize, &[u8])> {
    let (n, rest) = bytes.split_first_chunk::<4>()?;
    Some((u32::from_le_bytes(*n) as usize, rest))
}

/// Sanderling: bumped whenever the serialized function record header changes (v2 adds the 8-byte
/// `fast_fingerprint` pre-filter to each record header).
const FORMAT_VERSION: &str = "KEPT-V2";

/// Sanderling: ~5 ns non-cryptographic 64-bit structural pre-filter over deterministic bytecode
/// properties already hashed by [`digest`]. Used only to skip `Sha256` on guaranteed misses;
/// every fingerprint hit is still verified against the full 256-bit cryptographic [`Digest`].
#[inline]
fn fast_fingerprint(code: &Code, nature: Nature) -> u64 {
    #[inline]
    fn mix(mut x: u64) -> u64 {
        x ^= x >> 30;
        x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x ^= x >> 27;
        x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    let insns = &*code.insns;
    let n = insns.len();
    let header = (u64::from(code.registers) << 32)
        | (u64::from(code.params) << 16)
        | (u64::from(nature.wraps_this) << 1)
        | u64::from(nature.derived);
    let counts = ((n as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
        ^ ((code.constants.len() as u64).rotate_left(21))
        ^ ((code.handlers.len() as u64).rotate_left(43));
    let mut h = mix(header ^ counts);
    if n > 0 {
        h = mix(h ^ insns[0].bits());
        h = mix(h ^ insns[n - 1].bits().rotate_left(13));
        if n > 2 {
            h = mix(h ^ insns[n >> 1].bits().rotate_left(29));
            if n > 4 {
                h = mix(h ^ insns[n >> 2].bits().rotate_left(7));
                h = mix(h ^ insns[n - 1 - (n >> 2)].bits().rotate_left(41));
            }
        }
    }
    h
}

/// Of all that the machine code of a function depends on. What the compiler goes by besides, such as how properties were found,
/// the code tests when it runs.
fn digest(code: &Code, nature: Nature) -> Digest {
    let tag = (u8::from(nature.wraps_this) << 1) | u8::from(nature.derived);
    // Sanderling: cache the SHA-256 digest on `Code` (keyed by `Nature` bits) and stream through
    // a fixed stack buffer directly into `Sha256` with zero heap allocations.
    code.cached_digest(tag, || {
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 256];
        let mut len = 0usize;
        {
            let mut word = |w: u64| {
                if len == buf.len() {
                    hasher.update(buf);
                    len = 0;
                }
                buf[len..len + 8].copy_from_slice(&w.to_le_bytes());
                len += 8;
            };
            word(u64::from(code.registers) << 32 | u64::from(code.params));
            word(u64::from(tag));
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
        }
        if len > 0 {
            hasher.update(&buf[..len]);
        }
        hasher.finalize().into()
    })
}

/// What tells this build of the program from others, which can have other helpers at the same places of their table. The program's file can be replaced by a newer
/// one while the program runs, and a process that starts then is of that one. Such a process may be unable to look at the file, so this goes by what is in memory.
fn build() -> Option<&'static Digest> {
    static BUILD: OnceLock<Option<Digest>> = OnceLock::new();
    let make = || {
        let mut all = Sha256::new();
        all.update(FORMAT_VERSION.as_bytes());
        // The code between compiled functions and the rest: how the compiler makes it, and which places it knows.
        all.update(crate::launcher_code()?.1.bytes());
        let own = [shelf as fn(&'static str, &'static ScriptText) -> _ as usize, mark as fn(_) -> _ as usize, give as fn(_) -> _ as usize];
        let first = own[0];
        own.into_iter().map(|function| function.wrapping_sub(first)).chain(Helpers::distances()).for_each(|n| all.update(n.to_le_bytes()));
        Some(all.finalize().into())
    };
    BUILD.get_or_init(make).as_ref()
}

/// The digest that a file with these bytes begins with. It is another one for another program or another processor.
fn mark(bytes: &[u8]) -> Option<Digest> {
    static PROGRAM: OnceLock<Option<Digest>> = OnceLock::new();
    let program = PROGRAM.get_or_init(|| {
        let file = fs::metadata(std::env::current_exe().ok()?).ok()?;
        let written = file.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
        let isa = crate::isa(true)?;
        let processor: Vec<String> = isa.isa_flags().iter().map(ToString::to_string).collect();
        let text = std::format!("{} {FORMAT_VERSION} {} {} {} {:?}", env!("CARGO_PKG_VERSION"), file.len(), written.as_nanos(), isa.triple(), processor);
        Some(Sha256::digest(text).into())
    });
    Some(Sha256::new().chain_update((*program)?).chain_update(bytes).finalize().into())
}
