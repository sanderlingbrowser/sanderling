//! Files that are read and written in the middle, such as databases.
//!
//! They are encrypted as disks are, with AES-256 in XTS mode: a file stays as long as it is, apart
//! from a page in front, and what a power cut can do to it is no worse than without encryption. A
//! checksum for each page, as `aes_gcm` has, would need a place of its own. Then page and checksum
//! can reach the disk one without the other, and the page would be lost. So nobody can read such a
//! file without the key, but a change to it shows only as nonsense in 16 bytes.

use std::io;

use aes::Aes256;
use aes::cipher::{Array, Block, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};

use crate::keys::Keys;
use crate::{Failure, ID, MAGIC, keys};

/// How much there is in front of the content. A whole page, so that the pages of a database are
/// those of the disk.
pub const HEAD: usize = 4096;
const SALT: usize = 32;
const CHECK: usize = 32;

const BLOCK: usize = 16;
/// Each has a number, which goes into the encryption.
const UNIT: usize = 4096;

/// Encrypts and decrypts the content of one file.
pub struct Pages {
    content: Aes256,
    tweaks: Aes256,
}

impl std::fmt::Debug for Pages {
    fn fmt(&self, to: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        to.write_str("Pages")
    }
}

impl Pages {
    /// For a new file, with what goes in front.
    pub fn new() -> io::Result<(Self, Vec<u8>)> {
        Self::new_with(&keys()?)
    }

    /// For a file that is there, by its first `HEAD` bytes.
    pub fn of(head: &[u8]) -> Result<Self, Failure> {
        Self::of_with(&keys()?, head)
    }

    fn new_with(keys: &Keys) -> io::Result<(Self, Vec<u8>)> {
        let mut salt = [0; SALT];
        getrandom::fill(&mut salt).map_err(|error| io::Error::other(error.to_string()))?;
        let mut head = [MAGIC.as_slice(), &keys.id, &salt].concat();
        head.extend(keys.derive("file check", &salt));
        head.resize(HEAD, 0);
        Ok((Self::with(keys, &salt), head))
    }

    fn of_with(keys: &Keys, head: &[u8]) -> Result<Self, Failure> {
        let head = head.strip_prefix(&MAGIC).ok_or(Failure::Lost)?;
        let (id, head) = head.split_at_checked(ID).ok_or(Failure::Lost)?;
        let (salt, head) = head.split_at_checked(SALT).ok_or(Failure::Lost)?;
        let check = head.get(..CHECK).ok_or(Failure::Lost)?;
        if id != keys.id || check != keys.derive("file check", salt) {
            return Err(Failure::Lost);
        }
        Ok(Self::with(keys, salt))
    }

    fn with(keys: &Keys, salt: &[u8]) -> Self {
        Self::from_keys(
            &keys.derive("file content", salt),
            &keys.derive("file places", salt),
        )
    }

    fn from_keys(content: &[u8; 32], tweaks: &[u8; 32]) -> Self {
        Self {
            content: Aes256::new(content.into()),
            tweaks: Aes256::new(tweaks.into()),
        }
    }

    /// `place` is where `bytes` are in the content. Both have to be multiples of 16.
    pub fn encrypt(&self, place: u64, bytes: &mut [u8]) {
        self.each_unit(place, bytes, |blocks, tweaks| {
            add(blocks, tweaks);
            self.content.encrypt_blocks(blocks);
            add(blocks, tweaks);
        });
    }

    /// The same way back. Zeros stay zeros: that is what the system puts into a part of a file that
    /// was never written, and encryption yields them only once in 2^128 times.
    pub fn decrypt(&self, place: u64, bytes: &mut [u8]) {
        self.each_unit(place, bytes, |blocks, tweaks| {
            let mut empty = [0_u64; UNIT / BLOCK / 64];
            let mut has_empty = false;
            for (index, block) in blocks.iter().enumerate() {
                if u128::from_ne_bytes((*block).into()) == 0 {
                    empty[index / 64] |= 1 << (index % 64);
                    has_empty = true;
                }
            }
            add(blocks, tweaks);
            self.content.decrypt_blocks(blocks);
            add(blocks, tweaks);
            if has_empty {
                for (index, block) in blocks.iter_mut().enumerate() {
                    if empty[index / 64] >> (index % 64) & 1 == 1 {
                        *block = Block::<Aes256>::default();
                    }
                }
            }
        });
    }

    /// Calls `run` with the blocks of each unit and a number for each of them.
    fn each_unit(
        &self,
        place: u64,
        mut bytes: &mut [u8],
        mut run: impl FnMut(&mut [Block<Aes256>], &[u128]),
    ) {
        assert!(place.is_multiple_of(BLOCK as u64) && bytes.len().is_multiple_of(BLOCK));
        let mut unit = place / UNIT as u64;
        let mut skipped = (place % UNIT as u64) as usize / BLOCK;
        let mut tweaks = [0_u128; UNIT / BLOCK];
        while !bytes.is_empty() {
            let mut first = Array::from(u128::from(unit).to_le_bytes());
            self.tweaks.encrypt_block(&mut first);
            let mut tweak = u128::from_le_bytes(first.into());
            for place in &mut tweaks {
                *place = tweak;
                tweak = (tweak << 1) ^ if tweak >> 127 == 1 { 0x87 } else { 0 };
            }
            let length = (UNIT - skipped * BLOCK).min(bytes.len());
            let (now, rest) = std::mem::take(&mut bytes).split_at_mut(length);
            let (blocks, _) = Block::<Aes256>::slice_as_chunks_mut(now);
            let count = blocks.len();
            run(blocks, &tweaks[skipped..skipped + count]);
            bytes = rest;
            unit += 1;
            skipped = 0;
        }
    }
}

fn add(blocks: &mut [Block<Aes256>], tweaks: &[u128]) {
    for (block, tweak) in blocks.iter_mut().zip(tweaks) {
        let sum = u128::from_le_bytes((*block).into()) ^ tweak;
        *block = sum.to_le_bytes().into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(hex: &str) -> Vec<u8> {
        let digits: Vec<u8> = hex.bytes().filter(u8::is_ascii_hexdigit).collect();
        let pairs = digits.chunks(2);
        pairs
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    /// Vector 10 of IEEE 1619-2007: 512 bytes, unit 255.
    #[test]
    fn as_the_standard_says() {
        let content = bytes("2718281828459045235360287471352662497757247093699959574966967627");
        let tweaks = bytes("3141592653589793238462643383279502884197169399375105820974944592");
        let pages = Pages::from_keys(&content.try_into().unwrap(), &tweaks.try_into().unwrap());
        let plain: Vec<u8> = (0..512).map(|number| number as u8).collect();
        let mut text = plain.clone();
        pages.encrypt(255 * UNIT as u64, &mut text);
        assert_eq!(
            text[..32],
            bytes("1c3b3a102f770386e4836c99e370cf9bea00803f5e482357a4ae12d414a3e63b")
        );
        assert_eq!(text[496..], bytes("c4f36ffda9fcea70b9c6e693e148c151"));
        pages.decrypt(255 * UNIT as u64, &mut text);
        assert_eq!(text, plain);
    }

    #[test]
    fn in_pieces() {
        let (pages, head) = Pages::new_with(&Keys::from([7; 32])).unwrap();
        assert_eq!(head.len(), HEAD);
        let plain: Vec<u8> = (0..3 * UNIT).map(|number| (number / 7) as u8).collect();
        let mut whole = plain.clone();
        pages.encrypt(UNIT as u64, &mut whole);
        for (start, length) in [(0, 16), (16, 4096), (4080, 32), (4096, 8192), (12_272, 16)] {
            let mut part = plain[start..start + length].to_vec();
            pages.encrypt((UNIT + start) as u64, &mut part);
            assert_eq!(part, whole[start..start + length]);
            pages.decrypt((UNIT + start) as u64, &mut part);
            assert_eq!(part, plain[start..start + length]);
        }
        // The same content looks different elsewhere, and in another file.
        let mut same = vec![1; 2 * UNIT];
        pages.encrypt(0, &mut same);
        assert_ne!(same[..UNIT], same[UNIT..]);
        assert_ne!(same[..16], same[16..32]);
        let (other, _) = Pages::new_with(&Keys::from([7; 32])).unwrap();
        let mut elsewhere = vec![1; 2 * UNIT];
        other.encrypt(0, &mut elsewhere);
        assert_ne!(same, elsewhere);
    }

    #[test]
    fn what_was_never_written() {
        let (pages, _) = Pages::new_with(&Keys::from([7; 32])).unwrap();
        let mut text = vec![5; UNIT];
        pages.encrypt(0, &mut text);
        text[32..1056].fill(0);
        pages.decrypt(0, &mut text);
        assert!(text[..32].iter().all(|byte| *byte == 5));
        assert!(text[32..1056].iter().all(|byte| *byte == 0));
        assert!(text[1056..].iter().all(|byte| *byte == 5));
        // Zeros that were written do not show as such.
        let mut zeros = vec![0; UNIT];
        pages.encrypt(0, &mut zeros);
        assert!(!zeros.chunks(16).any(|block| block == [0; 16]));
        pages.decrypt(0, &mut zeros);
        assert!(zeros.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn heads() {
        let keys = Keys::from([7; 32]);
        let (_, head) = Pages::new_with(&keys).unwrap();
        assert!(Pages::of_with(&keys, &head).is_ok());
        assert_eq!(
            Pages::of_with(&Keys::from([8; 32]), &head).unwrap_err(),
            Failure::Lost
        );
        assert!(Pages::of_with(&keys, &head[..70]).is_err());
        let mut changed = head;
        changed[40] ^= 1;
        assert!(Pages::of_with(&keys, &changed).is_err());
    }
}
