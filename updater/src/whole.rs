//! Copies of Sanderling that are one thing, which is replaced as a whole: the AppImage on Linux, a
//! single file, and `Sanderling.app` on macOS, a folder that is signed as one.
//!
//! No launcher stands before them, so the browser does its part when it starts. It counts the
//! starts of a new version that did not go well, and puts the one before back after three. What
//! this needs is in a folder of its own among the browser's files, one for each copy:
//!
//! ```text
//! state.json      as in install.rs
//! place           where the copy is
//! previous        the version before, until the new one has started well
//! next            on macOS, the new version, until the browser ends
//! ```
//!
//! What runs from an AppImage goes on running when the file is replaced. On macOS the browser
//! starts its pages from the app, and those of another version would not understand it. So there
//! the new one takes its place when nothing runs any more.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use semver::Version;

use crate::announcement::{FOR_ARM, Package, SYSTEM, is_translated, sha256};
use crate::install::{
    IN_USE, Installation, MOST_TRIES, State, make_executable, open_lock, remove, unpack,
};

/// Prints the version and ends. A new one has to do this before it takes the place of the old
/// one, so it can never be left out.
pub const VERSION_OPTION: &str = "--version";
/// What the AppImages are called in announcements, each only for its kind of processor.
pub const APPIMAGE_X64: &str = "linux-x64-appimage";
pub const APPIMAGE_ARM64: &str = "linux-arm64-appimage";

const PLACE: &str = "place";
const PREVIOUS: &str = "previous";
const NEXT: &str = "next";
const PARTIAL: &str = "partial";
const FAILED: &str = "failed";
/// The AppImage has to be mounted, and macOS looks at a program closely the first time.
const LONGEST_START: Duration = Duration::from_secs(90);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    AppImage,
    Bundle,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Whole {
    kind: Kind,
    /// The file or the bundle.
    place: PathBuf,
}

/// The AppImage that this program runs from, if it does.
pub fn appimage(program: &Path) -> Option<PathBuf> {
    // Another AppImage, such as a terminal, passes these on to what it starts.
    let folder = std::env::var_os("APPDIR").filter(|folder| !folder.is_empty())?;
    let is_inside = program.starts_with(folder);
    let file = std::env::var_os("APPIMAGE").filter(|_| is_inside)?;
    Some(file.into())
}

/// The bundle that a program is in, as in `Sanderling.app/Contents/MacOS/sanderling`.
pub fn bundle(program: &Path) -> Option<PathBuf> {
    let bundle = program.ancestors().nth(3)?;
    (bundle.extension()? == "app" && program.parent()?.ends_with("Contents/MacOS"))
        .then(|| bundle.to_owned())
}

/// What `begin` says to do.
#[derive(Debug, PartialEq)]
enum Start {
    GoOn,
    GoBack,
    Apply,
}

impl Installation {
    /// The copy that a program is part of. `files` is the folder of the browser's own files.
    pub fn whole(program: &Path, files: &Path) -> Option<Self> {
        if cfg!(windows) {
            None
        } else if cfg!(target_os = "macos") {
            Some(Self::of_bundle(bundle(program)?, files))
        } else {
            Some(Self::of_appimage(appimage(program)?, files))
        }
    }

    pub fn of_appimage(file: PathBuf, files: &Path) -> Self {
        Self::of_whole(Kind::AppImage, file, files)
    }

    pub fn of_bundle(bundle: PathBuf, files: &Path) -> Self {
        Self::of_whole(Kind::Bundle, bundle, files)
    }

    fn of_whole(kind: Kind, place: PathBuf, files: &Path) -> Self {
        // A link to it stays one.
        let place = fs::canonicalize(&place).unwrap_or(place);
        let name = sha256(place.as_os_str().as_encoded_bytes());
        let root = files.join("updates").join(&name[..16]);
        Self {
            root,
            whole: Some(Whole { kind, place }),
        }
    }

    pub fn is_whole(&self) -> bool {
        self.whole.is_some()
    }

    /// Whether this user may put another version in its place.
    pub fn is_replaceable(&self) -> bool {
        let Some(whole) = &self.whole else {
            return true;
        };
        // A disk image, or an app that macOS runs from a copy because it was never moved.
        whole.place.parent().is_some_and(may_write)
            && (whole.kind == Kind::AppImage || may_write(&whole.place))
    }

    /// What announcements call the package for it.
    pub fn system(&self) -> &'static str {
        match &self.whole {
            Some(whole) if whole.kind == Kind::AppImage => match SYSTEM {
                "linux-x64" => APPIMAGE_X64,
                "linux-arm64" => APPIMAGE_ARM64,
                _ => SYSTEM,
            },
            _ => SYSTEM,
        }
    }

    /// The one of an announcement's packages that is for it. On an ARM computer the version for x64
    /// takes the one for ARM, if there is one: Windows can translate it, but its pages do not start
    /// in the sandbox then, and on a Mac it is slower, as long as macOS translates at all.
    pub fn package<'a>(&self, packages: &'a BTreeMap<String, Package>) -> Option<&'a Package> {
        self.package_on(packages, is_translated())
    }

    /// As [`Self::package`], `is_translated` or not.
    pub fn package_on<'a>(
        &self,
        packages: &'a BTreeMap<String, Package>,
        is_translated: bool,
    ) -> Option<&'a Package> {
        let better = is_translated.then(|| packages.get(FOR_ARM)).flatten();
        better.or_else(|| packages.get(self.system()))
    }

    /// The program of the version that is in place.
    fn program(whole: &Whole) -> PathBuf {
        match whole.kind {
            Kind::AppImage => whole.place.clone(),
            Kind::Bundle => whole.place.join("Contents/MacOS").join(crate::PROGRAM),
        }
    }

    /// Starts the version that is current, once this one has ended.
    pub fn restart(&self) -> Command {
        match &self.whole {
            None => Command::new(self.launcher()),
            Some(Whole {
                kind: Kind::AppImage,
                place,
            }) => on_its_own(Command::new(place)),
            // As the system starts it, so that it is an app of its own.
            Some(Whole { place, .. }) => {
                let mut command = Command::new("/usr/bin/open");
                command.arg("-n").arg(place).arg("--args");
                on_its_own(command)
            }
        }
    }

    /// Has to be called first by each start of the browser, `own` being its version. If it returns
    /// a program, that has to run instead of this one, with the same arguments.
    pub fn begin(&self, own: &Version) -> io::Result<Option<PathBuf>> {
        let Some(whole) = &self.whole else {
            return Ok(None);
        };
        fs::create_dir_all(&self.root)?;
        fs::write(
            self.root.join(PLACE),
            whole.place.as_os_str().as_encoded_bytes(),
        )?;
        let start = self.change(|state| {
            if state.current.as_ref() != Some(own) {
                if state.current.as_ref() > Some(own) && self.work(whole).join(NEXT).is_dir() {
                    return Start::Apply;
                }
                // Somebody has put it there by hand.
                *state = State {
                    current: Some(own.clone()),
                    is_proven: true,
                    checked: state.checked,
                    oldest_safe: state.oldest_safe.take(),
                    failed: state.failed.take(),
                    ..State::default()
                };
                return Start::GoOn;
            }
            if state.is_proven {
                return Start::GoOn;
            }
            if state.tries >= MOST_TRIES && self.can_go_back(state) {
                return Start::GoBack;
            }
            state.tries = state.tries.saturating_add(1);
            Start::GoOn
        })?;
        let has_changed = match start {
            Start::GoOn => false,
            Start::Apply => self.apply()?,
            Start::GoBack => {
                // The other way round, a crash in between would leave this one with no way back.
                if whole.kind == Kind::Bundle {
                    make_private(&self.work(whole))?;
                }
                self.put_back(whole)?;
                self.change(State::went_back)?;
                true
            }
        };
        Ok(has_changed.then(|| Self::program(whole)))
    }

    fn put_back(&self, whole: &Whole) -> io::Result<()> {
        let work = self.work(whole);
        let previous = work.join(PREVIOUS);
        match whole.kind {
            Kind::AppImage => {
                let new = beside(&whole.place);
                copy(&mut File::open(previous)?, &new, &whole.place)?;
                fs::rename(new, &whole.place)
            }
            Kind::Bundle => swap(&whole.place, &previous, &work.join(FAILED)),
        }
    }

    /// Where versions wait. They are moved to their place in one step, which only works on the
    /// same disk.
    fn work(&self, whole: &Whole) -> PathBuf {
        match whole.place.parent() {
            Some(folder) if whole.kind == Kind::Bundle && !is_same_disk(folder, &self.root) => {
                folder.join(".Sanderling updates")
            }
            _ => self.root.clone(),
        }
    }

    /// Whether the version that is current is there, for the next start.
    pub(crate) fn has_next(&self, whole: &Whole) -> bool {
        whole.kind == Kind::AppImage || self.work(whole).join(NEXT).is_dir()
    }

    pub(crate) fn has_previous(&self, whole: &Whole) -> bool {
        self.work(whole).join(PREVIOUS).exists()
    }

    /// Checks a version and puts it in its place, or keeps it until the browser ends.
    pub(crate) fn install_whole(
        &self,
        whole: &Whole,
        version: &Version,
        mut package: impl Read,
    ) -> io::Result<()> {
        fs::create_dir_all(&self.root)?;
        let work = self.work(whole);
        match whole.kind {
            Kind::AppImage => {
                let new = beside(&whole.place);
                let result = copy(&mut package, &new, &whole.place)
                    .and_then(|()| starts(&new, version))
                    .and_then(|()| {
                        // One that never started well is nothing to go back to.
                        let state = self.state();
                        if state.is_proven || !self.has_previous(whole) {
                            let previous = work.join(PREVIOUS);
                            let partial = work.join(PARTIAL);
                            copy(&mut File::open(&whole.place)?, &partial, &whole.place)?;
                            fs::rename(partial, previous)?;
                        }
                        fs::rename(&new, &whole.place)
                    });
                if result.is_err() {
                    let _ = fs::remove_file(new);
                }
                result
            }
            Kind::Bundle => {
                make_private(&work)?;
                let partial = work.join(PARTIAL);
                remove(&partial)?;
                let result = unpack(package, &partial).and_then(|()| {
                    // Not by the name that the user may have given it.
                    let new = partial.join("Sanderling.app");
                    let program = new.join("Contents/MacOS").join(crate::PROGRAM);
                    is_signed(&new)?;
                    starts(&program, version)?;
                    let next = work.join(NEXT);
                    remove(&next)?;
                    // Without the ending, so that the system does not take it for one more app.
                    fs::rename(new, next)
                });
                let _ = remove(&partial);
                result
            }
        }
    }

    /// Puts the version that waits in its place, unless a browser still runs from there. Returns
    /// whether it did. Only on macOS is there ever one.
    pub fn apply(&self) -> io::Result<bool> {
        let Some(whole) = self
            .whole
            .as_ref()
            .filter(|whole| whole.kind == Kind::Bundle)
        else {
            return Ok(false);
        };
        let work = self.work(whole);
        let next = work.join(NEXT);
        if !next.is_dir() {
            return Ok(false);
        }
        make_private(&work)?;
        let Some(_lock) = self.begin_update() else {
            return Ok(false);
        };
        let in_use = open_lock(&self.root.join(IN_USE))?;
        if in_use.try_lock().is_err() {
            return Ok(false);
        }
        swap(&whole.place, &next, &work.join(PREVIOUS))?;
        Ok(true)
    }

    /// Once the current version has started well.
    pub(crate) fn clean_up_whole(&self, whole: &Whole) {
        let Some(_lock) = self.begin_update() else {
            return;
        };
        let work = self.work(whole);
        for name in [PREVIOUS, PARTIAL, NEXT, FAILED] {
            let path = work.join(name);
            let _ = if path.is_dir() {
                remove(&path)
            } else {
                fs::remove_file(path)
            };
        }
        if work != self.root {
            let _ = fs::remove_dir(work);
        }
        if whole.kind == Kind::AppImage {
            let _ = fs::remove_file(beside(&whole.place));
        }
        // Those of copies that are gone.
        let all = self.root.parent().and_then(|folder| folder.read_dir().ok());
        for entry in all.into_iter().flatten().flatten() {
            let folder = entry.path();
            let Ok(place) = fs::read(folder.join(PLACE)) else {
                continue;
            };
            let place = String::from_utf8_lossy(&place);
            // It may be on a disk that is not there now, whose folder is gone too.
            let place = Path::new(place.as_ref());
            if folder != self.root && !place.exists() && place.parent().is_some_and(Path::exists) {
                let _ = remove(&folder);
            }
        }
    }
}

/// Where a new file waits that takes the place of another. Next to it, because only then that
/// happens in one step.
fn beside(place: &Path) -> PathBuf {
    let name = place.file_name().unwrap_or_default().to_string_lossy();
    place.with_file_name(format!(".{name}.update"))
}

/// Writes a new program, for the same users as another one.
fn copy(from: &mut impl Read, to: &Path, like: &Path) -> io::Result<()> {
    let _ = fs::remove_file(to);
    let mut file = File::create_new(to)?;
    io::copy(from, &mut file)?;
    // A computer that loses its power must not end up with an empty browser.
    file.sync_all()?;
    drop(file);
    match fs::metadata(like) {
        Ok(like) => fs::set_permissions(to, like.permissions()),
        Err(_) => make_executable(to),
    }
}

/// Puts a folder in the place of another, which is kept.
fn swap(place: &Path, new: &Path, old: &Path) -> io::Result<()> {
    remove(old)?;
    // In one step, so that there is an app at every moment, even if the power goes.
    if exchange(place, new).is_ok() {
        return fs::rename(new, old);
    }
    // Not every disk can do that.
    fs::rename(place, old)?;
    fs::rename(new, place).inspect_err(|_| {
        let _ = fs::rename(old, place);
    })
}

#[cfg(unix)]
fn exchange(one: &Path, other: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let [one, other] = [one, other].map(|path| std::ffi::CString::new(path.as_os_str().as_bytes()));
    let (one, other) = (one?, other?);
    // SAFETY: both are strings that end with a zero, and nothing keeps them.
    #[cfg(target_os = "macos")]
    let result = unsafe { libc::renamex_np(one.as_ptr(), other.as_ptr(), libc::RENAME_SWAP) };
    // SAFETY: as above.
    #[cfg(not(target_os = "macos"))]
    let result = unsafe {
        let here = libc::AT_FDCWD;
        libc::syscall(
            libc::SYS_renameat2,
            here,
            one.as_ptr(),
            here,
            other.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    match result {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(not(unix))]
fn exchange(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Makes a folder that only this user can look into and change. Where it is, others may be able
/// to write.
#[cfg(unix)]
fn make_private(folder: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    match fs::DirBuilder::new().mode(0o700).create(folder) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    // Not through a link.
    let data = fs::symlink_metadata(folder)?;
    // SAFETY: this only asks who the user is.
    if !data.is_dir() || data.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::other(format!(
            "{} belongs to somebody else",
            folder.display()
        )));
    }
    fs::set_permissions(folder, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn make_private(folder: &Path) -> io::Result<()> {
    fs::create_dir_all(folder)
}

/// Another version must not take over what this process has from being an AppImage or a browser.
/// It would keep the old AppImage mounted, whose files are open here. The signals that ask to end
/// are held back here, and what mounts an AppImage would stay for ever, as it is ended by one.
#[cfg(unix)]
pub fn on_its_own(mut command: Command) -> Command {
    use std::os::unix::process::CommandExt;
    // SAFETY: all of these may be called between fork and exec, and the set is made before it is
    // used.
    unsafe {
        command.pre_exec(|| {
            // It closes them once the program starts. Older systems cannot do it, and then the
            // old one stays mounted for longer.
            #[cfg(target_os = "linux")]
            libc::syscall(
                libc::SYS_close_range,
                3,
                libc::c_uint::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            );
            let mut none = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            match libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut()) {
                0 => Ok(()),
                _ => Err(io::Error::last_os_error()),
            }
        });
    }
    command
}

#[cfg(not(unix))]
pub fn on_its_own(command: Command) -> Command {
    command
}

/// Whether a program runs on this computer and is the version it should be. It could need a newer
/// system, and then nobody would be left to put the old one back.
fn starts(program: &Path, version: &Version) -> io::Result<()> {
    let begin = Instant::now();
    let mut child = loop {
        let started = on_its_own(Command::new(program))
            .arg(VERSION_OPTION)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        match started {
            // Another thread that starts a process at this moment has the file open for writing.
            Err(error)
                if error.kind() == io::ErrorKind::ExecutableFileBusy
                    && begin.elapsed() < Duration::from_secs(5) =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            result => break result?,
        }
    };
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if begin.elapsed() > LONGEST_START {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("the new version does not start here"));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut text = String::new();
    if let Some(output) = child.stdout.take().filter(|_| status.success()) {
        // One line, as what mounts an AppImage keeps it open for longer.
        BufReader::new(output.take(200)).read_line(&mut text)?;
    }
    let is_right = text.split_whitespace().last() == Some(version.to_string().as_str());
    if !status.success() || !is_right {
        return Err(io::Error::other(format!(
            "the new version does not start here: {status}"
        )));
    }
    Ok(())
}

/// Whether macOS would let the bundle run. That it is ours was checked before.
fn is_signed(bundle: &Path) -> io::Result<()> {
    if cfg!(not(target_os = "macos")) {
        return Ok(());
    }
    let status = Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict"])
        .arg(bundle)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("the new version is damaged"))
    }
}

#[cfg(unix)]
fn is_same_disk(one: &Path, other: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let disk = |path: &Path| fs::metadata(path).map(|data| data.dev()).ok();
    disk(one) == disk(other)
}

#[cfg(not(unix))]
fn is_same_disk(_: &Path, _: &Path) -> bool {
    true
}

#[cfg(unix)]
fn may_write(folder: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(folder.as_os_str().as_bytes())
        // SAFETY: it is a string that ends with a zero, and nothing keeps it.
        .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0)
}

#[cfg(not(unix))]
fn may_write(_: &Path) -> bool {
    false
}
