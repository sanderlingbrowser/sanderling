//! The folder that Sanderling is installed in.
//!
//! ```text
//! sanderling.exe          the launcher, which starts the current version
//! uninstall.exe
//! state.json              which version that is
//! versions/0.1.0/         everything that belongs to a version
//! versions/0.1.1/
//! ```
//!
//! A new version is put next to the one that runs, and is used from the next start on. The
//! switch is the replacement of one small file, so it happens whole or not at all.
//!
//! whole.rs is about the copies that are not a folder like this one.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use semver::Version;
use serde::{Deserialize, Serialize};
use tar::EntryType;

use crate::announcement::{Announcement, now};
use crate::whole::Whole;
use crate::{LAUNCHER, PROGRAM, UNINSTALLER};

const VERSIONS: &str = "versions";
const STATE: &str = "state.json";
/// Held for the moment it takes to change the state.
const STATE_LOCK: &str = "state.lock";
/// Held while a new version is fetched and put in place.
const UPDATE_LOCK: &str = "update.lock";
/// In the folder of a version. Whoever runs it holds this one.
pub(crate) const IN_USE: &str = "in-use.lock";
/// What the names of folders begin with that are not finished, or that are on their way out.
const PARTIAL: &str = "partial-";
const REMOVED: &str = "removed-";
/// How often a new version can fail to start before the one before comes back.
pub(crate) const MOST_TRIES: u32 = 3;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct State {
    pub current: Option<Version>,
    /// The one to go back to.
    pub previous: Option<Version>,
    /// Whether the current one has started well before.
    pub is_proven: bool,
    /// How often it was started without that.
    pub tries: u32,
    /// One that did not start, which is not installed again.
    pub failed: Option<Version>,
    /// When a signed announcement was last read, in seconds since 1970.
    pub checked: Option<u64>,
    /// The highest that a signed announcement has named.
    pub oldest_safe: Option<Version>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Installation {
    pub(crate) root: PathBuf,
    /// Set for a copy that is replaced as a whole. The root only has the notes then.
    pub(crate) whole: Option<Whole>,
}

impl State {
    /// Otherwise somebody who can make the browser crash could bring back an old hole.
    pub(crate) fn is_safe(&self, version: &Version) -> bool {
        (self.oldest_safe.as_ref()).is_none_or(|safe| version >= safe)
    }

    /// Notes that the one before is the current one again.
    pub(crate) fn went_back(&mut self) {
        self.failed = std::mem::replace(&mut self.current, self.previous.take());
        self.is_proven = true;
        self.tries = 0;
    }
}

impl Installation {
    pub fn new(root: PathBuf) -> Self {
        Self { root, whole: None }
    }

    /// The installation that a browser's program is part of, and its version. None if somebody
    /// unpacked it or a package manager put it there, who then look after it themselves.
    pub fn of(program: &Path) -> Option<(Self, Version)> {
        let folder = program.parent()?;
        let version = Version::parse(folder.file_name()?.to_str()?).ok()?;
        let versions = folder.parent()?;
        let root = versions.parent()?;
        let is_ours = versions.file_name()? == VERSIONS && root.join(STATE).is_file();
        is_ours.then(|| (Self::new(root.to_owned()), version))
    }

    /// Where the setup program puts it: a folder of this user, so that neither installing nor
    /// updating needs an administrator.
    pub fn usual() -> Option<Self> {
        let folder = |variable| std::env::var_os(variable).map(PathBuf::from);
        let root = if cfg!(windows) {
            folder("LOCALAPPDATA")?.join("Programs").join(crate::NAME)
        } else {
            folder("HOME")?.join(".local/lib/sanderling")
        };
        Some(Self::new(root))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// What shortcuts point to.
    pub fn launcher(&self) -> PathBuf {
        self.root.join(PROGRAM)
    }

    pub fn folder(&self, version: &Version) -> PathBuf {
        self.versions().join(version.to_string())
    }

    fn versions(&self) -> PathBuf {
        self.root.join(VERSIONS)
    }

    // The state

    pub fn state(&self) -> State {
        let text = fs::read(self.root.join(STATE)).unwrap_or_default();
        let state: State = serde_json::from_slice(&text).unwrap_or_default();
        if state.current.is_some() {
            return state;
        }
        // It is damaged. Anything that is whole will do.
        State {
            current: self.installed().into_iter().max(),
            is_proven: true,
            ..state
        }
    }

    pub(crate) fn change<T>(&self, change: impl FnOnce(&mut State) -> T) -> io::Result<T> {
        let lock = self.lock_file(STATE_LOCK)?;
        lock.lock()?;
        let mut state = self.state();
        let old = state.clone();
        let result = change(&mut state);
        let file = self.root.join(STATE);
        if state != old || !file.is_file() {
            replace(&file, &serde_json::to_vec_pretty(&state)?)?;
        }
        Ok(result)
    }

    fn lock_file(&self, name: &str) -> io::Result<File> {
        open_lock(&self.root.join(name))
    }

    /// The versions that are there and whole.
    fn installed(&self) -> Vec<Version> {
        let entries = fs::read_dir(self.versions()).into_iter().flatten();
        entries
            .flatten()
            .filter(|entry| entry.path().join(PROGRAM).is_file())
            .filter_map(|entry| Version::parse(entry.file_name().to_str()?).ok())
            .collect()
    }

    // Starting

    /// The program to start now. Call it once for each start.
    pub fn choose(&self) -> Option<PathBuf> {
        let version = self.change(|state| {
            let current = state.current.clone()?;
            let has_failed = !state.is_proven && state.tries >= MOST_TRIES;
            if (has_failed || !self.is_there(&current)) && self.go_back(state) {
                return state.current.clone();
            }
            if !state.is_proven {
                state.tries = state.tries.saturating_add(1);
            }
            Some(current)
        });
        // A folder that cannot be written in must not keep the browser from starting.
        let version = version.unwrap_or_else(|_| self.state().current)?;
        Some(self.folder(&version).join(PROGRAM))
    }

    /// Takes back that `choose` counted a start, for one that says nothing about whether the
    /// version works, such as one that hands a link to the browser that is running already.
    pub fn was_no_try(&self, version: &Version) -> io::Result<()> {
        self.change(|state| {
            if state.current.as_ref() == Some(version) {
                state.tries = state.tries.saturating_sub(1);
            }
        })
    }

    /// Goes back to the version before, because the current one cannot be started at all.
    /// Returns whether there is one.
    pub fn give_up(&self) -> bool {
        self.change(|state| self.go_back(state)).unwrap_or(false)
    }

    fn go_back(&self, state: &mut State) -> bool {
        let can = self.can_go_back(state);
        if can {
            state.went_back();
        }
        can
    }

    pub(crate) fn can_go_back(&self, state: &State) -> bool {
        (state.previous.as_ref()).is_some_and(|previous| {
            let is_there = match &self.whole {
                Some(whole) => self.has_previous(whole),
                None => self.is_there(previous),
            };
            is_there && state.is_safe(previous)
        })
    }

    /// Whether a version that is the current one can be started.
    pub fn is_there(&self, version: &Version) -> bool {
        if let Some(whole) = &self.whole {
            return self.has_next(whole);
        }
        self.folder(version).join(PROGRAM).is_file()
    }

    /// Notes that a version works, and finishes the change to it.
    pub fn has_started(&self, version: &Version) -> io::Result<()> {
        let is_current = self.change(|state| {
            let is_current = state.current.as_ref() == Some(version);
            if is_current {
                state.is_proven = true;
                state.tries = 0;
                // So that it shows if news never arrives.
                state.checked.get_or_insert_with(now);
            }
            is_current
        })?;
        if is_current && let Some(whole) = &self.whole {
            self.clean_up_whole(whole);
        } else if is_current {
            self.place_programs(version)?;
            // Before the folder that they lead to is gone. A browser without its pins still works.
            #[cfg(windows)]
            let _ = crate::windows::repair_pins(self);
            self.clean_up();
        }
        Ok(())
    }

    /// Notes what an announcement says that was checked.
    pub fn has_read(&self, announcement: &Announcement) -> io::Result<()> {
        self.change(|state| {
            state.checked = Some(now());
            let safe = Some(announcement.oldest_safe.clone());
            state.oldest_safe = state.oldest_safe.take().max(safe);
        })
    }

    /// Marks a version as running, for as long as the file is open.
    pub fn hold(&self, version: &Version) -> io::Result<File> {
        let folder = match self.whole {
            Some(_) => self.root.clone(),
            None => self.folder(version),
        };
        let file = open_lock(&folder.join(IN_USE))?;
        file.lock_shared()?;
        Ok(file)
    }

    // Installing

    /// Lets nobody else update while the file is open. None if somebody else does.
    pub fn begin_update(&self) -> Option<File> {
        let file = self.lock_file(UPDATE_LOCK).ok()?;
        file.try_lock().ok()?;
        Some(file)
    }

    /// Whether a version should take the place of the current one.
    pub fn wants(&self, version: &Version) -> bool {
        let state = self.state();
        state.failed.as_ref() != Some(version)
            && state.current.is_none_or(|current| *version > current)
    }

    /// Unpacks a version and uses it from the next start on.
    ///
    /// `package` is a tar file compressed with Zstandard, or an AppImage, whose signature was
    /// checked.
    pub fn install(&self, version: &Version, package: impl Read) -> io::Result<()> {
        match &self.whole {
            Some(whole) => self.install_whole(whole, version, package)?,
            None => self.install_folder(version, package)?,
        }
        self.change(|state| {
            if state.current.as_ref() != Some(version) {
                let current = state.current.replace(version.clone());
                // One that never started well is nothing to go back to.
                if state.is_proven || state.previous.is_none() {
                    state.previous = current;
                }
            }
            state.tries = 0;
            // The first one has nothing to go back to.
            state.is_proven = state.previous.is_none();
            state.failed.take_if(|failed| failed == version);
        })
    }

    fn install_folder(&self, version: &Version, package: impl Read) -> io::Result<()> {
        fs::create_dir_all(self.versions())?;
        let partial = self.versions().join(format!("{PARTIAL}{version}"));
        remove(&partial)?;
        unpack(package, &partial)?;
        if !partial.join(PROGRAM).is_file() {
            return Err(io::Error::other("there is no browser in the package"));
        }
        let folder = self.folder(version);
        if folder.exists() {
            // Left from before, or being installed again.
            self.retire(version)?;
        }
        rename(&partial, &folder)
    }

    /// Copies the launcher and the uninstaller of a version to where shortcuts expect them.
    pub fn place_programs(&self, version: &Version) -> io::Result<()> {
        let folder = self.folder(version);
        for (from, to) in [(LAUNCHER, PROGRAM), (UNINSTALLER, UNINSTALLER)] {
            let Ok(new) = fs::read(folder.join(from)) else {
                continue;
            };
            let to = self.root.join(to);
            if fs::read(&to).is_ok_and(|old| old == new) {
                continue;
            }
            // Windows can rename a program that runs, but not replace it.
            let old = to.with_extension("old");
            let _ = fs::remove_file(&old);
            let has_old = cfg!(windows) && fs::rename(&to, &old).is_ok();
            let is_done = replace(&to, &new).and_then(|()| make_executable(&to));
            if is_done.is_err() && has_old {
                let _ = fs::rename(&old, &to);
            }
            is_done?;
            let _ = fs::remove_file(old);
        }
        Ok(())
    }

    /// Whether a path leads to the browser of one version, there or not, instead of to the launcher.
    #[cfg(any(windows, test))]
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn is_of_one_version(&self, program: &Path) -> bool {
        let lower = |path: &Path| PathBuf::from(path.as_os_str().to_ascii_lowercase());
        let program = lower(program);
        let rest = program.strip_prefix(lower(&self.versions()));
        let name = rest.ok().and_then(|rest| rest.file_name());
        name.is_some_and(|name| name == PROGRAM) && program != lower(&self.launcher())
    }

    /// Whether `program` is the one that starts the current version.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn is_launcher(&self, program: &Path) -> bool {
        program
            .as_os_str()
            .eq_ignore_ascii_case(self.launcher().as_os_str())
    }

    /// Removes what is not needed any more. What still runs goes another time.
    pub fn clean_up(&self) {
        // A version that is being put in place is not the current one yet.
        let Some(_lock) = self.begin_update() else {
            return;
        };
        let state = self.state();
        let kept = [state.current, state.previous];
        for version in self.installed() {
            if !kept.contains(&Some(version.clone())) {
                let _ = self.retire(&version);
            }
        }
        for entry in fs::read_dir(self.versions())
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = entry.file_name();
            let is_rest = |start| name.to_string_lossy().starts_with(start);
            if is_rest(PARTIAL) || is_rest(REMOVED) {
                let _ = remove(&entry.path());
            }
        }
    }

    /// Takes a version away, unless it is running.
    fn retire(&self, version: &Version) -> io::Result<()> {
        let folder = self.folder(version);
        let lock = open_lock(&folder.join(IN_USE))?;
        lock.try_lock()?;
        // Windows does not rename folders with open files.
        drop(lock);
        let removed = self.versions().join(format!("{REMOVED}{version}"));
        remove(&removed)?;
        // First, so that nothing is left that looks whole.
        fs::rename(folder, &removed)?;
        remove(&removed)
    }

    // Removing

    /// Removes the installation, and nothing else that is in its folder. Fails without having
    /// changed anything if the browser is running.
    pub fn remove(&self) -> io::Result<()> {
        if !self.root.join(STATE).is_file() {
            return Err(io::Error::other("Sanderling is not installed there"));
        }
        for version in self.installed() {
            open_lock(&self.folder(&version).join(IN_USE))?.try_lock()?;
        }
        remove(&self.versions())?;
        for name in [
            PROGRAM,
            UNINSTALLER,
            "sanderling.old",
            "uninstall.old",
            STATE,
            STATE_LOCK,
            UPDATE_LOCK,
        ] {
            let path = self.root.join(name);
            // The uninstaller that is there may still be ending.
            match retry(|| fs::remove_file(&path)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        // It stays if somebody has put something else in it.
        let _ = fs::remove_dir(&self.root);
        Ok(())
    }
}

/// Takes `--reopen FILE` out of the arguments of a pin. The browser passes it once, when it restarts
/// for an update, and a pin that is made then keeps it. None if it is not there.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn without_reopening(arguments: &str) -> Option<String> {
    const OPTION: &str = "--reopen";
    let (before, rest) = arguments.split_once(OPTION)?;
    let is_whole = before.is_empty() || before.ends_with(' ');
    let file = rest.strip_prefix(' ').filter(|_| is_whole)?.trim_start();
    let after = match file.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"').map_or("", |(_, after)| after),
        None => file.split_once(' ').map_or("", |(_, after)| after),
    };
    Some(
        format!("{before}{}", after.trim_start())
            .trim_end()
            .to_owned(),
    )
}

/// Unpacks a compressed tar file into a new folder.
pub fn unpack(package: impl Read, folder: &Path) -> io::Result<()> {
    let content = ruzstd::decoding::StreamingDecoder::new(package).map_err(io::Error::other)?;
    let mut archive = tar::Archive::new(content);
    fs::create_dir_all(folder)?;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let is_inside = path.components().all(|part| match part {
            Component::Normal(name) => is_plain(name),
            Component::CurDir => true,
            _ => false,
        });
        if !is_inside {
            return Err(io::Error::other(format!(
                "{} is not a place in the package",
                path.display()
            )));
        }
        let to = folder.join(&path);
        match entry.header().entry_type() {
            EntryType::Directory => fs::create_dir_all(to)?,
            EntryType::Regular => {
                if let Some(parent) = to.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut file = File::create_new(&to)?;
                io::copy(&mut entry, &mut file)?;
                // A computer that loses its power must not end up with an empty browser.
                file.sync_all()?;
                if entry.header().mode()? & 0o111 != 0 {
                    make_executable(&to)?;
                }
            }
            // Links could lead out of the folder.
            other => {
                return Err(io::Error::other(format!(
                    "{} is a {other:?}",
                    path.display()
                )));
            }
        }
    }
    Ok(())
}

/// Whether Windows, too, takes a name for that of a file and nothing else.
fn is_plain(name: &OsStr) -> bool {
    name.to_str()
        .is_some_and(|name| !name.contains([':', '\\']) && !name.ends_with(['.', ' ']))
}

/// Does not empty the file, which fails on Windows while somebody else has locked it.
pub(crate) fn open_lock(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.write(true).create(true).truncate(false).open(path)
}

/// Writes a file so that there is always a whole one, the old or the new.
fn replace(path: &Path, content: &[u8]) -> io::Result<()> {
    let new = path.with_extension("new");
    let mut file = File::create(&new)?;
    file.write_all(content)?;
    file.sync_all()?;
    drop(file);
    rename(&new, path)
}

fn rename(from: &Path, to: &Path) -> io::Result<()> {
    retry(|| fs::rename(from, to))
}

/// Tries again for a while, because virus scanners open files that have just been written.
fn retry(mut action: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let mut tries = if cfg!(windows) { 50 } else { 0 };
    loop {
        match action() {
            Err(error) if tries > 0 && error.kind() == io::ErrorKind::PermissionDenied => {
                tries -= 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            result => return result,
        }
    }
}

/// Removes a folder, which does not have to be there.
pub(crate) fn remove(folder: &Path) -> io::Result<()> {
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(unix)]
pub(crate) fn make_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
pub(crate) fn make_executable(_: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::without_reopening;

    #[test]
    fn only_the_restart_leaves_the_arguments() {
        let without = |arguments| without_reopening(arguments);
        assert_eq!(without(r#"--reopen "C:\a b\1.json""#).unwrap(), "");
        assert_eq!(
            without(r"--reopen C:\a\1.json --private").unwrap(),
            "--private"
        );
        let between = r#"--left-monitor --reopen "C:\a b\1.json" --private"#;
        assert_eq!(without(between).unwrap(), "--left-monitor --private");
        for other in [
            "",
            "--private",
            "--reopened x",
            "https://a.test/?--reopen x",
        ] {
            assert_eq!(without(other), None, "{other}");
        }
    }
}
