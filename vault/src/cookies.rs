//! The file with the cookies. It was encrypted before the others on Windows and macOS, and keeps the
//! form it has there, so that earlier versions can read it.

use crate::{Failure, State, state};

pub enum Protected {
    Yes(Vec<u8>),
    /// There is no key on this system.
    No,
}

/// Fails if there is a key that cannot be had now. Then nothing may be written.
pub fn protect(bytes: &[u8]) -> Result<Protected, Failure> {
    match state() {
        State::NotStarted | State::Starting => Ok(Protected::No),
        #[cfg(windows)]
        _ => crate::windows::protect(bytes)
            .map(Protected::Yes)
            .map_err(|_| Failure::Locked),
        #[cfg(not(windows))]
        State::Off => Ok(Protected::No),
        #[cfg(not(windows))]
        State::Locked => Err(Failure::Locked),
        #[cfg(target_os = "macos")]
        State::Ready { keys, .. } => crate::macos::protect(keys.main(), bytes)
            .map(Protected::Yes)
            .ok_or(Failure::Locked),
        #[cfg(not(any(windows, target_os = "macos")))]
        State::Ready { seals: false, .. } => Ok(Protected::No),
        #[cfg(not(any(windows, target_os = "macos")))]
        State::Ready { keys, .. } => crate::seal_with(&keys, bytes)
            .map(Protected::Yes)
            .map_err(|_| Failure::Locked),
    }
}

pub fn unprotect(bytes: &[u8]) -> Result<Vec<u8>, Failure> {
    #[cfg(windows)]
    {
        if matches!(state(), State::NotStarted) {
            return Err(Failure::Locked);
        }
        crate::windows::unprotect(bytes)
    }
    #[cfg(target_os = "macos")]
    return crate::macos::unprotect(crate::keys()?.main(), bytes).ok_or(Failure::Lost);
    #[cfg(not(any(windows, target_os = "macos")))]
    return crate::open_with(&crate::keys()?, bytes);
}
