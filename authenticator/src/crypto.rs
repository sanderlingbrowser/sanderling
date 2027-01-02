//! The few operations that the protocols are made of.

use aes::Aes256;
use aes::cipher::{Block, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit as _};
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use p256::elliptic_curve::sec1::ToSec1Point;
use p256::{PublicKey, SecretKey};
use sha2::{Digest, Sha256};

pub type Key = [u8; 32];

pub fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    // Without this nothing would be safe, and no system that runs a browser lacks it.
    getrandom::fill(&mut bytes).expect("the system has no random numbers");
    bytes
}

pub fn sha256(parts: &[&[u8]]) -> Key {
    let mut hash = Sha256::new();
    parts.iter().for_each(|part| hash.update(part));
    hash.finalize().into()
}

pub fn hmac(key: &[u8], message: &[u8]) -> Key {
    let mut mac = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(key).expect("takes any length");
    mac.update(message);
    mac.finalize().into_bytes().into()
}

/// Whether they are the same, in a time that does not say where they differ.
pub fn is_same(one: &[u8], other: &[u8]) -> bool {
    one.len() == other.len()
        && one
            .iter()
            .zip(other)
            .fold(0, |all, (one, other)| all | (one ^ other))
            == 0
}

pub fn hkdf<const N: usize>(salt: &[u8], secret: &[u8], info: &[u8]) -> [u8; N] {
    let mut out = [0; N];
    Hkdf::<Sha256>::new(Some(salt), secret)
        .expand(info, &mut out)
        .expect("it is short");
    out
}

pub fn new_key() -> SecretKey {
    loop {
        // Almost every number is one.
        if let Ok(key) = SecretKey::from_slice(&random::<32>()) {
            return key;
        }
    }
}

/// `x` of the point that both sides can find.
pub fn agree(own: &SecretKey, other: &PublicKey) -> Key {
    let shared = p256::ecdh::diffie_hellman(own.to_nonzero_scalar(), other.as_affine());
    (*shared.raw_secret_bytes()).into()
}

pub fn point(key: &PublicKey, is_short: bool) -> Vec<u8> {
    key.as_affine().to_sec1_point(is_short).as_bytes().to_vec()
}

/// AES-256 in CBC mode. `bytes` has to be a number of whole blocks.
pub fn encrypt_blocks(key: &Key, start: [u8; 16], bytes: &[u8]) -> Vec<u8> {
    let cipher = Aes256::new(key.into());
    let mut last = start;
    let mut out = Vec::with_capacity(bytes.len());
    for block in bytes.as_chunks::<16>().0 {
        let mixed: [u8; 16] = std::array::from_fn(|at| block[at] ^ last[at]);
        let mut block = Block::<Aes256>::from(mixed);
        cipher.encrypt_block(&mut block);
        last = block.into();
        out.extend(last);
    }
    out
}

pub fn decrypt_blocks(key: &Key, start: [u8; 16], bytes: &[u8]) -> Vec<u8> {
    let cipher = Aes256::new(key.into());
    let mut last = start;
    let mut out = Vec::with_capacity(bytes.len());
    for sealed in bytes.as_chunks::<16>().0 {
        let mut block = Block::<Aes256>::from(*sealed);
        cipher.decrypt_block(&mut block);
        out.extend(block.iter().zip(last).map(|(byte, other)| byte ^ other));
        last = *sealed;
    }
    out
}

pub fn seal(key: &Key, nonce: [u8; 12], bytes: &[u8], beside: &[u8]) -> Vec<u8> {
    let payload = Payload {
        msg: bytes,
        aad: beside,
    };
    Aes256Gcm::new(key.into())
        .encrypt(&Nonce::from(nonce), payload)
        .expect("it is not that long")
}

pub fn open(key: &Key, nonce: [u8; 12], bytes: &[u8], beside: &[u8]) -> Option<Vec<u8>> {
    let payload = Payload {
        msg: bytes,
        aad: beside,
    };
    Aes256Gcm::new(key.into())
        .decrypt(&Nonce::from(nonce), payload)
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks() {
        // From NIST SP 800-38A, F.2.5.
        let key: Key = [
            0x60, 0x3D, 0xEB, 0x10, 0x15, 0xCA, 0x71, 0xBE, 0x2B, 0x73, 0xAE, 0xF0, 0x85, 0x7D,
            0x77, 0x81, 0x1F, 0x35, 0x2C, 0x07, 0x3B, 0x61, 0x08, 0xD7, 0x2D, 0x98, 0x10, 0xA3,
            0x09, 0x14, 0xDF, 0xF4,
        ];
        let start = std::array::from_fn(|at| at as u8);
        let plain = [
            0x6B, 0xC1, 0xBE, 0xE2, 0x2E, 0x40, 0x9F, 0x96, 0xE9, 0x3D, 0x7E, 0x11, 0x73, 0x93,
            0x17, 0x2A, 0xAE, 0x2D, 0x8A, 0x57, 0x1E, 0x03, 0xAC, 0x9C, 0x9E, 0xB7, 0x6F, 0xAC,
            0x45, 0xAF, 0x8E, 0x51,
        ];
        let sealed = encrypt_blocks(&key, start, &plain);
        assert_eq!(sealed[..4], [0xF5, 0x8C, 0x4C, 0x04]);
        assert_eq!(sealed[16..20], [0x9C, 0xFC, 0x4E, 0x96]);
        assert_eq!(decrypt_blocks(&key, start, &sealed), plain);
    }

    #[test]
    fn both_sides_agree() {
        let (one, other) = (new_key(), new_key());
        assert_eq!(
            agree(&one, &other.public_key()),
            agree(&other, &one.public_key())
        );
        assert_eq!(point(&one.public_key(), false).len(), 65);
        assert_eq!(point(&one.public_key(), true).len(), 33);
        assert!(is_same(b"ab", b"ab") && !is_same(b"ab", b"ac") && !is_same(b"ab", b"a"));
    }
}
