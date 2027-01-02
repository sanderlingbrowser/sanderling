//! Encrypts what the browser keeps on disk about the user: cookies, what sites store, the history,
//! open tabs. README.md says against whom that helps, and how files change over to it.
//!
//! There is one key for each user of the computer. The system looks after it:
//!
//! - Windows encrypts it for the user's account (DPAPI). The result is in `keys.json`.
//! - macOS has it in the keychain, which gives it only to this app.
//! - Linux has it in the keyring of the desktop, which opens when the user signs in.
//!
//! Without such a place there is no key, and files stay as they were before: readable for the user
//! only, but not encrypted. A key in a file next to them would only look like protection.

pub mod cookies;
mod keys;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod pages;
#[cfg(windows)]
mod windows;

use std::borrow::Cow;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};

pub use pages::{HEAD, Pages};

use keys::Keys;

/// What sealed files begin with.
const MAGIC: [u8; 16] = *b"\x89Sanderling\x1a\r\n\x01s";
const ID: usize = 16;
const NONCE: usize = 12;

/// Why something sealed cannot be read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Failure {
    /// The key is not to be had now, such as from a keyring that is locked. What is there must not
    /// be written over.
    Locked,
    /// The key is gone for good, or the content is damaged.
    Lost,
}

impl From<Failure> for io::Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Locked => Self::other("the key for it is locked"),
            Failure::Lost => Self::new(io::ErrorKind::InvalidData, "it does not fit the key"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Status {
    /// Files are not encrypted.
    Off,
    On,
    /// They are, and the key is not to be had now.
    Locked,
}

#[derive(Clone)]
enum State {
    /// This process does not use a profile that lasts.
    NotStarted,
    Starting,
    Off,
    Locked,
    Ready {
        keys: Keys,
        seals: bool,
    },
}

static STATE: (Mutex<State>, Condvar) = (Mutex::new(State::NotStarted), Condvar::new());
static HAS_LOST_KEY: AtomicBool = AtomicBool::new(false);

pub struct Options {
    /// Where `keys.json` is.
    pub folder: PathBuf,
    /// Whether to make a key if there is none.
    pub may_make: bool,
    /// Whether to write sealed files. If not, only those that are there are read.
    pub may_seal: bool,
}

/// Asks the system for the key, on a thread of its own. Whatever needs it then waits. Call this
/// before anything reads the profile.
pub fn start(options: Options) {
    set(State::Starting);
    let run = move || {
        // So that nobody waits for ever, whatever happens.
        let found = std::panic::catch_unwind(|| keys::find(&options));
        set(found.unwrap_or(State::Locked));
    };
    if thread::Builder::new()
        .name("Vault".into())
        .spawn(run)
        .is_err()
    {
        set(State::Locked);
    }
}

/// For tests: as if the system had this key.
#[doc(hidden)]
pub fn start_with(key: [u8; 32], seals: bool) {
    let keys = Keys::from(key);
    set(State::Ready { keys, seals });
}

/// For tests: as if the system did not give its key out.
#[doc(hidden)]
pub fn start_locked() {
    set(State::Locked);
}

/// Whether the key was gone at this start, and with it what was encrypted. Waits as [`status`] does.
pub fn has_lost_key() -> bool {
    status() == Status::On && HAS_LOST_KEY.load(Ordering::Relaxed)
}

fn set(state: State) {
    *STATE.0.lock().unwrap_or_else(PoisonError::into_inner) = state;
    STATE.1.notify_all();
}

fn state() -> State {
    let mut state = STATE.0.lock().unwrap_or_else(PoisonError::into_inner);
    while matches!(*state, State::Starting) {
        state = STATE.1.wait(state).unwrap_or_else(PoisonError::into_inner);
    }
    state.clone()
}

/// The keys, whether or not new files are sealed.
fn keys() -> Result<Keys, Failure> {
    match state() {
        State::Ready { keys, .. } => Ok(keys),
        _ => Err(Failure::Locked),
    }
}

pub fn status() -> Status {
    match state() {
        State::Ready { seals: true, .. } => Status::On,
        State::Locked => Status::Locked,
        _ => Status::Off,
    }
}

/// Whether files that are written now are to be sealed.
pub fn seals() -> bool {
    status() == Status::On
}

pub fn is_sealed(bytes: &[u8]) -> bool {
    bytes.starts_with(&MAGIC)
}

fn seal_with(keys: &Keys, bytes: &[u8]) -> io::Result<Vec<u8>> {
    let mut nonce = [0; NONCE];
    getrandom::fill(&mut nonce).map_err(|error| io::Error::other(error.to_string()))?;
    let mut sealed = [MAGIC.as_slice(), &keys.id].concat();
    let payload = Payload {
        msg: bytes,
        aad: &sealed,
    };
    let content = keys
        .cipher()
        .encrypt(&Nonce::from(nonce), payload)
        .map_err(|_| io::Error::other("it could not be encrypted"))?;
    sealed.extend(nonce);
    sealed.extend(content);
    Ok(sealed)
}

fn open_with(keys: &Keys, bytes: &[u8]) -> Result<Vec<u8>, Failure> {
    let (head, rest) = bytes
        .split_at_checked(MAGIC.len() + ID)
        .ok_or(Failure::Lost)?;
    let (nonce, content) = rest.split_first_chunk::<NONCE>().ok_or(Failure::Lost)?;
    if head[MAGIC.len()..] != keys.id {
        return Err(Failure::Lost);
    }
    let payload = Payload {
        msg: content,
        aad: head,
    };
    keys.cipher()
        .decrypt(&Nonce::from(*nonce), payload)
        .map_err(|_| Failure::Lost)
}

/// The content of a small file as it is to be written. Fails while the key is locked: what is not
/// encrypted then would be the exception that nobody knows of.
pub fn seal(bytes: &[u8]) -> io::Result<Cow<'_, [u8]>> {
    match state() {
        State::Ready { keys, seals: true } => seal_with(&keys, bytes).map(Cow::Owned),
        State::Locked => Err(Failure::Locked.into()),
        _ => Ok(Cow::Borrowed(bytes)),
    }
}

/// The content of a file that may be sealed.
pub fn open(bytes: Vec<u8>) -> Result<Vec<u8>, Failure> {
    if is_sealed(&bytes) {
        open_with(&keys()?, &bytes)
    } else {
        Ok(bytes)
    }
}

/// Reads a file that may be sealed.
pub fn read(path: &Path) -> io::Result<Vec<u8>> {
    Ok(open(std::fs::read(path)?)?)
}

pub fn is_sealed_file(path: &Path) -> bool {
    use io::Read;
    let mut head = [0; MAGIC.len()];
    let read = std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut head));
    read.is_ok() && is_sealed(&head)
}

/// Whether a file must stay as it is, because its content cannot be read now.
pub fn is_locked(path: &Path) -> bool {
    status() == Status::Locked || (is_sealed_file(path) && keys().is_err())
}

/// Reads a value from a file of its own. None if there is none, or it cannot be read. Seals the file
/// if there was no key when it was written.
pub fn read_json<T: serde::de::DeserializeOwned + serde::Serialize>(path: &Path) -> Option<T> {
    match read(path).and_then(|bytes| Ok(serde_json::from_slice(&bytes)?)) {
        Ok(value) => {
            if seals() && !is_sealed_file(path) {
                write_json(path, &value);
            }
            Some(value)
        }
        Err(error) => {
            if error.kind() != io::ErrorKind::NotFound {
                log::warn!("could not read {}: {error}", path.display());
            }
            None
        }
    }
}

/// Writes a value to a file of its own. The old one stays until the new one is whole.
pub fn write_json<T: serde::Serialize + ?Sized>(path: &Path, value: &T) {
    let write = || -> io::Result<()> {
        if is_locked(path) {
            return Err(Failure::Locked.into());
        }
        let text = serde_json::to_vec(value)?;
        let new = path.with_extension("json.new");
        std::fs::write(&new, seal(&text)?)?;
        std::fs::rename(new, path)
    };
    if let Err(error) = write() {
        log::warn!("could not write {}: {error}", path.display());
    }
}

fn cipher(key: &[u8; 32]) -> Aes256Gcm {
    Aes256Gcm::new(key.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_files() {
        let keys = Keys::from([7; 32]);
        let sealed = seal_with(&keys, b"secret").unwrap();
        assert!(is_sealed(&sealed));
        assert!(!sealed.windows(6).any(|part| part == b"secret"));
        assert_eq!(open_with(&keys, &sealed).unwrap(), b"secret");
        // Twice the same does not look the same.
        assert_ne!(seal_with(&keys, b"secret").unwrap(), sealed);

        assert_eq!(open_with(&Keys::from([8; 32]), &sealed), Err(Failure::Lost));
        for place in 0..sealed.len() {
            let mut changed = sealed.clone();
            changed[place] ^= 1;
            assert!(open_with(&keys, &changed).is_err(), "{place}");
            assert!(open_with(&keys, &sealed[..place]).is_err(), "{place}");
        }
    }

    #[test]
    fn without_a_key() {
        // Nothing has called `start` in this process.
        assert_eq!(status(), Status::Off);
        assert_eq!(&*seal(b"text").unwrap(), b"text");
        assert_eq!(open(b"text".to_vec()).unwrap(), b"text");
        let sealed = seal_with(&Keys::from([7; 32]), b"secret").unwrap();
        assert_eq!(open(sealed), Err(Failure::Locked));
    }
}
