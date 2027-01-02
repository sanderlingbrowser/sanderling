//! Encrypts what the browser keeps, once every version that may still run here can read that.
//!
//! An update that does not start is taken back. The version before then reads the same files, so it
//! has to know encrypted ones (see updater/README.md). Each version that does notes itself in
//! `readers.json`. The first of them only reads such files if it has taken the place of one that does
//! not. A new installation has none to go back to, and encrypts from the start.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use sanderling::whole_file;
use sanderling_updater::Version;
use sanderling_updater::install::Installation;
use sanderling_vault::Status;

use crate::{private, updates};

const READERS: &str = "readers.json";
/// Files that nobody opens are encrypted when the first pages are there.
const REST_AFTER: Duration = Duration::from_secs(60);

/// `files` is the folder of the browser. Call this before anything in it is read.
pub fn start(files: &Path) {
    // Test machines have no keyring.
    #[cfg(feature = "test-updates")]
    if crate::browser::own_key::is_test() {
        return sanderling_vault::start_with([7; 32], true);
    }
    let is_private = private::is_private();
    sanderling_vault::start(sanderling_vault::Options {
        folder: files.to_owned(),
        may_make: !is_private,
        may_seal: all_can_read(files, !is_private),
    });
    if is_private {
        return;
    }
    let profile = files.join("profile");
    let rest = move || {
        thread::sleep(REST_AFTER);
        if sanderling_vault::seals() {
            sanderling_store::seal_all(&profile);
        }
    };
    // Without the thread, they are encrypted when they are opened.
    let _ = thread::Builder::new().name("Sealing".into()).spawn(rest);
}

/// Notes that this version can read encrypted files, and says whether all others can too that may
/// run with the same ones.
fn all_can_read(files: &Path, may_note: bool) -> bool {
    let program = std::env::current_exe().ok();
    let own = program.as_deref().and_then(Installation::of);
    let version = match &own {
        Some((_, version)) => Some(version.clone()),
        None => updates::release().and_then(|version| version.parse().ok()),
    };
    // All profiles are read by the same versions, and a new one has nothing that says so yet.
    let shared = crate::browser::shared_folder();
    let path = shared.as_deref().unwrap_or(files).join(READERS);
    let mut readers = read(&path);
    if let Some((_, version)) = &own
        && may_note
        && readers.insert(version.clone())
        && let Err(error) = write(&path, &readers)
    {
        // The next version would not know. That only costs time.
        eprintln!("sanderling: could not write {}: {error}", path.display());
    }
    // A copy that was unpacked somewhere shares them with the one that is installed.
    let installations = own.map(|(own, _)| own).into_iter().chain(Installation::usual());
    let others: Vec<Version> = installations.flat_map(|one| versions(&one)).collect();
    can_read(&others, &readers, version.as_ref())
}

/// The versions that can be started.
fn versions(installation: &Installation) -> Vec<Version> {
    // Without this check a folder that is not there would have a state too.
    if !installation.root().is_dir() {
        return Vec::new();
    }
    let state = installation.state();
    let versions = [state.current, state.previous].into_iter().flatten();
    versions
        .filter(|version| installation.folder(version).is_dir())
        .collect()
}

/// Whether all of `others` know encrypted files. Whatever is newer than this one does.
fn can_read(others: &[Version], readers: &BTreeSet<Version>, own: Option<&Version>) -> bool {
    others
        .iter()
        .all(|other| readers.contains(other) || own.is_some_and(|own| other >= own))
}

fn read(path: &PathBuf) -> BTreeSet<Version> {
    let texts: Vec<String> = whole_file::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    texts.iter().filter_map(|text| text.parse().ok()).collect()
}

fn write(path: &Path, readers: &BTreeSet<Version>) -> std::io::Result<()> {
    let texts: Vec<String> = readers.iter().map(Version::to_string).collect();
    whole_file::write(path, &serde_json::to_vec(&texts)?)
}

/// For the page with the settings.
pub fn state() -> &'static str {
    match sanderling_vault::status() {
        Status::On => "on",
        Status::Locked => "locked",
        // Only until the next update, or for good.
        Status::Off if cfg!(windows) => "later",
        Status::Off => "off",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_can_read() {
        let version = |text: &str| -> Version { text.parse().unwrap() };
        let all = |others: &[&str], readers: &[&str], own: Option<&str>| {
            let others: Vec<_> = others.iter().map(|text| version(text)).collect();
            let readers = readers.iter().map(|text| version(text)).collect();
            can_read(&others, &readers, own.map(version).as_ref())
        };
        let (old, first, second) = ("0.1.0-preview.24", "0.1.0-preview.25", "0.1.0-preview.26");
        // A new installation, and one that has just been updated.
        assert!(all(&[first], &[first], Some(first)));
        assert!(!all(&[first, old], &[first], Some(first)));
        // The next update, also if it is not from the one before.
        assert!(all(&[second, first], &[first, second], Some(second)));
        assert!(!all(&[second, old], &[second], Some(second)));
        // It was taken back, and there is nothing older to go back to.
        assert!(all(&[first], &[first, second], Some(first)));
        // Unpacked next to one that is installed.
        assert!(!all(&[old], &[], Some(first)));
        assert!(all(&[second], &[], Some(first)));
        assert!(!all(&[old], &[], None));
        assert!(all(&[], &[], None));
    }

    #[test]
    fn readers_stay() {
        let name = format!("sanderling-readers-{}", std::process::id());
        let path = std::env::temp_dir().join(name).join(READERS);
        assert!(read(&path).is_empty());
        let readers = BTreeSet::from(["0.1.0-preview.25".parse().unwrap()]);
        write(&path, &readers).unwrap();
        assert_eq!(read(&path), readers);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
