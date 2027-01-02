/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Keeps cookies on disk between runs. Whoever has them is signed in, so the embedder can have
//! them encrypted (`sanderling_vault`), and where it does not, only the user can read the file.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Weak;
use std::thread;
use std::time::{Duration, Instant};

use log::error;
use parking_lot::{Mutex, RwLock};
use sanderling_vault::Failure;
use sanderling_vault::cookies::{Protected, protect, unprotect};

use crate::cookie_storage::CookieStorage;
use crate::http_loader::HttpState;

const PLAIN: &str = "cookie_jar.json";
const PROTECTED: &str = "cookie_jar.protected";

/// Whether the file is one that cannot be read now, and so must not be written over.
static IS_LOCKED: AtomicBool = AtomicBool::new(false);
/// Whether the cookies are from a file that is not encrypted.
static IS_PLAIN: AtomicBool = AtomicBool::new(false);

static IS_NEW_SESSION: AtomicBool = AtomicBool::new(false);

/// Cookies without an end are for one session of the browser: a site that sets them expects the
/// person to be signed out after that. By default they stay, as if nothing had been closed. Call
/// this before the engine starts to leave them out.
pub fn start_new_session() {
    IS_NEW_SESSION.store(true, Ordering::Relaxed);
}

pub(crate) fn load(folder: &Path) -> Option<CookieStorage> {
    let mut cookies = read(folder)?;
    if IS_NEW_SESSION.load(Ordering::Relaxed) {
        cookies.clear_session_cookies();
        cookies.remove_all_expired_cookies();
    }
    Some(cookies)
}

fn read(folder: &Path) -> Option<CookieStorage> {
    let bytes = match read_protected(folder) {
        Some(bytes) => bytes,
        None if IS_LOCKED.load(Ordering::Relaxed) => return None,
        // From before there was protection. The next `save` removes it.
        None => {
            let bytes = std::fs::read(folder.join(PLAIN)).ok()?;
            IS_PLAIN.store(true, Ordering::Relaxed);
            bytes
        },
    };
    serde_json::from_slice(&bytes).ok()
}

fn read_protected(folder: &Path) -> Option<Vec<u8>> {
    let protected = folder.join(PROTECTED);
    let bytes = std::fs::read(&protected).ok()?;
    match unprotect(&bytes) {
        // Usually only one of the files is there. If the plain one is newer, an earlier version has
        // run since, which does not know the other.
        Ok(_) if is_newer(&folder.join(PLAIN), &protected) => None,
        Ok(bytes) => Some(bytes),
        Err(Failure::Locked) => {
            error!("The key for the cookies is locked, so they are not used and none are saved");
            IS_LOCKED.store(true, Ordering::Relaxed);
            None
        },
        Err(Failure::Lost) => {
            error!("The cookies cannot be decrypted any more");
            let _ = std::fs::rename(&protected, protected.with_extension("lost"));
            None
        },
    }
}

fn is_newer(path: &Path, other: &Path) -> bool {
    let time = |path: &Path| path.metadata().and_then(|about| about.modified()).ok();
    time(path).is_some_and(|this| time(other).is_some_and(|other| this > other))
}

/// How often to look whether something has changed.
const LOOK_EVERY: Duration = Duration::from_secs(5);
/// Some sites change a cookie with every request, and that must not wear out the disk.
const SAVE_EVERY: Duration = Duration::from_secs(30);

/// Saves the cookies soon after they have changed, as the browser may not get to close properly.
/// Ends with the state.
pub(crate) fn keep_saved(state: Weak<HttpState>, folder: PathBuf) {
    let result = thread::Builder::new()
        .name("Saved cookies".into())
        .spawn(move || {
            let mut saved = 0;
            // Those left out would come back after a crash. And there may be a key from now on.
            if (IS_NEW_SESSION.load(Ordering::Relaxed) || IS_PLAIN.load(Ordering::Relaxed))
                && let Some(state) = state.upgrade()
            {
                save(&state.cookie_jar, &folder);
            }
            let mut saved_at: Option<Instant> = None;
            loop {
                thread::sleep(LOOK_EVERY);
                let Some(state) = state.upgrade() else {
                    return;
                };
                let changes = state.cookie_jar.read().changes();
                if changes == saved || saved_at.is_some_and(|at| at.elapsed() < SAVE_EVERY) {
                    continue;
                }
                save(&state.cookie_jar, &folder);
                saved = changes;
                saved_at = Some(Instant::now());
            }
        });
    if let Err(problem) = result {
        error!("Cookies are saved only when the browser closes: {problem}");
    }
}

pub(crate) fn save(cookies: &RwLock<CookieStorage>, folder: &Path) {
    if let Err(problem) = try_to_save(cookies, folder) {
        error!("Could not save cookies: {problem}");
    }
}

fn try_to_save(cookies: &RwLock<CookieStorage>, folder: &Path) -> Result<(), String> {
    // One after the other, so that the file ends up with the latest ones.
    static WRITING: Mutex<()> = Mutex::new(());
    let _writing = WRITING.lock();
    if IS_LOCKED.load(Ordering::Relaxed) {
        return Ok(());
    }
    // Requests need the cookies too, and must not wait for the disk.
    let bytes = serde_json::to_vec(&*cookies.read());
    let bytes = bytes.map_err(|error| error.to_string())?;
    let (name, bytes) = match protect(&bytes) {
        Ok(Protected::Yes(bytes)) => (PROTECTED, bytes),
        Ok(Protected::No) => (PLAIN, bytes),
        Err(_) => return Err("they could not be encrypted".into()),
    };
    // First under another name, so that a crash does not lose the ones from before.
    let unfinished = folder.join(format!("{name}.new"));
    write(&unfinished, &bytes)
        .and_then(|()| std::fs::rename(&unfinished, folder.join(name)))
        .map_err(|error| error.to_string())?;
    if name == PROTECTED {
        let _ = std::fs::remove_file(folder.join(PLAIN));
    }
    Ok(())
}

fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    // The mode counts only for a new file.
    let _ = std::fs::remove_file(path);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}
