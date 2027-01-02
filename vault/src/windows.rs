//! Encryption with the user's Windows account. A copy of a file is of no use elsewhere, but other
//! programs of the same user can still have it decrypted.

use std::ptr::{null, null_mut};

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_DATA, ERROR_INVALID_PARAMETER, GetLastError, LocalFree,
};
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

use crate::Failure;
use crate::keys::{Found, Note};

/// "Key not valid for use in specified state", such as after somebody else has set a new password.
const NTE_BAD_KEY_STATE: u32 = 0x8009_000B;

pub struct System;

impl crate::keys::System for System {
    fn find(&self, note: &Note) -> Found {
        let Some(protected) = &note.protected else {
            return Found::None;
        };
        let bytes = BASE64_STANDARD.decode(protected);
        match bytes.map(|bytes| unprotect(&bytes)) {
            Ok(Ok(key)) => key.try_into().map_or(Found::None, Found::Key),
            Ok(Err(Failure::Locked)) => Found::Locked,
            Ok(Err(Failure::Lost)) | Err(_) => Found::None,
        }
    }

    fn make(&self, new: [u8; 32], note: &mut Note) -> Option<[u8; 32]> {
        let protected = protect(&new).ok()?;
        // The file is written before the key is used.
        if unprotect(&protected).ok()? != new {
            return None;
        }
        note.protected = Some(BASE64_STANDARD.encode(protected));
        Some(new)
    }
}

pub fn protect(bytes: &[u8]) -> Result<Vec<u8>, Failure> {
    convert(bytes, true)
}

pub fn unprotect(bytes: &[u8]) -> Result<Vec<u8>, Failure> {
    convert(bytes, false)
}

fn convert(bytes: &[u8], protect: bool) -> Result<Vec<u8>, Failure> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into().map_err(|_| Failure::Lost)?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    let flags = CRYPTPROTECT_UI_FORBIDDEN;
    // SAFETY: `input` is only read, and what is in `output` is copied and then freed once.
    unsafe {
        let worked = if protect {
            CryptProtectData(&input, null(), null(), null(), null(), flags, &mut output)
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                flags,
                &mut output,
            )
        };
        if worked == 0 || output.pbData.is_null() {
            return Err(match GetLastError() {
                // The parameter that it can mean is the content, as the others are always the same.
                ERROR_INVALID_DATA | ERROR_INVALID_PARAMETER | NTE_BAD_KEY_STATE => Failure::Lost,
                // Such as a service of Windows that has not started yet.
                error => {
                    log::error!("Windows could not encrypt or decrypt: {error:#x}");
                    Failure::Locked
                }
            });
        }
        let length = output.cbData as usize;
        let result = std::slice::from_raw_parts(output.pbData, length).to_vec();
        LocalFree(output.pbData.cast());
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::System as _;

    #[test]
    fn protecting() {
        let protected = protect(b"secret").unwrap();
        assert!(!protected.windows(6).any(|part| part == b"secret"));
        assert_eq!(unprotect(&protected).unwrap(), b"secret");
        assert_eq!(unprotect(b"something else"), Err(Failure::Lost));
        // As after damage, and from an account whose keys are not here: their name is there.
        let changed = |place: usize| {
            let mut bytes = protected.clone();
            bytes[place] ^= 1;
            // SAFETY: only reads a number.
            (unprotect(&bytes), unsafe { GetLastError() })
        };
        for place in [24, protected.len() - 1] {
            let (result, code) = changed(place);
            assert_eq!(result, Err(Failure::Lost), "byte {place}: {code:#x}");
        }
    }

    #[test]
    fn keeping_a_key() {
        let mut note = Note::default();
        assert!(matches!(System.find(&note), Found::None));
        assert_eq!(System.make([7; 32], &mut note), Some([7; 32]));
        assert!(matches!(System.find(&note), Found::Key(key) if key == [7; 32]));
    }
}
