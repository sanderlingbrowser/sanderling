//! Looks for new versions of the browser and puts them in place while it runs.
//!
//! What is asked for is the same for everybody, and says nothing about who asks: one small
//! signed file, and the package if there is a new version. updater/README.md has the whole story.

use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime};

use sanderling_updater::PROGRAM;
use sanderling_updater::Version;
use sanderling_updater::announcement::{LONGEST, SYSTEM, Source, now};
use sanderling_updater::install::Installation;
use servo::{Downloader, EventLoopWaker};
use url::Url;

/// How long the browser has to run before its version counts as one that works.
const PROVEN_AFTER: Duration = Duration::from_secs(10);
/// So that pages come first when the browser starts.
const START_DELAY: Duration = Duration::from_secs(60);
const CHECK_EVERY: Duration = Duration::from_secs(4 * 3600);
/// How long to wait after a failure.
const RETRY_AFTER: Duration = Duration::from_secs(30 * 60);
/// How often to look at the clock, which goes on while the computer sleeps and timers do not.
const TICK: Duration = Duration::from_secs(60);
/// A tick that took this long means that the computer has slept.
const SLEPT: Duration = Duration::from_secs(10 * 60);
/// After this long without news, in seconds, somebody may be keeping updates away.
const BLOCKED_AFTER: u64 = 30 * 24 * 3600;

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Status {
    /// There is no news yet, or this is the newest.
    #[default]
    Quiet,
    Checking,
    Fetching(Version),
    /// In place, and used from the next start on.
    Ready {
        version: Version,
        is_urgent: bool,
    },
    Failed,
}

pub struct Updates {
    installation: Installation,
    version: Version,
    is_possible: bool,
    shared: Arc<Shared>,
    /// Keeps the files of this version from being cleaned up.
    _in_use: Option<File>,
}

struct Shared {
    status: Mutex<Status>,
    has_changed: AtomicBool,
    is_on: AtomicBool,
    is_blocked: AtomicBool,
    /// Whether the user wants to know now.
    is_asked: Mutex<bool>,
    asked: Condvar,
    waker: Mutex<Box<dyn EventLoopWaker>>,
}

/// What starts the current version. None if this copy was not put here by the setup program.
pub fn launcher() -> Option<PathBuf> {
    let (installation, _) = Installation::of(&std::env::current_exe().ok()?)?;
    Some(installation.launcher())
}

/// Tells the launcher that this start is no sign that the version is broken, although it ends
/// early or never says that it works.
pub fn was_no_try() {
    let program = std::env::current_exe().ok();
    if let Some((installation, version)) = program.as_deref().and_then(Installation::of) {
        let _ = installation.was_no_try(&version);
    }
}

/// Keeps the files of this version for as long as the returned file is open, for a process that
/// does not look for updates itself. None if this copy was not put here by the setup program.
pub fn hold() -> Option<File> {
    was_no_try();
    let (installation, version) = Installation::of(&std::env::current_exe().ok()?)?;
    #[cfg(windows)]
    sanderling_updater::windows::set_app_id();
    installation.hold(&version).ok()
}

impl Updates {
    /// Returns None if this copy was not put here by the setup program, or was built without
    /// keys.
    pub fn start(
        is_on: bool,
        downloader: Downloader,
        waker: Box<dyn EventLoopWaker>,
    ) -> Option<Self> {
        let (installation, version) = Installation::of(&std::env::current_exe().ok()?)?;
        #[cfg(windows)]
        sanderling_updater::windows::set_app_id();
        let shared = Arc::new(Shared {
            status: Mutex::default(),
            has_changed: AtomicBool::new(false),
            is_on: AtomicBool::new(is_on),
            is_blocked: AtomicBool::new(false),
            is_asked: Mutex::new(false),
            asked: Condvar::new(),
            waker: Mutex::new(waker),
        });
        let work = Work {
            installation: installation.clone(),
            version: version.clone(),
            shared: shared.clone(),
            downloader,
        };
        let source = Source::of_this_build();
        let is_possible = source.is_some();
        // Without the thread this version just stays.
        let _ = thread::Builder::new()
            .name("Updates".into())
            .spawn(move || work.run(source.as_ref()));
        Some(Self {
            _in_use: installation.hold(&version).ok(),
            installation,
            version,
            is_possible,
            shared,
        })
    }

    pub fn version(&self) -> &Version {
        &self.version
    }

    pub fn installation(&self) -> &Installation {
        &self.installation
    }

    pub fn status(&self) -> Status {
        lock(&self.shared.status).clone()
    }

    /// Whether it has been so long since the last news that something must be wrong.
    pub fn is_blocked(&self) -> bool {
        self.is_on() && self.shared.is_blocked.load(Ordering::Relaxed)
    }

    /// Whether this build knows whose updates to accept.
    pub fn is_possible(&self) -> bool {
        self.is_possible
    }

    pub fn take_changed(&self) -> bool {
        self.shared.has_changed.swap(false, Ordering::AcqRel)
    }

    pub fn is_on(&self) -> bool {
        self.shared.is_on.load(Ordering::Relaxed)
    }

    pub fn turn(&self, is_on: bool) {
        self.shared.is_on.store(is_on, Ordering::Relaxed);
    }

    /// Looks for a new version right away.
    pub fn check(&self) {
        *lock(&self.shared.is_asked) = true;
        self.shared.asked.notify_one();
    }
}

impl Drop for Updates {
    fn drop(&mut self) {
        // It has come to a regular end, however short it was.
        let _ = self.installation.has_started(&self.version);
    }
}

struct Work {
    installation: Installation,
    version: Version,
    shared: Arc<Shared>,
    downloader: Downloader,
}

impl Work {
    fn run(&self, source: Option<&Source>) {
        thread::sleep(PROVEN_AFTER);
        let result = self.installation.has_started(&self.version);
        #[cfg(windows)]
        let result = result.and_then(|()| {
            sanderling_updater::windows::register(&self.installation, &self.version)
                .map_err(std::io::Error::other)
        });
        if let Err(error) = result {
            eprintln!("sanderling: could not finish the last update: {error}");
        }
        let Some(source) = source else { return };
        self.wait(START_DELAY);
        loop {
            let is_done = self
                .shared
                .is_on
                .load(Ordering::Relaxed)
                .then(|| self.look(source));
            let pause = match is_done {
                Some(false) => RETRY_AFTER,
                _ => CHECK_EVERY,
            };
            // The clock can be set back too, which counts as no time.
            let checked = SystemTime::now();
            loop {
                let before = SystemTime::now();
                let is_asked = self.wait(TICK);
                let has_slept = before.elapsed().is_ok_and(|time| time > SLEPT);
                if is_asked || has_slept || checked.elapsed().is_ok_and(|time| time >= pause) {
                    break;
                }
            }
        }
    }

    /// Returns whether the user wants to know now.
    fn wait(&self, time: Duration) -> bool {
        let is_asked = lock(&self.shared.is_asked);
        let waited = self
            .shared
            .asked
            .wait_timeout_while(is_asked, time, |is_asked| !*is_asked);
        let (mut is_asked, _) = waited.unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *is_asked)
    }

    fn set(&self, status: Status) {
        *lock(&self.shared.status) = status;
        self.shared.has_changed.store(true, Ordering::Release);
        lock(&self.shared.waker).wake();
    }

    /// Returns whether it went well.
    fn look(&self, source: &Source) -> bool {
        self.set(Status::Checking);
        let result = self.update(source);
        let is_done = result.is_ok();
        let checked = self.installation.state().checked;
        let is_blocked = checked.is_some_and(|time| now().saturating_sub(time) > BLOCKED_AFTER);
        self.shared.is_blocked.store(is_blocked, Ordering::Relaxed);
        self.set(result.unwrap_or_else(|error| {
            eprintln!("sanderling: updates: {error}");
            Status::Failed
        }));
        is_done
    }

    fn update(&self, source: &Source) -> Result<Status, String> {
        let text = self.get(&source.address, LONGEST)?;
        let news = source.read(&text)?;
        let explain = |error: std::io::Error| error.to_string();
        self.installation.has_read(&news).map_err(explain)?;
        // Another window may be at it, and has the result ready some time later.
        let _lock = self
            .installation
            .begin_update()
            .ok_or("another window is updating already")?;
        if self.installation.wants(&news.version)
            && let Some(package) = news.packages.get(SYSTEM)
        {
            if !package.is_sound() {
                return Err("the package cannot be fetched safely".into());
            }
            self.set(Status::Fetching(news.version.clone()));
            let content = self.get(&package.url, package.size as usize)?;
            if !package.is(&content) {
                return Err("the package is not the one that was signed".into());
            }
            self.installation
                .install(&news.version, content.as_slice())
                .map_err(explain)?;
        }
        // Also if another window has put it there.
        let current = self.installation.state().current;
        let is_there = |version: &Version| {
            *version > self.version && self.installation.folder(version).join(PROGRAM).is_file()
        };
        Ok(match current.filter(is_there) {
            Some(version) => Status::Ready {
                is_urgent: news.is_urgent || self.version < news.oldest_safe,
                version,
            },
            None => Status::Quiet,
        })
    }

    fn get(&self, address: &str, longest: usize) -> Result<Vec<u8>, String> {
        let url = Url::parse(address).map_err(|error| error.to_string())?;
        let content = self.downloader.get(url, longest);
        content.ok_or_else(|| format!("{address} did not arrive whole"))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
