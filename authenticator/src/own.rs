//! Passkeys that stay on this computer, in a file that the vault encrypts with a key from the
//! keyring or the keychain. Before one is used, the person shows who they are: a Mac looks at a
//! finger or asks for the password, and elsewhere there is a PIN for all of them.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use p256::SecretKey;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use sanderling_passkeys::{Create, Known, base64url, from_base64url};
use serde::{Deserialize, Serialize};

use crate::crypto::{self, Key};
use crate::ctap::cose;

/// As for a security key.
pub const SHORTEST_PIN: usize = 4;
const TRIES: u32 = 8;
/// Takes about a third of a second. Someone who can read the file has the passkeys anyway, so this
/// only protects a PIN that is used elsewhere too.
const ROUNDS: u32 = if cfg!(test) { 1000 } else { 600_000 };

const ALGORITHM: i32 = -7;
const PERSON_WAS_THERE: u8 = 0x01;
const PERSON_IS_KNOWN: u8 = 0x04;
const HAS_PASSKEY: u8 = 0x40;

/// Keeps two windows from writing the file at the same time.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

#[derive(Clone, Default, Deserialize, PartialEq, Serialize)]
struct Content {
    passkeys: Vec<Passkey>,
    pin: Option<Pin>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct Passkey {
    #[serde(with = "text")]
    pub id: Vec<u8>,
    pub site: String,
    #[serde(with = "text")]
    user: Vec<u8>,
    user_name: String,
    display_name: String,
    /// In seconds since 1970.
    pub made_at: u64,
    #[serde(with = "text")]
    secret: Vec<u8>,
}

impl Passkey {
    /// What to call the person.
    pub fn name(&self) -> &str {
        match (&*self.user_name, &*self.display_name) {
            ("", "") => "No name",
            ("", name) | (name, _) => name,
        }
    }
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
struct Pin {
    #[serde(with = "text")]
    salt: Vec<u8>,
    #[serde(with = "text")]
    hash: Vec<u8>,
    rounds: u32,
    tries_left: u32,
}

/// Bytes as text.
mod text {
    use super::*;

    pub fn serialize<S: serde::Serializer>(bytes: &[u8], to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(&base64url(bytes))
    }

    pub fn deserialize<'a, D: serde::Deserializer<'a>>(from: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(from)?;
        from_base64url(&text).ok_or_else(|| serde::de::Error::custom("no base64url"))
    }
}

/// PBKDF2, as long as its result is one block.
fn stretch(pin: &str, salt: &[u8], rounds: u32) -> Key {
    let mut last = crypto::hmac(pin.as_bytes(), &[salt, &[0, 0, 0, 1]].concat());
    let mut all = last;
    for _ in 1..rounds {
        last = crypto::hmac(pin.as_bytes(), &last);
        all.iter_mut()
            .zip(last)
            .for_each(|(all, last)| *all ^= last);
    }
    all
}

/// The file cannot be read or written.
#[derive(Debug)]
pub struct Unusable;

/// What came of a PIN.
#[derive(Debug, PartialEq)]
pub enum Checked {
    Right,
    Wrong { tries_left: u32 },
}

pub struct Store(PathBuf);

impl Store {
    /// None if the file cannot be encrypted, or there is one that cannot be read.
    pub fn open(path: &Path) -> Option<Self> {
        let store = Self(path.to_owned());
        (sanderling_vault::seals() && store.read().is_ok()).then_some(store)
    }

    fn lock() -> MutexGuard<'static, ()> {
        ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read(&self) -> Result<Content, Unusable> {
        match sanderling_vault::read_json(&self.0) {
            Some(content) => Ok(content),
            None if matches!(self.0.try_exists(), Ok(false)) => Ok(Content::default()),
            // Writing a new one would lose what is in it.
            None => Err(Unusable),
        }
    }

    fn change<T>(&self, change: impl FnOnce(&mut Content) -> T) -> Result<T, Unusable> {
        let _lock = Self::lock();
        let mut content = self.read()?;
        let result = change(&mut content);
        sanderling_vault::write_json(&self.0, &content);
        // The site must not count on a passkey that was not saved.
        match self.read()? == content {
            true => Ok(result),
            false => Err(Unusable),
        }
    }

    /// Those for a site, the newest first. All of them if the site names none.
    pub fn find(&self, site: &str, allowed: &[Known]) -> Vec<Passkey> {
        let mut found = self.all();
        found.retain(|passkey| {
            let is_allowed = || allowed.iter().any(|known| known.id == passkey.id);
            passkey.site == site && (allowed.is_empty() || is_allowed())
        });
        found.reverse();
        found
    }

    pub fn all(&self) -> Vec<Passkey> {
        self.read().map_or(Vec::new(), |content| content.passkeys)
    }

    pub fn remove(&self, id: &[u8]) -> Result<(), Unusable> {
        self.change(|content| {
            content.passkeys.retain(|passkey| passkey.id != id);
            if content.passkeys.is_empty() {
                // Also the way out for who has forgotten it.
                content.pin = None;
            }
        })
    }

    /// Whether it can make what the site wants.
    pub fn fits(create: &Create) -> bool {
        create.algorithms.contains(&ALGORITHM)
    }

    /// Returns its number, and what the site gets to know about it. Takes the place of an older one
    /// for the same person.
    pub fn make(
        &self,
        site: &str,
        create: &Create,
        is_known: bool,
    ) -> Result<(Vec<u8>, Vec<u8>), Unusable> {
        let secret = crypto::new_key();
        let id = crypto::random::<32>().to_vec();
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let passkey = Passkey {
            id: id.clone(),
            site: site.to_owned(),
            user: create.user_id.clone(),
            user_name: create.user_name.clone(),
            display_name: create.display_name.clone(),
            made_at: now.map_or(0, |now| now.as_secs()),
            secret: secret.to_bytes().to_vec(),
        };
        self.change(|content| {
            let is_older = |it: &Passkey| it.site == site && it.user == create.user_id;
            content.passkeys.retain(|it| !is_older(it));
            content.passkeys.push(passkey);
        })?;
        let mut data = data(site, is_known, HAS_PASSKEY);
        // No model, as there is no proof of one.
        data.extend([0; 16]);
        data.extend((id.len() as u16).to_be_bytes());
        data.extend(&id);
        let point = crypto::point(&secret.public_key(), false);
        data.extend(cose(&point, ALGORITHM.into()).write());
        Ok((id, data))
    }

    // The PIN

    pub fn has_pin(&self) -> bool {
        self.read().is_ok_and(|content| content.pin.is_some())
    }

    pub fn set_pin(&self, pin: &str) -> Result<(), Unusable> {
        let salt = crypto::random::<16>().to_vec();
        let pin = Pin {
            hash: stretch(pin, &salt, ROUNDS).to_vec(),
            salt,
            rounds: ROUNDS,
            tries_left: TRIES,
        };
        self.change(|content| content.pin = Some(pin))
    }

    pub fn tries_left(&self) -> u32 {
        let pin = self.read().ok().and_then(|content| content.pin);
        pin.map_or(TRIES, |pin| pin.tries_left)
    }

    pub fn check_pin(&self, typed: &str) -> Result<Checked, Unusable> {
        // Counted before it is checked, so that ending the browser in between is no way around it.
        let pin = self.change(|content| {
            let pin = content.pin.as_mut()?;
            let before = pin.clone();
            pin.tries_left = pin.tries_left.saturating_sub(1);
            Some(before)
        })?;
        let pin = pin.ok_or(Unusable)?;
        let is_right = pin.tries_left > 0
            && crypto::is_same(&stretch(typed, &pin.salt, pin.rounds), &pin.hash);
        if !is_right {
            return Ok(Checked::Wrong {
                tries_left: pin.tries_left.saturating_sub(1),
            });
        }
        self.change(|content| {
            if let Some(pin) = &mut content.pin {
                pin.tries_left = TRIES;
            }
        })?;
        Ok(Checked::Right)
    }
}

/// What is signed about the moment. These passkeys are not counted, as the count would tell sites
/// what the person does elsewhere.
fn data(site: &str, is_known: bool, more: u8) -> Vec<u8> {
    let known = if is_known { PERSON_IS_KNOWN } else { 0 };
    let site = crypto::sha256(&[site.as_bytes()]);
    [&site[..], &[PERSON_WAS_THERE | known | more, 0, 0, 0, 0]].concat()
}

/// A passkey that was used.
pub struct Used {
    pub data: Vec<u8>,
    pub signature: Vec<u8>,
    pub user: Vec<u8>,
}

impl Passkey {
    pub fn sign(&self, hash: &Key, is_known: bool) -> Result<Used, Unusable> {
        let secret = SecretKey::from_slice(&self.secret).map_err(|_| Unusable)?;
        let data = data(&self.site, is_known, 0);
        let signature: Signature = SigningKey::from(secret).sign(&[&data[..], hash].concat());
        Ok(Used {
            signature: signature.to_der().as_bytes().to_vec(),
            user: self.user.clone(),
            data,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins() {
        // PBKDF2-HMAC-SHA256, from RFC 7914.
        let key = stretch("passwd", b"salt", 1);
        assert_eq!(key[..8], [0x55, 0xAC, 0x04, 0x6E, 0x56, 0xE3, 0x08, 0x9F]);
        let key = stretch("Password", b"NaCl", 80_000);
        assert_eq!(key[..8], [0x4D, 0xDC, 0xD8, 0xF6, 0x0B, 0x98, 0xBE, 0x21]);
    }
}
