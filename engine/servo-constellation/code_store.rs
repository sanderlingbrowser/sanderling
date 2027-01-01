/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: machine code of the scripts of sites and installed extensions, persisted safely
//! across processes and browser restarts.
//!
//! A process that runs pages compiles the functions that run often, and ends some time after its
//! last page. Whoever comes back to the site then would wait for the same functions again. So the
//! process gives their code to the browser, which keeps it in an in-memory LRU cache and persists
//! verified blobs atomically on disk under `<data>/code/{sites,ext}/`.
//!
//! This is code that a process runs without a look at it. A page that has taken over its process
//! can put anything here. It must only ever get to processes of the same site or extension, which
//! such a page can harm anyway: [`crate::gateway`] says which site or extension a process is of,
//! and the process has no say in that. The browser never executes the code itself, and validates
//! magic, executable build fingerprint, length, and fast 128-bit payload checksum on every disk
//! read (while `j8cranelift::kept` validates its build SHA-256 and per-function bytecode SHA-256).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use servo_base::generic_channel::{GenericSender, GenericSharedMemory};
use servo_url::Host;

/// How much there is for one site or extension at most. Processes give no more (`machine_code.rs` in script).
// Sanderling: raised from 32 MiB to 64 MiB to keep full Tier-2 Ion caches for large apps like Gmail.
pub(crate) const MOST_FOR_A_SITE: usize = 64 << 20;

/// How much there is in RAM for all sites and extensions. Those that were used last stay.
// Sanderling: raised to 160 MiB to hold multiple warm 64 MiB site caches in RAM.
const MOST_IN_MEMORY: usize = 160 << 20;

/// How much there is on disk across `sites/` and `ext/`. Oldest files by mtime are evicted first.
// Sanderling: 384 MiB disk LRU cap sized for 64 MiB per-site caches.
const MOST_ON_DISK: u64 = 384 << 20;

/// Sanderling: blobs larger than this are inserted into RAM without copying on `router-proxy` and
/// snapshotted into browser-owned shared memory on `CodeStoreWriter` before checksum + disk write.
const INLINE_COPY_THRESHOLD: usize = 64 << 10;

/// Disk file header magic (v3: matches `j8cranelift::kept` v2 record header with 8B fingerprint + 128-bit payload checksum).
const FILE_MAGIC: [u8; 8] = *b"SNDCODE3";

/// Fixed binary header size: 8B magic + 32B build key + 16B payload checksum + 4B payload length.
const HEADER_LEN: usize = 8 + 32 + 16 + 4;

const SITES_SUBDIR: &str = "sites";
const EXT_SUBDIR: &str = "ext";

/// Sanderling: identifies the owner of stored machine code — either a web site (`Host`) or an
/// installed extension (`chrome-extension://<id>`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CodeKey {
    Site(Host),
    Extension(String),
}

impl fmt::Display for CodeKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Site(host) => write!(f, "{host}"),
            Self::Extension(id) => write!(f, "chrome-extension://{id}"),
        }
    }
}

static IS_ON: AtomicBool = AtomicBool::new(true);

static GIVEN: AtomicUsize = AtomicUsize::new(0);

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(Default::default);

enum DiskOp {
    Write {
        site: CodeKey,
        folder: Option<PathBuf>,
        path: Option<PathBuf>,
        code: GenericSharedMemory,
        generation: u64,
        seq: u64,
        needs_snapshot: bool,
    },
    Delete(PathBuf),
    CleanStaleTmp(PathBuf),
    ClearSites {
        folder: PathBuf,
        done: crossbeam_channel::Sender<()>,
    },
    Flush(crossbeam_channel::Sender<()>),
}

static WRITER: OnceLock<Option<crossbeam_channel::Sender<DiskOp>>> = OnceLock::new();

fn writer() -> Option<&'static crossbeam_channel::Sender<DiskOp>> {
    WRITER
        .get_or_init(|| {
            let (tx, rx) = crossbeam_channel::bounded::<DiskOp>(32);
            let spawned = std::thread::Builder::new()
                .name("CodeStoreWriter".to_owned())
                .spawn(move || {
                    for op in rx {
                        match op {
                            DiskOp::Write {
                                site,
                                folder,
                                path,
                                code,
                                generation,
                                seq,
                                needs_snapshot,
                            } => {
                                // Sanderling: coalesce obsolete queued writes — if a newer blob
                                // (or clear/distrust) already superseded `seq`, skip snapshotting,
                                // checksumming, and disk I/O immediately.
                                {
                                    let store = STORE.lock();
                                    if store.generation != generation
                                        || store.sites.get(&site).is_none_or(|e| e.write_seq != seq)
                                    {
                                        continue;
                                    }
                                }
                                // Sanderling: snapshot large shared-memory payloads into
                                // browser-owned memory off `router-proxy` so the sender cannot
                                // mutate bytes mid-checksum or mid-write, then write header +
                                // payload directly without a 32 MiB combined `Vec<u8>`.
                                let owned = if needs_snapshot {
                                    let copy = GenericSharedMemory::from_bytes(&code);
                                    let superseded = {
                                        let mut store = STORE.lock();
                                        if store.generation == generation
                                            && let Some(entry) = store.sites.get_mut(&site)
                                            && entry.write_seq == seq
                                        {
                                            entry.code = copy.clone();
                                            false
                                        } else {
                                            true
                                        }
                                    };
                                    if superseded {
                                        continue;
                                    }
                                    copy
                                } else {
                                    code
                                };
                                if let (Some(folder), Some(path)) = (folder, path)
                                    && let Some(build) = build_key()
                                    && let Some(header) = encode_header(&build, &owned)
                                    && write_atomic_parts(&path, &header, &owned).is_ok()
                                {
                                    evict_disk_lru(&folder, MOST_ON_DISK, &path);
                                }
                            },
                            DiskOp::Delete(path) => {
                                let _ = fs::remove_file(path);
                            },
                            DiskOp::CleanStaleTmp(folder) => {
                                clean_stale_tmp_files(&folder);
                            },
                            DiskOp::ClearSites { folder, done } => {
                                let _ = fs::remove_dir_all(folder.join(SITES_SUBDIR));
                                let _ = done.send(());
                            },
                            DiskOp::Flush(done) => {
                                let _ = done.send(());
                            },
                        }
                    }
                });
            spawned.ok().map(|_| tx)
        })
        .as_ref()
}

type OnGiven = Box<dyn FnOnce() + Send + 'static>;

enum ReadOp {
    Prefetch(CodeKey),
    Get {
        site: CodeKey,
        reply: GenericSender<Option<GenericSharedMemory>>,
        on_given: OnGiven,
    },
}

/// Sanderling: dedicated background thread for disk reads and checksum verification so
/// `browser/router-proxy` never blocks on file I/O or 16-32 MiB integrity scans.
static READER: OnceLock<Option<crossbeam_channel::Sender<ReadOp>>> = OnceLock::new();

fn reader() -> Option<&'static crossbeam_channel::Sender<ReadOp>> {
    READER
        .get_or_init(|| {
            let (tx, rx) = crossbeam_channel::bounded::<ReadOp>(64);
            let spawned = std::thread::Builder::new()
                .name("CodeStoreReader".to_owned())
                .spawn(move || {
                    for op in rx {
                        match op {
                            ReadOp::Prefetch(site) => {
                                let _ = load_from_disk_into_store(&site);
                            },
                            ReadOp::Get {
                                site,
                                reply,
                                on_given,
                            } => {
                                finish_get(&site, reply, on_given);
                            },
                        }
                    }
                });
            spawned.ok().map(|_| tx)
        })
        .as_ref()
}

fn finish_get(
    site: &CodeKey,
    reply: GenericSender<Option<GenericSharedMemory>>,
    on_given: OnGiven,
) {
    if let Some(code) = load_from_disk_into_store(site) {
        on_given();
        GIVEN.fetch_add(1, Ordering::Relaxed);
        let _ = reply.send(Some(code));
    } else {
        let _ = reply.send(None);
    }
}

fn delete_disk_file(path: PathBuf) {
    if let Some(Some(tx)) = WRITER.get() {
        let _ = tx.send(DiskOp::Delete(path));
    } else {
        let _ = fs::remove_file(path);
    }
}

#[derive(Default)]
struct Store {
    sites: HashMap<CodeKey, Stored>,
    /// Those that had a process with stored code which crashed. That can be the fault of the code.
    distrusted: HashSet<CodeKey>,
    /// How often something was asked for or put here.
    clock: u64,
    /// Incremented on clears so concurrent disk reads cannot repopulate forgotten entries.
    generation: u64,
    /// Base directory (`<data>/code`) for on-disk persistence under `sites/` and `ext/`.
    folder: Option<PathBuf>,
}

struct Stored {
    code: GenericSharedMemory,
    last: u64,
    /// Sanderling: sequence number of the last write to this entry (not bumped by `get()`),
    /// used by `CodeStoreWriter` to coalesce superseded writes without racing against reads.
    write_seq: u64,
}

impl Store {
    fn put_shared(
        &mut self,
        site: CodeKey,
        code: GenericSharedMemory,
    ) -> Option<(GenericSharedMemory, u64)> {
        if code.is_empty() || code.len() > MOST_FOR_A_SITE || self.distrusted.contains(&site) {
            return None;
        }
        // Sanderling: refuse to let a small auxiliary process (e.g. a subdomain iframe/popup or a
        // process that never hydrated `Given`) overwrite a much larger warm site cache blob.
        if let Some(existing) = self.sites.get(&site)
            && !existing.code.is_empty()
            && code.len().saturating_mul(2) < existing.code.len()
        {
            return None;
        }
        self.clock += 1;
        let seq = self.clock;
        let stored = Stored {
            code: code.clone(),
            last: seq,
            write_seq: seq,
        };
        self.sites.insert(site, stored);
        while self.size() > MOST_IN_MEMORY {
            let oldest = self.sites.iter().min_by_key(|(_, stored)| stored.last);
            let Some(site) = oldest.map(|(site, _)| site.clone()) else {
                break;
            };
            self.sites.remove(&site);
        }
        Some((code, seq))
    }

    #[cfg(test)]
    fn put(&mut self, site: CodeKey, code: &[u8]) -> Option<GenericSharedMemory> {
        if code.is_empty() || code.len() > MOST_FOR_A_SITE || self.distrusted.contains(&site) {
            return None;
        }
        self.put_shared(site, GenericSharedMemory::from_bytes(code))
            .map(|(stored, _)| stored)
    }

    fn size(&self) -> usize {
        self.sites.values().map(|stored| stored.code.len()).sum()
    }

    fn get(&mut self, site: &CodeKey) -> Option<GenericSharedMemory> {
        self.clock += 1;
        let stored = self.sites.get_mut(site)?;
        stored.last = self.clock;
        Some(stored.code.clone())
    }

    fn distrust(&mut self, site: CodeKey) {
        self.sites.remove(&site);
        self.distrusted.insert(site);
    }
}

/// Sanderling: fast pure-Rust 128-bit 4-lane word-wise payload checksum (~10+ GB/s even under
/// `opt-level = "s"`). Replaces slow scalar SHA-256 over 16-32 MiB payloads on disk load/save;
/// `j8cranelift::kept` still verifies cryptographic build and per-function bytecode SHA-256.
fn fast_checksum128(data: &[u8]) -> [u8; 16] {
    const P1: u64 = 0x9e37_79b1_85eb_ca87;
    const P2: u64 = 0xc2b2_ae3d_27d4_eb4f;
    const P3: u64 = 0x1656_67b1_9e37_79f9;
    const P4: u64 = 0x85eb_ca77_c2b2_ae63;
    const P5: u64 = 0x27d4_eb2f_1656_67c5;

    #[inline(always)]
    fn mix64(mut x: u64) -> u64 {
        x ^= x >> 30;
        x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x ^= x >> 27;
        x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    let len = data.len() as u64;
    let mut s0: u64 = P1 ^ len;
    let mut s1: u64 = P2.wrapping_add(len.wrapping_mul(P5));
    let mut s2: u64 = P3 ^ len.rotate_left(17);
    let mut s3: u64 = P4.wrapping_sub(len.rotate_right(13));

    let (blocks, rem) = data.as_chunks::<32>();
    for block in blocks {
        let w0 = u64::from_le_bytes([
            block[0], block[1], block[2], block[3], block[4], block[5], block[6], block[7],
        ]);
        let w1 = u64::from_le_bytes([
            block[8], block[9], block[10], block[11], block[12], block[13], block[14], block[15],
        ]);
        let w2 = u64::from_le_bytes([
            block[16], block[17], block[18], block[19], block[20], block[21], block[22], block[23],
        ]);
        let w3 = u64::from_le_bytes([
            block[24], block[25], block[26], block[27], block[28], block[29], block[30], block[31],
        ]);
        s0 = (s0 ^ w0).wrapping_mul(P1).rotate_left(27);
        s1 = (s1 ^ w1).wrapping_mul(P2).rotate_left(31);
        s2 = (s2 ^ w2).wrapping_mul(P3).rotate_left(29);
        s3 = (s3 ^ w3).wrapping_mul(P4).rotate_left(23);
    }

    let (words, tail) = rem.as_chunks::<8>();
    for (i, w) in words.iter().enumerate() {
        let v = u64::from_le_bytes(*w);
        match i {
            0 => s0 = (s0 ^ v).wrapping_mul(P1).rotate_left(27),
            1 => s1 = (s1 ^ v).wrapping_mul(P2).rotate_left(31),
            _ => s2 = (s2 ^ v).wrapping_mul(P3).rotate_left(29),
        }
    }
    if !tail.is_empty() {
        let mut buf = [0u8; 8];
        buf[..tail.len()].copy_from_slice(tail);
        let v = u64::from_le_bytes(buf) ^ ((tail.len() as u64) << 56);
        s3 = (s3 ^ v).wrapping_mul(P4).rotate_left(23);
    }

    let lo = mix64(s0 ^ s2.rotate_left(19) ^ s1.wrapping_mul(P5) ^ len);
    let hi = mix64(s1 ^ s3.rotate_left(23) ^ s2.wrapping_mul(P1) ^ len.wrapping_mul(P3));
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&lo.to_le_bytes());
    out[8..].copy_from_slice(&hi.to_le_bytes());
    out
}

/// Sanderling: pure-Rust FIPS 180-4 SHA-256 used for file checksums, build-fingerprint hashing,
/// and collision-free, traversal-proof cache filenames without adding crate dependencies.
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let compress = |state: &mut [u32; 8], block: &[u8; 64]| {
        let mut w = [0u32; 64];
        for (i, chunk) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let vals = [a, b, c, d, e, f, g, h];
        for (s, v) in state.iter_mut().zip(vals) {
            *s = s.wrapping_add(v);
        }
    };

    let (chunks, rem) = data.as_chunks::<64>();
    for block in chunks {
        compress(&mut state, block);
    }

    let mut tail = [0u8; 128];
    let rem_len = rem.len();
    tail[..rem_len].copy_from_slice(rem);
    tail[rem_len] = 0x80;
    let total_len = if rem_len < 56 { 64 } else { 128 };
    let bit_len = (data.len() as u64).wrapping_mul(8);
    tail[total_len - 8..total_len].copy_from_slice(&bit_len.to_be_bytes());
    let (tail_blocks, _) = tail[..total_len].as_chunks::<64>();
    for block in tail_blocks {
        compress(&mut state, block);
    }

    let mut out = [0u8; 32];
    for (chunk, word) in out.chunks_exact_mut(4).zip(state) {
        chunk.copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hex_encode(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Sanderling: hashes the key into a fixed 64-char hex filename under `sites/` or `ext/` so path
/// traversal and OS-invalid characters are impossible.
fn disk_path(folder: &Path, key: &CodeKey) -> PathBuf {
    let (subdir, raw) = match key {
        CodeKey::Site(host) => (SITES_SUBDIR, format!("site:{host}")),
        CodeKey::Extension(id) => (EXT_SUBDIR, format!("ext:{id}")),
    };
    let hash = hex_encode(&sha256(raw.as_bytes()));
    folder.join(subdir).join(format!("{hash}.bin"))
}

/// Sanderling: binds persisted files to this exact executable build (version, target arch/OS, and
/// binary length + mtime) in addition to `j8cranelift::kept`'s internal `build()` fingerprint.
fn build_key() -> Option<[u8; 32]> {
    static KEY: LazyLock<Option<[u8; 32]>> = LazyLock::new(|| {
        let exe = std::env::current_exe().ok()?;
        let meta = fs::metadata(&exe).ok()?;
        let modified = meta
            .modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_nanos();
        let mut buf = Vec::with_capacity(128);
        buf.extend_from_slice(b"SNDCODE1-BUILD\0");
        buf.extend_from_slice(env!("CARGO_PKG_VERSION").as_bytes());
        buf.push(0);
        buf.extend_from_slice(std::env::consts::ARCH.as_bytes());
        buf.push(0);
        buf.extend_from_slice(std::env::consts::OS.as_bytes());
        buf.push(0);
        buf.extend_from_slice(&meta.len().to_le_bytes());
        buf.extend_from_slice(&modified.to_le_bytes());
        if let Some(content) = std::env::var_os("SANDERLING_CONTENT_PROGRAM")
            && let Ok(cmeta) = fs::metadata(&content)
            && let Ok(cmod) = cmeta.modified()
            && let Ok(dur) = cmod.duration_since(UNIX_EPOCH)
        {
            buf.extend_from_slice(&cmeta.len().to_le_bytes());
            buf.extend_from_slice(&dur.as_nanos().to_le_bytes());
        }
        Some(sha256(&buf))
    });
    *KEY
}

fn encode_header(build: &[u8; 32], code: &[u8]) -> Option<[u8; HEADER_LEN]> {
    if code.is_empty() || code.len() > MOST_FOR_A_SITE {
        return None;
    }
    let payload_len = u32::try_from(code.len()).ok()?;
    let checksum = fast_checksum128(code);
    let mut header = [0u8; HEADER_LEN];
    header[0..8].copy_from_slice(&FILE_MAGIC);
    header[8..40].copy_from_slice(build);
    header[40..56].copy_from_slice(&checksum);
    header[56..60].copy_from_slice(&payload_len.to_le_bytes());
    Some(header)
}

enum ReadResult {
    Missing,
    Invalid,
    Valid(GenericSharedMemory),
}

/// Sanderling: reads header, validates magic/build/length, streams payload directly into
/// `GenericSharedMemory` with zero intermediate `Vec<u8>`, and verifies `fast_checksum128`.
fn read_disk_file(expected_build: &[u8; 32], path: &Path) -> ReadResult {
    let Ok(mut file) = fs::File::open(path) else {
        return ReadResult::Missing;
    };
    let Ok(meta) = file.metadata() else {
        return ReadResult::Invalid;
    };
    let mut header = [0u8; HEADER_LEN];
    if file.read_exact(&mut header).is_err() {
        return ReadResult::Invalid;
    }
    if header[0..8] != FILE_MAGIC || header[8..40] != *expected_build {
        return ReadResult::Invalid;
    }
    let Ok(len_bytes) = <[u8; 4]>::try_from(&header[56..60]) else {
        return ReadResult::Invalid;
    };
    let payload_len = u32::from_le_bytes(len_bytes) as usize;
    if payload_len == 0
        || payload_len > MOST_FOR_A_SITE
        || meta.len() != (HEADER_LEN + payload_len) as u64
    {
        return ReadResult::Invalid;
    }
    let mut read_ok = false;
    let shmem = GenericSharedMemory::filled(payload_len, |buf| {
        read_ok = file.read_exact(buf).is_ok();
    });
    if !read_ok {
        return ReadResult::Invalid;
    }
    if fast_checksum128(&shmem) != header[40..56] {
        return ReadResult::Invalid;
    }
    ReadResult::Valid(shmem)
}

fn write_atomic_parts(path: &Path, header: &[u8], payload: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("code");
    let tmp = path.with_file_name(format!("{file_name}.tmp.{pid}.{seq}"));
    let write_res = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(header)?;
        file.write_all(payload)?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Sanderling: age threshold before removing orphaned `*.tmp.*` files whose PID suffix cannot be parsed.
const STALE_TMP_AGE: Duration = Duration::from_secs(60);

/// Sanderling: returns whether `file_name` is a leftover atomic-write temp file (`*.tmp.*`)
/// from a different PID (or older than `STALE_TMP_AGE` if its PID suffix is unparseable).
fn is_stale_tmp_file(file_name: &str, meta: &fs::Metadata) -> bool {
    let Some((_, suffix)) = file_name.rsplit_once(".tmp.") else {
        return false;
    };
    let pid_str = suffix.split('.').next().unwrap_or("");
    match pid_str.parse::<u32>() {
        Ok(pid) => pid != std::process::id(),
        Err(_) => meta
            .modified()
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .is_some_and(|age| age >= STALE_TMP_AGE),
    }
}

/// Sanderling: removes orphaned `*.tmp.*` files under `sites/` and `ext/`.
fn clean_stale_tmp_files(folder: &Path) {
    for subdir in [SITES_SUBDIR, EXT_SUBDIR] {
        let Ok(dir) = fs::read_dir(folder.join(subdir)) else {
            continue;
        };
        for entry in dir.flatten() {
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !file_name.contains(".tmp.") {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_file() && is_stale_tmp_file(file_name, &meta) {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

fn evict_disk_lru(folder: &Path, max_bytes: u64, keep: &Path) {
    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total: u64 = 0;
    for subdir in [SITES_SUBDIR, EXT_SUBDIR] {
        let Ok(dir) = fs::read_dir(folder.join(subdir)) else {
            continue;
        };
        for entry in dir.flatten() {
            let path = entry.path();
            let file_name = path.file_name().and_then(|n| n.to_str());
            let is_tmp = file_name.is_some_and(|name| name.contains(".tmp."));
            let is_bin = path.extension().and_then(|e| e.to_str()) == Some("bin");
            if !is_tmp && !is_bin {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            if is_tmp {
                if file_name.is_some_and(|name| is_stale_tmp_file(name, &meta)) {
                    let _ = fs::remove_file(&path);
                }
                continue;
            }
            let len = meta.len();
            let modified = meta.modified().unwrap_or(UNIX_EPOCH);
            total = total.saturating_add(len);
            entries.push((path, len, modified));
        }
    }
    if total <= max_bytes {
        return;
    }
    entries.sort_by_key(|(_, _, modified)| *modified);
    for (path, len, _) in entries {
        if total <= max_bytes {
            break;
        }
        if path == keep {
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

/// Sanderling: enables persistent on-disk caching under `<folder>/{sites,ext}/` unless stored
/// machine code has been turned off, and schedules startup cleanup of orphaned `*.tmp.*` files.
pub fn set_code_store_folder(folder: PathBuf) {
    if !IS_ON.load(Ordering::Relaxed) {
        return;
    }
    STORE.lock().folder = Some(folder.clone());
    if let Some(tx) = writer() {
        let _ = tx.try_send(DiskOp::CleanStaleTmp(folder));
    } else {
        clean_stale_tmp_files(&folder);
    }
}

/// Sanderling: waits until all queued asynchronous disk writes and deletes have finished.
pub fn flush_code_store() {
    if let Some(Some(tx)) = WRITER.get() {
        let (done_tx, done_rx) = crossbeam_channel::bounded(1);
        if tx.send(DiskOp::Flush(done_tx)).is_ok() {
            let _ = done_rx.recv();
        }
    }
}

/// Sanderling: stores shared-memory machine code into RAM immediately without copying large
/// payloads on `browser/router-proxy`, then snapshots + checksums + writes on `CodeStoreWriter`.
pub(crate) fn put_shared(site: CodeKey, code: GenericSharedMemory) {
    if !IS_ON.load(Ordering::Relaxed) || code.is_empty() || code.len() > MOST_FOR_A_SITE {
        return;
    }
    let needs_snapshot = code.len() > INLINE_COPY_THRESHOLD;
    let initial = if needs_snapshot {
        code
    } else {
        GenericSharedMemory::from_bytes(&code)
    };
    let (stored, seq, folder, generation) = {
        let mut store = STORE.lock();
        let Some((stored, seq)) = store.put_shared(site.clone(), initial) else {
            return;
        };
        (stored, seq, store.folder.clone(), store.generation)
    };
    if (folder.is_some() || needs_snapshot)
        && let Some(tx) = writer()
    {
        let path = folder.as_ref().map(|f| disk_path(f, &site));
        let _ = tx.try_send(DiskOp::Write {
            site,
            folder,
            path,
            code: stored,
            generation,
            seq,
            needs_snapshot,
        });
    }
}

/// Sanderling: queues a non-blocking background disk load into RAM `GenericSharedMemory` for
/// `site` if it is not already cached, distrusted, or disabled. Never increments `GIVEN`.
pub(crate) fn prefetch(site: CodeKey) {
    if !IS_ON.load(Ordering::Relaxed) {
        return;
    }
    {
        let store = STORE.lock();
        if store.distrusted.contains(&site)
            || store.sites.contains_key(&site)
            || store.folder.is_none()
        {
            return;
        }
    }
    if let Some(tx) = reader() {
        let _ = tx.try_send(ReadOp::Prefetch(site));
    }
}

/// Sanderling: answers `GetMachineCode` immediately (< 10 µs) when already in RAM or disabled;
/// offloads any disk read and checksum verification onto `CodeStoreReader` so `router-proxy`
/// never blocks.
pub(crate) fn get_async(
    site: CodeKey,
    reply: GenericSender<Option<GenericSharedMemory>>,
    on_given: impl FnOnce() + Send + 'static,
) {
    if !IS_ON.load(Ordering::Relaxed) {
        let _ = reply.send(None);
        return;
    }
    let needs_disk = {
        let mut store = STORE.lock();
        if store.distrusted.contains(&site) {
            drop(store);
            let _ = reply.send(None);
            return;
        }
        if let Some(code) = store.get(&site) {
            drop(store);
            on_given();
            GIVEN.fetch_add(1, Ordering::Relaxed);
            let _ = reply.send(Some(code));
            return;
        }
        store.folder.is_some()
    };
    if !needs_disk {
        let _ = reply.send(None);
        return;
    }
    if let Some(tx) = reader() {
        match tx.try_send(ReadOp::Get {
            site,
            reply,
            on_given: Box::new(on_given),
        }) {
            Ok(()) => return,
            Err(err) => {
                if let ReadOp::Get {
                    site,
                    reply,
                    on_given,
                } = err.into_inner()
                {
                    finish_get(&site, reply, on_given);
                }
                return;
            },
        }
    }
    finish_get(&site, reply, Box::new(on_given));
}

fn load_from_disk_into_store(site: &CodeKey) -> Option<GenericSharedMemory> {
    if !IS_ON.load(Ordering::Relaxed) {
        return None;
    }
    let (folder, generation) = {
        let mut store = STORE.lock();
        if store.distrusted.contains(site) {
            return None;
        }
        if let Some(code) = store.get(site) {
            return Some(code);
        }
        (store.folder.clone()?, store.generation)
    };
    let path = disk_path(&folder, site);
    let build = build_key()?;
    let shmem = match read_disk_file(&build, &path) {
        ReadResult::Valid(shmem) => shmem,
        ReadResult::Invalid => {
            delete_disk_file(path);
            return None;
        },
        ReadResult::Missing => return None,
    };
    let mut store = STORE.lock();
    if !IS_ON.load(Ordering::Relaxed)
        || store.generation != generation
        || store.distrusted.contains(site)
    {
        return None;
    }
    if let Some(existing) = store.get(site) {
        return Some(existing);
    }
    let (code, _) = store.put_shared(site.clone(), shmem)?;
    Some(code)
}

#[cfg(test)]
pub(crate) fn get(site: &CodeKey) -> Option<GenericSharedMemory> {
    let code = load_from_disk_into_store(site)?;
    GIVEN.fetch_add(1, Ordering::Relaxed);
    Some(code)
}

/// How many processes got code. For tests.
pub fn processes_with_stored_machine_code() -> usize {
    GIVEN.load(Ordering::Relaxed)
}

/// To be called when a process of this site or extension that got stored code has crashed.
pub(crate) fn distrust(site: CodeKey) {
    let folder = {
        let mut store = STORE.lock();
        store.distrust(site.clone());
        store.folder.clone()
    };
    if let Some(folder) = folder {
        delete_disk_file(disk_path(&folder, &site));
    }
}

/// Forgets the code of all web sites: it says which ones were visited.
/// Sanderling: removes web-site entries from RAM and `<folder>/sites/` on disk while keeping
/// installed extension code under `<folder>/ext/`.
pub fn forget_machine_code() {
    let folder = {
        let mut store = STORE.lock();
        store.generation = store.generation.wrapping_add(1);
        store
            .sites
            .retain(|key, _| matches!(key, CodeKey::Extension(_)));
        store.folder.clone()
    };
    if let Some(folder) = folder {
        if let Some(Some(tx)) = WRITER.get() {
            let (done_tx, done_rx) = crossbeam_channel::bounded(1);
            if tx
                .send(DiskOp::ClearSites {
                    folder,
                    done: done_tx,
                })
                .is_ok()
            {
                let _ = done_rx.recv();
            }
        } else {
            let _ = fs::remove_dir_all(folder.join(SITES_SUBDIR));
        }
    }
}

/// No process gets any code from another one any more.
pub fn turn_off_stored_machine_code() {
    IS_ON.store(false, Ordering::Relaxed);
    {
        let mut store = STORE.lock();
        store.generation = store.generation.wrapping_add(1);
        store.sites.clear();
    }
    forget_machine_code();
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn site(name: &str) -> CodeKey {
        CodeKey::Site(Host::Domain(name.to_owned()))
    }

    #[test]
    fn a_site_has_what_was_put_there_last() {
        let mut store = Store::default();
        store.put(site("a.com"), &[1]);
        store.put(site("a.com"), &[2, 3]);
        store.put(site("b.com"), &[4]);
        store.put(site("b.com"), &[]);
        assert_eq!(&*store.get(&site("a.com")).unwrap(), [2, 3]);
        assert_eq!(&*store.get(&site("b.com")).unwrap(), [4]);
        assert!(store.get(&site("c.com")).is_none());
    }

    #[test]
    fn there_is_room_for_the_sites_that_were_used_last() {
        let mut store = Store::default();
        let large = vec![7; MOST_FOR_A_SITE];
        let sites: Vec<_> = (0..=MOST_IN_MEMORY / MOST_FOR_A_SITE)
            .map(|n| site(&format!("{n}.com")))
            .collect();
        for each in &sites {
            store.put(each.clone(), &large);
            assert!(store.get(&sites[0]).is_some());
        }
        assert!(store.get(&sites[1]).is_none());
        assert!(sites[2..].iter().all(|each| store.get(each).is_some()));
        store.put(site("too-large.com"), &vec![7; MOST_FOR_A_SITE + 1]);
        assert!(store.get(&site("too-large.com")).is_none());
    }

    #[test]
    fn nothing_is_kept_for_a_site_whose_process_crashed() {
        let mut store = Store::default();
        store.put(site("a.com"), &[1]);
        store.distrust(site("a.com"));
        store.put(site("a.com"), &[1]);
        assert!(store.get(&site("a.com")).is_none());
    }

    #[test]
    fn small_blob_does_not_overwrite_much_larger_warm_blob() {
        let mut store = Store::default();
        let warm = vec![1u8; 1000];
        let tiny = vec![2u8; 100];
        let similar = vec![3u8; 600];
        assert!(store.put(site("mail.google.com"), &warm).is_some());
        // Much smaller auxiliary blob (< half existing) is refused.
        assert!(store.put(site("mail.google.com"), &tiny).is_none());
        assert_eq!(store.get(&site("mail.google.com")).unwrap().len(), 1000);
        // Normal reload blob (>= half existing) replaces cleanly.
        assert!(store.put(site("mail.google.com"), &similar).is_some());
        assert_eq!(store.get(&site("mail.google.com")).unwrap().len(), 600);
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            hex_encode(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex_encode(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex_encode(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn fast_checksum128_detects_modifications() {
        assert_eq!(fast_checksum128(b""), fast_checksum128(b""));
        assert_ne!(fast_checksum128(b""), fast_checksum128(b"\0"));
        let mut payload: Vec<u8> = (0..1027).map(|i| (i * 37 % 251) as u8).collect();
        let baseline = fast_checksum128(&payload);
        for pos in [0, 7, 15, 23, 31, 32, 511, 1024, 1026] {
            payload[pos] ^= 0x01;
            assert_ne!(fast_checksum128(&payload), baseline, "flip at {pos}");
            payload[pos] ^= 0x01;
        }
        assert_eq!(fast_checksum128(&payload), baseline);
    }

    #[test]
    fn disk_file_roundtrip_and_integrity_checks() {
        let dir = std::env::temp_dir().join(format!(
            "sanderling-code-store-roundtrip-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("sample.bin");
        let build = sha256(b"build-v1");
        let other_build = sha256(b"build-v2");
        let payload = b"compiled-machine-code-bytes-longer-than-32-bytes-for-4-lane-check";
        let header = encode_header(&build, payload).unwrap();
        write_atomic_parts(&path, &header, payload).unwrap();

        let got = match read_disk_file(&build, &path) {
            ReadResult::Valid(got) => Some(got),
            ReadResult::Missing | ReadResult::Invalid => None,
        };
        assert_eq!(&*got.unwrap(), payload);
        // Different build key must be rejected.
        assert!(matches!(read_disk_file(&other_build, &path), ReadResult::Invalid));

        let encoded = fs::read(&path).unwrap();
        // Corrupt magic must be rejected.
        let mut bad_magic = encoded.clone();
        bad_magic[0] ^= 0xff;
        fs::write(&path, &bad_magic).unwrap();
        assert!(matches!(read_disk_file(&build, &path), ReadResult::Invalid));

        // Corrupt payload byte must fail 128-bit checksum.
        let mut bad_payload = encoded.clone();
        *bad_payload.last_mut().unwrap() ^= 0x01;
        fs::write(&path, &bad_payload).unwrap();
        assert!(matches!(read_disk_file(&build, &path), ReadResult::Invalid));

        // Truncated file must be rejected.
        fs::write(&path, &encoded[..encoded.len() - 1]).unwrap();
        assert!(matches!(read_disk_file(&build, &path), ReadResult::Invalid));

        // Missing file must return Missing.
        let _ = fs::remove_dir_all(&dir);
        assert!(matches!(read_disk_file(&build, &path), ReadResult::Missing));
    }

    #[test]
    fn disk_paths_are_separated_and_traversal_proof() {
        let base = Path::new("code");
        let web = disk_path(base, &site("mail.google.com"));
        let ext = disk_path(base, &CodeKey::Extension("../../etc/passwd".to_owned()));
        assert_eq!(web.parent().unwrap(), base.join(SITES_SUBDIR));
        assert_eq!(ext.parent().unwrap(), base.join(EXT_SUBDIR));
        assert_eq!(web.file_name().unwrap().len(), 68);
        assert_eq!(ext.file_name().unwrap().len(), 68);
    }

    #[test]
    fn disk_atomic_write_and_lru_eviction() {
        let dir = std::env::temp_dir().join(format!(
            "sanderling-code-store-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let build = sha256(b"test-build");
        let a = disk_path(&dir, &site("a.test"));
        let b = disk_path(&dir, &CodeKey::Extension("ext1".to_owned()));
        let payload = [42u8; 512];
        let header = encode_header(&build, &payload).unwrap();
        write_atomic_parts(&a, &header, &payload).unwrap();
        // Ensure distinct mtime order when possible.
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_atomic_parts(&b, &header, &payload).unwrap();
        assert!(a.is_file() && b.is_file());
        // Cap below 2 files so oldest (`a`) is evicted while newly written (`b`) stays.
        evict_disk_lru(&dir, (header.len() + payload.len()) as u64, &b);
        assert!(!a.exists());
        assert!(b.is_file());
        let _ = fs::remove_dir_all(&dir);
    }
}
