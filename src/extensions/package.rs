//! Unpacks extensions from files: the packages that Chrome makes (`.crx`), which are signed, and
//! ZIP files, which are not.
//!
//! The files can come from anywhere, so nothing in them is believed: names cannot lead out of the
//! folder, and sizes are limited however much a small file unpacks to.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use flate2::Crc;
use flate2::read::DeflateDecoder;
use sanderling_crypto::FileSignature;
use sha2::{Digest, Sha256};

use super::manifest::{extension_id, letters};

pub(super) const LARGEST_FILE: u64 = 512 << 20;
/// Of everything in it.
const LARGEST_CONTENT: u64 = 2 << 30;
const MOST_FILES: usize = 50_000;

const NOT_A_PACKAGE: &str = "This file is not an extension.";
const DAMAGED: &str = "The file is damaged.";

const CRX_MAGIC: &[u8] = b"Cr24";
const CRX_SIGNED: &[u8] = b"CRX3 SignedData\0";
const MANIFEST: &str = "manifest.json";
/// The SHA-256 of the key that the Chrome Web Store signs everything with, besides the key of the
/// extension. Chrome and Brave look for the same one.
const STORE_KEY: [u8; 32] = [
    0x61, 0xf7, 0xf2, 0xa6, 0xbf, 0xcf, 0x74, 0xcd, 0x0b, 0xc1, 0xfe, 0x24, 0x97, 0xcc, 0x9b, 0x04,
    0x25, 0x4c, 0x65, 0x8f, 0x79, 0xf2, 0x14, 0x53, 0x92, 0x86, 0x7e, 0xa8, 0x36, 0x63, 0x67, 0xcf,
];

/// A package in memory, whose signature has been checked.
#[derive(Debug)]
pub struct Package {
    bytes: Vec<u8>,
    /// Where the ZIP file starts.
    start: usize,
    /// The id that belongs to the key it is signed with. None without a signature.
    pub signed_id: Option<String>,
    /// Whether the Chrome Web Store has signed it too.
    pub is_from_store: bool,
}

impl Package {
    pub fn read(path: &Path) -> Result<Self, String> {
        let could_not = |error: io::Error| format!("The file could not be read: {error}");
        let file = File::open(path).map_err(could_not)?;
        let mut bytes = Vec::new();
        let read = file.take(LARGEST_FILE + 1).read_to_end(&mut bytes);
        if read.map_err(could_not)? as u64 > LARGEST_FILE {
            return Err("The file is too large.".into());
        }
        Self::from_bytes(bytes)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, String> {
        if !bytes.starts_with(CRX_MAGIC) {
            return Ok(Self {
                bytes,
                start: 0,
                signed_id: None,
                is_from_store: false,
            });
        }
        let mut rest = Fields(&bytes[CRX_MAGIC.len()..]);
        if rest.u32()? != 3 {
            return Err("This package has an old format. Look for a newer one.".into());
        }
        let length = rest.u32()? as usize;
        let header = rest.take(length)?;
        let (id, is_from_store) = check_signatures(header, rest.0)?;
        let start = bytes.len() - rest.0.len();
        Ok(Self {
            bytes,
            start,
            signed_id: Some(id),
            is_from_store,
        })
    }

    /// Writes everything into this folder, which must be new and empty.
    pub fn unpack(&self, folder: &Path) -> Result<(), String> {
        let archive = &self.bytes[self.start..];
        let entries = entries(archive)?;
        // Many ZIP files have everything in one folder.
        let above = entries
            .iter()
            .filter_map(|entry| entry.name.strip_suffix(MANIFEST))
            .filter(|above| above.is_empty() || above.ends_with('/'))
            .min_by_key(|above| above.len())
            .ok_or("There is no manifest.json in this file, so it is not an extension.")?
            .to_owned();
        let mut room = LARGEST_CONTENT;
        let mut folders = BTreeSet::new();
        for entry in &entries {
            let Some(name) = entry.name.strip_prefix(&above) else {
                continue;
            };
            if name.is_empty() || name.ends_with('/') {
                continue;
            }
            room = room
                .checked_sub(entry.size)
                .ok_or("The extension is too large.")?;
            let path = folder.join(safe_path(name)?);
            if let Some(parent) = path.parent()
                && folders.insert(parent.to_owned())
            {
                fs::create_dir_all(parent).map_err(not_saved)?;
            }
            entry.write(archive, &path)?;
        }
        Ok(())
    }
}

fn not_saved(error: io::Error) -> String {
    format!("The extension could not be saved: {error}")
}

/// Little-endian numbers and pieces from the start of a file.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8], String> {
        let (taken, rest) = self.0.split_at_checked(length).ok_or(DAMAGED)?;
        self.0 = rest;
        Ok(taken)
    }

    fn u16(&mut self) -> Result<u16, String> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, String> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    // Protocol Buffers

    fn varint(&mut self) -> Result<u64, String> {
        let mut number = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.take(1)?[0];
            number |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(number);
            }
        }
        Err(DAMAGED.into())
    }

    /// The number of the next field that has bytes, and these. Skips other kinds.
    fn field(&mut self) -> Result<Option<(u64, &'a [u8])>, String> {
        while !self.0.is_empty() {
            let tag = self.varint()?;
            match tag & 7 {
                0 => _ = self.varint()?,
                1 => _ = self.take(8)?,
                2 => {
                    let length = usize::try_from(self.varint()?).map_err(|_| DAMAGED)?;
                    return Ok(Some((tag >> 3, self.take(length)?)));
                }
                5 => _ = self.take(4)?,
                _ => return Err(DAMAGED.into()),
            }
        }
        Ok(None)
    }
}

/// Checks all signatures in the header of a CRX file. Returns the id, which is made from one of the
/// keys, so that nobody else can make a package with it, and whether the store has signed it.
fn check_signatures(header: &[u8], archive: &[u8]) -> Result<(String, bool), String> {
    let mut proofs = Vec::new();
    let mut signed = &[][..];
    let mut fields = Fields(header);
    while let Some((number, value)) = fields.field()? {
        match number {
            2 => proofs.push((FileSignature::Rsa, value)),
            3 => proofs.push((FileSignature::Ecdsa, value)),
            10_000 => signed = value,
            _ => {}
        }
    }
    let mut id = &[][..];
    let mut fields = Fields(signed);
    while let Some((number, value)) = fields.field()? {
        if number == 1 {
            id = value;
        }
    }
    let id = letters(id);
    let length = u32::try_from(signed.len()).map_err(|_| DAMAGED)?;
    let length = length.to_le_bytes();
    let (mut has_own_key, mut has_store_key) = (false, false);
    for (kind, proof) in proofs {
        let (mut key, mut signature) = (&[][..], &[][..]);
        let mut fields = Fields(proof);
        while let Some((number, value)) = fields.field()? {
            match number {
                1 => key = value,
                2 => signature = value,
                _ => {}
            }
        }
        if !kind.is_valid(key, &[CRX_SIGNED, &length, signed, archive], signature) {
            return Err("The file is damaged, or someone has changed it.".into());
        }
        has_own_key |= extension_id(key) == id;
        has_store_key |= Sha256::digest(key)[..] == STORE_KEY;
    }
    if !has_own_key {
        return Err("The file is not signed by the extension's own maker.".into());
    }
    Ok((id, has_store_key))
}

/// A file in a ZIP file.
struct Entry {
    /// With forward slashes. One at the end stands for a folder.
    name: String,
    is_deflated: bool,
    checksum: u32,
    packed_size: usize,
    size: u64,
    /// Of its header.
    offset: usize,
}

/// The list at the end of a ZIP file.
fn entries(archive: &[u8]) -> Result<Vec<Entry>, String> {
    const END: &[u8] = b"PK\x05\x06";
    const END_LENGTH: usize = 22;
    const LONGEST_COMMENT: usize = 0xffff;

    // A comment of unknown length can follow.
    let from = archive.len().saturating_sub(END_LENGTH + LONGEST_COMMENT);
    let end = memchr::memmem::rfind(&archive[from..], END).ok_or(NOT_A_PACKAGE)?;
    let mut end = Fields(&archive[from + end + END.len()..]);
    end.take(6)?;
    let count = usize::from(end.u16()?);
    end.take(4)?;
    let offset = end.u32()? as usize;
    // Larger ones have the numbers elsewhere, and all bits set here.
    if count == 0xffff || count > MOST_FILES || offset == u32::MAX as usize {
        return Err("The extension is too large.".into());
    }

    let mut list = Fields(archive.get(offset..).ok_or(DAMAGED)?);
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        if list.take(4)? != b"PK\x01\x02" {
            return Err(DAMAGED.into());
        }
        list.take(4)?;
        let flags = list.u16()?;
        let method = list.u16()?;
        list.take(4)?;
        let checksum = list.u32()?;
        let packed_size = list.u32()? as usize;
        let size = u64::from(list.u32()?);
        let name_length = usize::from(list.u16()?);
        let more = usize::from(list.u16()?) + usize::from(list.u16()?);
        list.take(8)?;
        let offset = list.u32()? as usize;
        // Some programs on Windows write them the other way.
        let name = String::from_utf8_lossy(list.take(name_length)?).replace('\\', "/");
        list.take(more)?;
        if flags & 1 != 0 {
            return Err("The file is locked with a password.".into());
        }
        if !matches!(method, 0 | 8) {
            return Err("The file is packed in a way that Sanderling does not know.".into());
        }
        entries.push(Entry {
            name,
            is_deflated: method == 8,
            checksum,
            packed_size,
            size,
            offset,
        });
    }
    Ok(entries)
}

impl Entry {
    fn write(&self, archive: &[u8], path: &Path) -> Result<(), String> {
        let mut local = Fields(archive.get(self.offset..).ok_or(DAMAGED)?);
        if local.take(4)? != b"PK\x03\x04" {
            return Err(DAMAGED.into());
        }
        local.take(22)?;
        let more = usize::from(local.u16()?) + usize::from(local.u16()?);
        local.take(more)?;
        let packed = local.take(self.packed_size)?;
        // One byte more shows that it is longer than it says.
        let mut content: Box<dyn Read> = if self.is_deflated {
            Box::new(DeflateDecoder::new(packed).take(self.size + 1))
        } else {
            Box::new(packed.take(self.size + 1))
        };

        // Fails if there is one, also with a name that only the system takes for the same.
        let file = OpenOptions::new().write(true).create_new(true).open(path);
        let mut file = file.map_err(not_saved)?;
        let mut checksum = Crc::new();
        let mut size = 0;
        let mut buffer = vec![0; 64 << 10];
        loop {
            let length = content.read(&mut buffer).map_err(|_| DAMAGED)?;
            if length == 0 {
                break;
            }
            size += length as u64;
            checksum.update(&buffer[..length]);
            file.write_all(&buffer[..length]).map_err(not_saved)?;
        }
        if size != self.size || checksum.sum() != self.checksum {
            return Err(DAMAGED.into());
        }
        Ok(())
    }
}

/// The path below the extension's folder. Fails for names that lead elsewhere, or that mean
/// something else on one of the systems.
fn safe_path(name: &str) -> Result<PathBuf, String> {
    let is_safe = |part: &str| {
        let stem = part.split('.').next().unwrap_or_default().trim_end();
        let is_device = ["con", "prn", "aux", "nul", "conin$", "conout$"]
            .iter()
            .any(|device| stem.eq_ignore_ascii_case(device))
            || (stem.chars().count() == 4
                && stem.get(..3).is_some_and(|start| {
                    start.eq_ignore_ascii_case("com") || start.eq_ignore_ascii_case("lpt")
                })
                && stem.ends_with(char::is_numeric));
        !part.is_empty()
            && !part.ends_with(['.', ' '])
            && !part.contains(['<', '>', ':', '"', '|', '?', '*', '\\'])
            && !part.contains(char::is_control)
            && !is_device
    };
    if !name.split('/').all(is_safe) {
        let name: String = name.chars().filter(|c| !c.is_control()).take(80).collect();
        return Err(format!(
            "A file in it has a name that is not allowed: {name}"
        ));
    }
    Ok(name.split('/').collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With the names and contents of its files, not deflated.
    fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let (mut archive, mut list) = (Vec::new(), Vec::new());
        for (name, content) in files {
            let mut checksum = Crc::new();
            checksum.update(content);
            let size = (content.len() as u32).to_le_bytes();
            let mut about = vec![0; 8];
            about.extend(checksum.sum().to_le_bytes());
            about.extend(size);
            about.extend(size);
            about.extend((name.len() as u16).to_le_bytes());
            about.extend([0, 0]);
            let offset = (archive.len() as u32).to_le_bytes();
            archive.extend(b"PK\x03\x04\x14\0");
            archive.extend(&about);
            archive.extend(name.as_bytes());
            archive.extend(*content);
            list.extend(b"PK\x01\x02\x14\0\x14\0");
            list.extend(&about);
            list.extend([0; 10]);
            list.extend(offset);
            list.extend(name.as_bytes());
        }
        let count = (files.len() as u16).to_le_bytes();
        let (offset, length) = (archive.len() as u32, list.len() as u32);
        archive.extend(list);
        archive.extend(b"PK\x05\x06\0\0\0\0");
        archive.extend(count);
        archive.extend(count);
        archive.extend(length.to_le_bytes());
        archive.extend(offset.to_le_bytes());
        archive.extend([0, 0]);
        archive
    }

    fn unpack(name: &str, archive: Vec<u8>) -> Result<Vec<String>, String> {
        let folder = std::env::temp_dir().join(format!("sanderling-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir(&folder).unwrap();
        let result = Package::from_bytes(archive)?.unpack(&folder);
        let mut found = Vec::new();
        let mut folders = vec![folder.clone()];
        while let Some(next) = folders.pop() {
            for entry in fs::read_dir(next).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    let name = path.strip_prefix(&folder).unwrap();
                    found.push(name.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        fs::remove_dir_all(&folder).unwrap();
        found.sort();
        result.map(|()| found)
    }

    #[test]
    fn unpacks_zip_files() {
        let archive = zip(&[("manifest.json", b"{}"), ("a/b.js", b"1"), ("c/", b"")]);
        assert_eq!(
            unpack("plain", archive).unwrap(),
            ["a/b.js", "manifest.json"]
        );
        let archive = zip(&[
            ("tool-1.0/", b""),
            ("tool-1.0/manifest.json", b"{}"),
            ("tool-1.0/a\\b.js", b"1"),
            ("tool-1.0/lib/manifest.json", b"{}"),
            ("other.txt", b"1"),
        ]);
        assert_eq!(
            unpack("nested", archive).unwrap(),
            ["a/b.js", "lib/manifest.json", "manifest.json"]
        );
    }

    #[test]
    fn refuses_bad_files() {
        for name in [
            "../a",
            "a/../../b",
            "/a",
            "c:/a",
            "a//b",
            "./a",
            "nul",
            "a/Com1.js",
            "a.",
            "a:b",
            "a\nb",
        ] {
            let archive = zip(&[("manifest.json", b"{}"), (name, b"1")]);
            assert!(
                unpack("names", archive).unwrap_err().contains("name"),
                "{name}"
            );
        }
        let twice = zip(&[("manifest.json", b"{}"), ("manifest.json", b"1")]);
        assert!(unpack("twice", twice).is_err());
        assert!(unpack("empty", Vec::new()).is_err());
        assert!(unpack("other", zip(&[("a", b"1")])).is_err());
        let good = zip(&[("manifest.json", b"{\"a\": 1}"), ("a/b.js", b"1234")]);
        // Whatever is wrong, it must end with an error or with files in the folder.
        for index in 0..good.len() {
            let _ = unpack("cut", good[..index].to_vec());
            for change in [1, 0x80, 0xff] {
                let mut bad = good.clone();
                bad[index] ^= change;
                let _ = unpack("changed", bad);
            }
        }
    }
}
