//! A key in the user's keychain, which gives it only to this app.
//!
//! The keychain knows an app by the certificate it is signed with. Without one, every new version is
//! another app, and the system would ask for the user's password after each update. So there is no
//! key then.

use aes_gcm::Nonce;
use aes_gcm::aead::Aead;
use security_framework::os::macos::code_signing::{Flags, SecCode, SecRequirement};
use security_framework::passwords::{get_generic_password, set_generic_password};

use crate::keys::{Found, Note};
use crate::{NONCE, cipher};

const NAME: &str = "Sanderling";
/// From when it was only for them.
const ACCOUNT: &str = "Cookies";
/// What the keychain answers when there is no such entry.
const NOT_FOUND: i32 = -25300;

pub struct System;

impl crate::keys::System for System {
    fn find(&self, _: &Note) -> Found {
        if !is_signed() {
            return Found::NoPlace;
        }
        match get_generic_password(NAME, ACCOUNT) {
            Ok(key) => key.try_into().map_or(Found::Locked, Found::Key),
            Err(error) if error.code() == NOT_FOUND => Found::None,
            // The user may have refused. A new key would make the old files useless.
            Err(_) => Found::Locked,
        }
    }

    fn make(&self, new: [u8; 32], _: &mut Note) -> Option<[u8; 32]> {
        set_generic_password(NAME, ACCOUNT, &new).ok()?;
        get_generic_password(NAME, ACCOUNT).ok()?.try_into().ok()
    }
}

/// Whether the app is signed with a certificate from Apple. This only says whether the keychain can
/// tell the app from others. Keeping others out is up to the keychain, which gives the key only to
/// apps signed as this one is.
fn is_signed() -> bool {
    let requirement = "anchor apple generic".parse::<SecRequirement>();
    let code = SecCode::for_self(Flags::NONE);
    let (Ok(requirement), Ok(code)) = (requirement, code) else {
        return false;
    };
    code.check_validity(Flags::NONE, &requirement).is_ok()
}

/// The number that is used once comes first.
pub fn protect(key: &[u8; 32], bytes: &[u8]) -> Option<Vec<u8>> {
    let mut nonce = [0; NONCE];
    getrandom::fill(&mut nonce).ok()?;
    let sealed = cipher(key).encrypt(&Nonce::from(nonce), bytes).ok()?;
    Some([nonce.as_slice(), &sealed].concat())
}

pub fn unprotect(key: &[u8; 32], bytes: &[u8]) -> Option<Vec<u8>> {
    let (nonce, sealed) = bytes.split_first_chunk::<NONCE>()?;
    cipher(key).decrypt(&Nonce::from(*nonce), sealed).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protecting() {
        let key = [7; 32];
        let sealed = protect(&key, b"secret").unwrap();
        assert!(!sealed.windows(6).any(|part| part == b"secret"));
        assert_eq!(unprotect(&key, &sealed).unwrap(), b"secret");
        assert_eq!(unprotect(&key, b"something else that is long enough"), None);
        assert_eq!(unprotect(&key, b"short"), None);
    }
}
