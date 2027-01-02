//! The user's key, and what is made from it.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::Ordering;

use aes_gcm::Aes256Gcm;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::{ID, Options, State, cipher};

const FILE: &str = "keys.json";

/// It cannot be printed on purpose.
#[derive(Clone)]
pub struct Keys {
    main: [u8; 32],
    /// Says which key a file belongs to, and nothing about the key.
    pub id: [u8; ID],
}

impl From<[u8; 32]> for Keys {
    fn from(main: [u8; 32]) -> Self {
        let mut keys = Self { main, id: [0; ID] };
        let id = keys.derive("id", &[]);
        keys.id.copy_from_slice(&id[..ID]);
        keys
    }
}

impl Keys {
    /// A key for one purpose only.
    pub fn derive(&self, purpose: &str, salt: &[u8]) -> [u8; 32] {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.main).expect("HMAC takes keys of any length");
        mac.update(b"Sanderling ");
        mac.update(purpose.as_bytes());
        mac.update(&[0]);
        mac.update(salt);
        mac.finalize().into_bytes().into()
    }

    pub fn cipher(&self) -> Aes256Gcm {
        cipher(&self.derive("small files", &[]))
    }

    #[cfg(target_os = "macos")]
    pub fn main(&self) -> &[u8; 32] {
        &self.main
    }
}

/// What is in `keys.json`. It holds nothing that has to stay secret.
#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Note {
    /// Of the key that files were last sealed with, in hexadecimal digits.
    pub id: String,
    /// The key, if the system encrypts it but does not store it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protected: Option<String>,
}

/// What a system says about the key.
// Not every system can say all of them.
#[allow(dead_code)]
pub enum Found {
    Key([u8; 32]),
    /// There is none, and this system would keep one.
    None,
    /// This system has no place for one.
    NoPlace,
    /// There may be one, but the system does not give it out now.
    Locked,
}

/// Stands for the system. `make` puts a new key there, and returns it as it is there afterwards.
pub trait System {
    fn find(&self, note: &Note) -> Found;
    fn make(&self, new: [u8; 32], note: &mut Note) -> Option<[u8; 32]>;
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn read(folder: &Path) -> Note {
    let bytes = fs::read(folder.join(FILE)).unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn write(folder: &Path, note: &Note) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    let new = folder.join(format!("{FILE}.new"));
    let bytes = serde_json::to_vec(note)?;
    let mut file = fs::File::create(&new)?;
    io::Write::write_all(&mut file, &bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(new, folder.join(FILE))
}

pub fn find(options: &Options) -> State {
    #[cfg(windows)]
    let system = crate::windows::System;
    #[cfg(target_os = "macos")]
    let system = crate::macos::System;
    #[cfg(target_os = "linux")]
    let system = crate::linux::System;
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    let system = Nowhere;
    find_in(&system, options)
}

fn find_in(system: &dyn System, options: &Options) -> State {
    let mut note = read(&options.folder);
    let had_key = !note.id.is_empty();
    let found = match system.find(&note) {
        Found::Key(key) => key,
        Found::NoPlace | Found::Locked if had_key => {
            log::error!("the key for the profile is locked");
            return State::Locked;
        }
        Found::NoPlace | Found::Locked => return State::Off,
        Found::None if options.may_make && options.may_seal => {
            if had_key {
                // What it has sealed is put aside when it is opened.
                log::error!("the key for the profile is gone, so there is a new one");
                let aside = options.folder.join("keys.lost.json");
                let _ = fs::copy(options.folder.join(FILE), aside);
            }
            let mut new = [0; 32];
            if getrandom::fill(&mut new).is_err() {
                return State::Off;
            }
            match system.make(new, &mut note) {
                Some(key) => {
                    crate::HAS_LOST_KEY.store(had_key, Ordering::Relaxed);
                    key
                }
                None if had_key => return State::Locked,
                None => return State::Off,
            }
        }
        Found::None if had_key => return State::Locked,
        Found::None => return State::Off,
    };
    let keys = Keys::from(found);
    let id = hex(&keys.id);
    let mut seals = options.may_seal;
    if seals && note.id != id {
        // Before anything is sealed. Another process, such as one with private windows, leaves
        // it to the one that makes keys.
        note.id = id;
        if options.may_make
            && let Err(error) = write(&options.folder, &note)
        {
            log::error!("could not note the key: {error}");
            seals = false;
        }
    }
    State::Ready { keys, seals }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
struct Nowhere;

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
impl System for Nowhere {
    fn find(&self, _: &Note) -> Found {
        Found::NoPlace
    }

    fn make(&self, _: [u8; 32], _: &mut Note) -> Option<[u8; 32]> {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::PathBuf;

    use super::*;

    #[derive(Default)]
    struct Fake {
        key: Cell<Option<[u8; 32]>>,
        is_locked: Cell<bool>,
        has_no_place: Cell<bool>,
    }

    impl System for Fake {
        fn find(&self, _: &Note) -> Found {
            if self.has_no_place.get() {
                return Found::NoPlace;
            }
            if self.is_locked.get() {
                return Found::Locked;
            }
            self.key.get().map_or(Found::None, Found::Key)
        }

        fn make(&self, new: [u8; 32], _: &mut Note) -> Option<[u8; 32]> {
            self.key.set(Some(new));
            Some(new)
        }
    }

    fn options(name: &str, may_make: bool, may_seal: bool) -> Options {
        let name = format!("sanderling-keys-{name}-{}", std::process::id());
        let folder: PathBuf = std::env::temp_dir().join(name);
        Options {
            folder,
            may_make,
            may_seal,
        }
    }

    fn id(state: &State) -> [u8; ID] {
        match state {
            State::Ready { keys, seals: true } => keys.id,
            _ => panic!("it does not seal"),
        }
    }

    #[test]
    fn a_key_for_ever() {
        let system = Fake::default();
        // Not before it may.
        let only_reads = options("ever", true, false);
        assert!(matches!(find_in(&system, &only_reads), State::Off));
        let private = options("ever", false, true);
        assert!(matches!(find_in(&system, &private), State::Off));
        assert!(system.key.get().is_none());

        let normal = options("ever", true, true);
        let first = id(&find_in(&system, &normal));
        assert_eq!(id(&find_in(&system, &normal)), first);
        assert_eq!(id(&find_in(&system, &private)), first);
        assert!(matches!(
            find_in(&system, &only_reads),
            State::Ready { seals: false, .. }
        ));

        // Not to be had for a while.
        system.is_locked.set(true);
        assert!(matches!(find_in(&system, &normal), State::Locked));
        system.is_locked.set(false);
        system.has_no_place.set(true);
        assert!(matches!(find_in(&system, &normal), State::Locked));
        system.has_no_place.set(false);
        assert_eq!(id(&find_in(&system, &normal)), first);

        // Gone.
        system.key.set(None);
        assert!(matches!(find_in(&system, &private), State::Locked));
        assert!(!crate::HAS_LOST_KEY.load(Ordering::Relaxed));
        assert_ne!(id(&find_in(&system, &normal)), first);
        assert!(crate::HAS_LOST_KEY.load(Ordering::Relaxed));
        assert!(normal.folder.join("keys.lost.json").is_file());
        fs::remove_dir_all(normal.folder).unwrap();
    }

    #[test]
    fn a_locked_keyring_without_a_key() {
        let system = Fake::default();
        system.is_locked.set(true);
        let options = options("locked", true, true);
        assert!(matches!(find_in(&system, &options), State::Off));
        assert!(!options.folder.exists());
    }
}
