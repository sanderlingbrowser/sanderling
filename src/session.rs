//! The tabs that are open, kept on disk so that they can come back.
//!
//! Every window of the browser has a file of its own in the folder `sessions`, and holds a lock
//! next to it for as long as it is open. A file whose lock is free is from a browser that has
//! crashed, or that was ended from outside. When the last window closes, its tabs go to
//! `last.json`, together with those of windows that close at the same time.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use url::Url;

const LAST: &str = "last.json";
/// How long after a change the file is written. Pages that load change a lot at once.
const DELAY: Duration = Duration::from_secs(2);
/// More would take long to read, and nobody finds anything in them.
const MOST_TABS: usize = 1000;
const MOST_WINDOWS: usize = 50;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Saved {
    pub tabs: Vec<SavedTab>,
    pub active: usize,
    /// The other windows that were open at the same time. They have none of their own.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub others: Vec<Saved>,
}

impl Saved {
    /// Puts windows together that were open at the same time. None if none of them had tabs.
    pub fn join(windows: impl IntoIterator<Item = Self>) -> Option<Self> {
        let mut windows = windows.into_iter().filter(|window| !window.tabs.is_empty());
        let mut first = windows.next()?;
        first.others.extend(windows);
        Some(first)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct SavedTab {
    pub url: Url,
    #[serde(default)]
    pub title: String,
}

pub struct Session {
    folder: PathBuf,
    /// This window's own file.
    path: PathBuf,
    lock_path: PathBuf,
    lock: Option<File>,
    saved: Saved,
    due: Option<Instant>,
    /// None once the window closes.
    writer: Option<(Sender<Vec<u8>>, JoinHandle<()>)>,
}

impl Session {
    /// Also returns whether the browser ended before it could close, in which case `take_last` has
    /// what was open.
    pub fn open(folder: PathBuf) -> io::Result<(Self, bool)> {
        fs::create_dir_all(&folder)?;
        let left = take_left_behind(&folder);
        if let Some(left) = &left {
            write(&folder.join(LAST), &to_json(left))?;
        }
        let time = SystemTime::now().duration_since(UNIX_EPOCH);
        let time = time.map_or(0, |time| time.as_millis());
        // Windows can open in the same millisecond.
        let mut number = 0;
        let mut lock_path;
        loop {
            lock_path = folder.join(format!("{time}-{}-{number}.lock", std::process::id()));
            if !lock_path.exists() {
                break;
            }
            number += 1;
        }
        let lock = File::create_new(&lock_path)?;
        lock.lock()?;
        let path = lock_path.with_extension("json");
        let (sender, receiver) = channel::<Vec<u8>>();
        let target = path.clone();
        let writer = thread::spawn(move || {
            for json in receiver {
                if let Err(error) = write(&target, &json) {
                    eprintln!("sanderling: could not keep the open tabs: {error}");
                }
            }
        });
        let session = Self {
            folder,
            path,
            lock_path,
            lock: Some(lock),
            saved: Saved::default(),
            due: None,
            writer: Some((sender, writer)),
        };
        Ok((session, left.is_some()))
    }

    /// Something about the tabs may have changed.
    pub fn changed(&mut self) {
        self.due.get_or_insert_with(|| Instant::now() + DELAY);
    }

    /// Writes what has changed if it is time to. Returns when to come again.
    pub fn tick(&mut self, now: impl FnOnce() -> Saved) -> Option<Instant> {
        let due = self.due?;
        if due > Instant::now() {
            return Some(due);
        }
        self.due = None;
        self.save(now());
        None
    }

    fn save(&mut self, now: Saved) {
        // Without tabs the browser is closing, and those before are what someone wants back.
        if now == self.saved || now.tabs.is_empty() {
            return;
        }
        if let Some((writer, _)) = &self.writer {
            // This fails only if the thread has ended, which it does not before the window closes.
            let _ = writer.send(to_json(&now));
        }
        self.saved = now;
    }

    pub fn has_last(&self) -> bool {
        self.folder.join(LAST).is_file()
    }

    /// The tabs of the window that has closed last. They are given out only once.
    pub fn take_last(&self) -> Option<Saved> {
        let path = self.folder.join(LAST);
        let saved = read(&path)?;
        let _ = fs::remove_file(path);
        Some(saved)
    }

    /// The window closes. `others` are windows that close with it. None if there are windows that
    /// stay, and then this one is no longer part of what comes back.
    pub fn close(&mut self, now: Saved, others: Option<Vec<Saved>>) {
        // The page that was looked at can have changed a moment ago.
        self.save(now);
        let is_last = others.is_some();
        if let Some(others) = others.filter(|others| !others.is_empty()) {
            let windows = std::iter::once(self.saved.clone()).chain(others);
            if let Some(all) = Saved::join(windows) {
                self.save(all);
            }
        }
        if let Some((sender, writer)) = self.writer.take() {
            drop(sender);
            let _ = writer.join();
        }
        if !is_last {
            let _ = fs::remove_file(&self.path);
        } else if !self.saved.tabs.is_empty() {
            let _ = fs::rename(&self.path, self.folder.join(LAST));
        }
        // Windows does not remove files that are open.
        self.lock = None;
        let _ = fs::remove_file(&self.lock_path);
    }
}

/// Reads and removes the files of windows that no longer run.
fn take_left_behind(folder: &Path) -> Option<Saved> {
    let entries = folder.read_dir().into_iter().flatten().flatten();
    let mut locks: Vec<_> = entries
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "lock")
        })
        .collect();
    // Named after when they started.
    locks.sort();
    let mut windows = Vec::new();
    for lock_path in locks {
        let is_free = File::open(&lock_path).is_ok_and(|lock| lock.try_lock().is_ok());
        if !is_free {
            continue;
        }
        let path = lock_path.with_extension("json");
        windows.extend(read(&path));
        let _ = fs::remove_file(path);
        let _ = fs::remove_file(lock_path);
    }
    Saved::join(windows)
}

fn read(path: &Path) -> Option<Saved> {
    let mut saved: Saved = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    saved.tabs.truncate(MOST_TABS);
    saved.others.truncate(MOST_WINDOWS);
    for other in &mut saved.others {
        other.tabs.truncate(MOST_TABS);
        // One without tabs would close again.
        other.others.clear();
    }
    saved.others.retain(|other| !other.tabs.is_empty());
    (!saved.tabs.is_empty()).then_some(saved)
}

fn to_json(saved: &Saved) -> Vec<u8> {
    serde_json::to_vec(saved).unwrap_or_default()
}

/// Never leaves half a file behind.
fn write(path: &Path, json: &[u8]) -> io::Result<()> {
    let new = path.with_extension("new");
    fs::write(&new, json)?;
    fs::rename(new, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(address: &str) -> Saved {
        let url = Url::parse(address).unwrap();
        let title = "A page".into();
        Saved {
            tabs: vec![SavedTab { url, title }],
            ..Saved::default()
        }
    }

    #[test]
    fn closing_and_crashing() {
        let folder =
            std::env::temp_dir().join(format!("sanderling-session-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);

        let (mut first, has_crashed) = Session::open(folder.clone()).unwrap();
        assert!(!has_crashed && first.take_last().is_none());
        first.save(saved("https://a.example/"));
        first.close(Saved::default(), Some(Vec::new()));

        let (mut second, has_crashed) = Session::open(folder.clone()).unwrap();
        assert!(!has_crashed);
        assert_eq!(second.take_last(), Some(saved("https://a.example/")));
        assert_eq!(second.take_last(), None);

        second.save(saved("https://b.example/"));
        // Another window leaves those of one that still runs alone.
        let (mut third, has_crashed) = Session::open(folder.clone()).unwrap();
        assert!(!has_crashed);
        third.close(Saved::default(), Some(Vec::new()));

        // As if it had crashed, but after the file was written.
        let (sender, writer) = second.writer.take().unwrap();
        drop(sender);
        writer.join().unwrap();
        drop(second);
        let (mut fourth, has_crashed) = Session::open(folder.clone()).unwrap();
        assert!(has_crashed);
        assert_eq!(fourth.take_last(), Some(saved("https://b.example/")));
        fourth.close(Saved::default(), Some(Vec::new()));
        assert_eq!(folder.read_dir().unwrap().count(), 0);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn several_windows() {
        let folder =
            std::env::temp_dir().join(format!("sanderling-windows-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let [a, b, c] = [
            "https://a.example/",
            "https://b.example/",
            "https://c.example/",
        ]
        .map(saved);

        // One that closes before the others does not come back with them.
        let (mut first, _) = Session::open(folder.clone()).unwrap();
        let (mut second, has_crashed) = Session::open(folder.clone()).unwrap();
        assert!(!has_crashed);
        first.close(a.clone(), None);
        assert!(!second.has_last());
        second.close(b.clone(), Some(vec![c.clone(), Saved::default()]));
        let (mut third, _) = Session::open(folder.clone()).unwrap();
        let both = Saved {
            others: vec![c.clone()],
            ..b.clone()
        };
        assert_eq!(third.take_last(), Some(both));
        third.close(Saved::default(), Some(Vec::new()));

        // After a crash, each window comes back as one.
        let mut sessions = [a.clone(), b.clone()].map(|saved| {
            let (mut session, _) = Session::open(folder.clone()).unwrap();
            session.save(saved);
            session
        });
        for session in &mut sessions {
            let (sender, writer) = session.writer.take().unwrap();
            drop(sender);
            writer.join().unwrap();
        }
        drop(sessions);
        let (mut after, has_crashed) = Session::open(folder.clone()).unwrap();
        assert!(has_crashed);
        let windows = after.take_last().unwrap();
        assert_eq!(windows.tabs, a.tabs);
        assert_eq!(windows.others, [b]);
        after.close(Saved::default(), Some(Vec::new()));
        assert_eq!(folder.read_dir().unwrap().count(), 0);
        fs::remove_dir_all(folder).unwrap();
    }
}
