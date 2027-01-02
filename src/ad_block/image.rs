//! Optional index built when packaging the browser. The text lists remain authoritative.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use sha2::{Digest, Sha256};

use super::filters::Filters;

const FILE: &str = "compiled-v1.bin";
const MAGIC: &[u8; 8] = b"SLRULE1\0";
const HEADER: usize = MAGIC.len() + 32 * 2;
const MAX_BYTES: usize = 16 << 20;

fn inputs(texts: &[&str]) -> [u8; 32] {
    let mut hash = Sha256::new();
    // This mark includes the compiler options, target, parser, own.txt and dependency lock.
    hash.update(env!("SANDERLING_SOURCE_MARK"));
    // The tests keep the original rule IDs in the index as well.
    hash.update([u8::from(cfg!(test))]);
    for text in texts {
        hash.update((text.len() as u64).to_le_bytes());
        hash.update(text.as_bytes());
    }
    hash.finalize().into()
}

pub(super) fn write(folder: &Path, texts: &[&str]) -> io::Result<()> {
    let payload = Filters::pack(texts).ok_or_else(|| io::Error::other("could not encode filters"))?;
    if payload.len() > MAX_BYTES - HEADER {
        return Err(io::Error::other("bundled filter index too large"));
    }
    let mut file = Vec::with_capacity(HEADER + payload.len());
    file.extend_from_slice(MAGIC);
    file.extend_from_slice(&inputs(texts));
    file.extend_from_slice(&Sha256::digest(&payload));
    file.extend_from_slice(&payload);
    crate::whole_file::write(&folder.join(FILE), &file)
}

pub(super) fn read(folder: &Path, texts: &[&str]) -> Option<Filters> {
    let mut file = File::open(folder.join(FILE)).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || !(HEADER as u64..=MAX_BYTES as u64).contains(&metadata.len()) {
        return None;
    }
    let mut header = [0; HEADER];
    file.read_exact(&mut header).ok()?;
    if header[..8] != *MAGIC || header[8..40] != inputs(texts) {
        return None;
    }
    // The opened file can still change size. Never reserve from an unchecked length.
    let expected = metadata.len() as usize - HEADER;
    let mut payload = Vec::with_capacity(expected);
    file.take(expected as u64 + 1).read_to_end(&mut payload).ok()?;
    if payload.len() != expected || header[40..] != Sha256::digest(&payload)[..] {
        return None;
    }
    Filters::unpack(&payload)
}
