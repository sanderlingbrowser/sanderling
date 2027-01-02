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

use sanderling::whole_file;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::tab_color::TabColor;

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
    /// Whether the window still has tabs, also if none of them has anything to come back.
    #[serde(skip)]
    pub is_open: bool,
    /// Whether no page loads when the tabs open again, not even the one that was in front.
    #[serde(skip)]
    pub stays_asleep: bool,
}

impl Saved {
    /// Puts windows together that were open at the same time. None if none of them had tabs.
    pub fn join(windows: impl IntoIterator<Item = Self>) -> Option<Self> {
        let mut windows = windows.into_iter().filter(|window| !window.tabs.is_empty());
        let mut first = windows.next()?;
        first.others.extend(windows);
        Some(first)
    }

    /// The same tabs, in all windows, which only load once they are chosen.
    pub fn asleep(mut self) -> Self {
        self.others = self.others.into_iter().map(Self::asleep).collect();
        self.stays_asleep = true;
        self
    }

    /// Leaves only the pinned tabs or only the others. None if there are none of them.
    fn only(self, is_pinned: bool) -> Option<Self> {
        let mut windows = vec![self];
        let others = std::mem::take(&mut windows[0].others);
        windows.extend(others);
        for window in &mut windows {
            let before = window.tabs.iter().take(window.active);
            let active = before.filter(|tab| tab.is_pinned == is_pinned).count();
            window.tabs.retain(|tab| tab.is_pinned == is_pinned);
            window.active = active.min(window.tabs.len().saturating_sub(1));
        }
        Self::join(windows)
    }

    /// If nothing but pinned tabs was open, the others of the last time are still what someone wants
    /// back: they were offered, and nobody has answered. This adds them.
    fn with_unanswered(mut self, last: Option<Self>) -> Self {
        if self.clone().only(false).is_none()
            && let Some(last) = last.and_then(|last| last.only(false))
        {
            self.active = self.tabs.len() + last.active;
            self.tabs.extend(last.tabs);
            self.others.extend(last.others);
        }
        self
    }

    /// Returns whether there was a pinned tab.
    fn unpin(&mut self) -> bool {
        let tabs = self.tabs.iter_mut();
        let tabs = tabs.chain(self.others.iter_mut().flat_map(|other| &mut other.tabs));
        tabs.fold(false, |had, tab| {
            std::mem::take(&mut tab.is_pinned) || had
        })
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct SavedTab {
    pub url: Url,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<TabColor>,
    /// Older versions do not know this, and open the tab as an ordinary one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_pinned: bool,
}

pub struct Session {
    folder: PathBuf,
    /// This window's own file.
    path: PathBuf,
    lock_path: PathBuf,
    lock: Option<File>,
    saved: Saved,
    /// Whether this window has the pinned tabs of the last time.
    has_pinned: bool,
    due: Option<Instant>,
    /// None once the window closes.
    writer: Option<(Sender<Vec<u8>>, JoinHandle<()>)>,
}

impl Session {
    /// Also returns whether the browser ended before it could close, in which case `take_last` has
    /// what was open.
    pub fn open(folder: PathBuf) -> io::Result<(Self, bool)> {
        fs::create_dir_all(&folder)?;
        let (left, files) = left_behind(&folder);
        let has_crashed = left.is_some();
        if let Some(left) = left {
            let last = folder.join(LAST);
            write(&last, &to_json(&left.with_unanswered(read(&last))))?;
        }
        let last = folder.join(LAST);
        if sanderling_vault::seals()
            && last.is_file()
            && !sanderling_vault::is_sealed_file(&last)
            && let Some(saved) = read(&last)
        {
            // From before there was a key.
            write(&last, &to_json(&saved))?;
        }
        // Not earlier, or a crash right now could lose them.
        for file in files {
            let _ = fs::remove_file(file);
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
            has_pinned: false,
            due: None,
            writer: Some((sender, writer)),
        };
        Ok((session, has_crashed))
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
        if now.tabs.is_empty() {
            // Those before are what someone wants back. But a pinned one that was closed must not
            // come back by itself.
            if now.is_open {
                self.forget_pinned();
            }
            return;
        }
        if now == self.saved {
            return;
        }
        self.write(now);
    }

    fn write(&mut self, now: Saved) {
        if let Some((writer, _)) = &self.writer {
            // This fails only if the thread has ended, which it does not before the window closes.
            let _ = writer.send(to_json(&now));
        }
        self.saved = now;
    }

    fn forget_pinned(&mut self) {
        let path = self.folder.join(LAST);
        let mut saved = self.saved.clone();
        if saved.clone().only(true).is_some() {
            if self.has_pinned {
                saved = saved.with_unanswered(read(&path));
            }
            saved.unpin();
            self.write(saved);
        }
        if self.has_pinned
            && let Some(mut last) = read(&path)
            && last.unpin()
            && let Err(error) = write(&path, &to_json(&last))
        {
            eprintln!("sanderling: could not forget the pinned tabs: {error}");
        }
    }

    /// Whether `take_last` has anything.
    pub fn has_last(&self) -> bool {
        self.last().is_some()
    }

    fn last(&self) -> Option<Saved> {
        let last = read(&self.folder.join(LAST))?;
        if self.has_pinned { last.only(false) } else { Some(last) }
    }

    /// The tabs of the window that has closed last, without those that `pinned` has given out. They
    /// are given out only once.
    pub fn take_last(&self) -> Option<Saved> {
        let saved = self.last()?;
        let _ = fs::remove_file(self.folder.join(LAST));
        Some(saved)
    }

    /// The pinned tabs of the last time, which come back without being asked for. The file keeps
    /// them until this window has a file of its own, or a crash could lose them.
    pub fn pinned(&mut self) -> Vec<SavedTab> {
        self.has_pinned = true;
        let last = read(&self.folder.join(LAST)).and_then(|last| last.only(true));
        let Some(last) = last else { return Vec::new() };
        let others = last.others.into_iter().flat_map(|other| other.tabs);
        last.tabs.into_iter().chain(others).collect()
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
        if is_last && self.has_pinned && !self.saved.tabs.is_empty() {
            let last = read(&self.folder.join(LAST));
            self.save(self.saved.clone().with_unanswered(last));
        }
        if let Some((sender, writer)) = self.writer.take() {
            drop(sender);
            let _ = writer.join();
        }
        if !is_last {
            let _ = fs::remove_file(&self.path);
        } else if !self.saved.tabs.is_empty() {
            // While the key is locked there is no new file, and the last one stays.
            let _ = fs::rename(&self.path, self.folder.join(LAST));
        }
        // Windows does not remove files that are open.
        self.lock = None;
        let _ = fs::remove_file(&self.lock_path);
    }
}

/// Reads the files of windows that no longer run. Also returns the files, which can go then.
fn left_behind(folder: &Path) -> (Option<Saved>, Vec<PathBuf>) {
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
    let mut files = Vec::new();
    for lock_path in locks {
        let is_free = File::open(&lock_path).is_ok_and(|lock| lock.try_lock().is_ok());
        if !is_free {
            continue;
        }
        let path = lock_path.with_extension("json");
        if path.exists() && sanderling_vault::is_locked(&path) {
            // Another time.
            continue;
        }
        windows.extend(read(&path));
        files.extend([path, lock_path]);
    }
    (Saved::join(windows), files)
}

fn read(path: &Path) -> Option<Saved> {
    let mut saved: Saved = serde_json::from_slice(&sanderling_vault::read(path).ok()?).ok()?;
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
    whole_file::write(path, &sanderling_vault::seal(json)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(address: &str) -> Saved {
        let url = Url::parse(address).unwrap();
        let title = "A page".into();
        Saved {
            tabs: vec![SavedTab {
                url,
                title,
                color: None,
                is_pinned: false,
            }],
            ..Saved::default()
        }
    }

    #[test]
    fn all_windows_stay_asleep() {
        let mut two = saved("https://a.example/");
        two.others.push(saved("https://b.example/"));
        let json = to_json(&two);
        let two = two.asleep();
        assert!(two.stays_asleep && two.others[0].stays_asleep);
        // That is about this start, and not about the next one.
        assert_eq!(to_json(&two), json);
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
    fn pinned_tabs() {
        let folder =
            std::env::temp_dir().join(format!("sanderling-pinned-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let [a, b, c] = [
            "https://a.example/",
            "https://b.example/",
            "https://c.example/",
        ]
        .map(|address| saved(address).tabs.remove(0));
        let pin = |tab: &SavedTab| SavedTab {
            is_pinned: true,
            ..tab.clone()
        };
        let window = |tabs: &[SavedTab], active| Saved {
            tabs: tabs.to_vec(),
            active,
            is_open: true,
            ..Saved::default()
        };
        let empty = || window(&[], 0);
        let open = || Session::open(folder.clone()).unwrap().0;

        // Without any, all is as before.
        let mut session = open();
        assert!(session.pinned().is_empty() && !session.has_last());
        session.close(window(&[pin(&a), b.clone()], 1), Some(vec![window(&[pin(&c)], 0)]));

        // Those of all windows come back, and the rest only when asked for.
        let mut session = open();
        assert_eq!(session.pinned(), [pin(&a), pin(&c)]);
        assert!(session.has_last());
        // Nobody asks, and the rest is still there the next time.
        session.close(window(&[pin(&a), pin(&c)], 0), Some(Vec::new()));
        let mut session = open();
        assert_eq!(session.pinned(), [pin(&a), pin(&c)]);
        let rest = session.take_last().unwrap();
        assert_eq!((rest.tabs, rest.active), (vec![b.clone()], 0));
        assert!(rest.others.is_empty() && !session.has_last());

        // The last one is closed, and only an empty tab stays.
        session.save(window(&[pin(&a)], 0));
        session.close(empty(), Some(Vec::new()));
        let mut session = open();
        assert!(session.pinned().is_empty());
        assert_eq!(session.take_last().unwrap().tabs, [a.clone()]);
        session.close(window(&[pin(&a)], 0), Some(Vec::new()));

        // The same before anything was written.
        let mut session = open();
        assert_eq!(session.pinned(), [pin(&a)]);
        assert!(!session.has_last());
        session.close(empty(), Some(Vec::new()));
        let mut session = open();
        assert!(session.pinned().is_empty() && session.has_last());

        // The window closes with its last tab, which is what comes back.
        session.save(window(&[pin(&b)], 0));
        session.close(Saved::default(), Some(Vec::new()));
        let mut session = open();
        assert_eq!(session.pinned(), [pin(&b)]);
        session.close(Saved::default(), Some(Vec::new()));
        fs::remove_dir_all(folder).unwrap();

        // What the versions before have written, and what they read.
        let text = r#"{"tabs":[{"url":"https://a.example/","title":"A page"}],"active":0}"#;
        let old: Saved = serde_json::from_str(text).unwrap();
        assert_eq!(old.tabs, [a.clone()]);
        assert_eq!(serde_json::to_string(&old).unwrap(), text);

        // Colours come back too.
        let color = TabColor::after(None);
        assert!(color.is_some());
        let json = to_json(&window(&[SavedTab { color, ..a }], 0));
        let colored: Saved = serde_json::from_slice(&json).unwrap();
        assert_eq!(colored.tabs[0].color, color);
    }

    #[test]
    fn unanswered_tabs_survive_crashes() {
        let folder =
            std::env::temp_dir().join(format!("sanderling-unanswered-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let [a, b, c] = [
            "https://a.example/",
            "https://b.example/",
            "https://c.example/",
        ]
        .map(|address| saved(address).tabs.remove(0));
        let pin = SavedTab {
            is_pinned: true,
            ..a.clone()
        };
        let window = |tabs: &[SavedTab], active| Saved {
            tabs: tabs.to_vec(),
            active,
            is_open: true,
            ..Saved::default()
        };
        let open = || Session::open(folder.clone()).unwrap();
        // Ended from outside, after the file was written.
        let crash = |mut session: Session| {
            let (sender, writer) = session.writer.take().unwrap();
            drop(sender);
            writer.join().unwrap();
        };

        let (mut session, _) = open();
        session.save(window(&[pin.clone(), b.clone()], 1));
        let (mut other, _) = open();
        other.save(window(&[c.clone()], 0));
        crash(session);
        crash(other);
        for _ in 0..3 {
            let (mut session, has_crashed) = open();
            assert!(has_crashed && session.pinned() == [pin.clone()] && session.has_last());
            // The start writes what is open: only the pinned tab, and an empty one.
            session.save(window(&[pin.clone()], 0));
            crash(session);
        }
        // Also if it is closed in the meantime.
        let (mut session, _) = open();
        assert_eq!(session.pinned(), [pin.clone()]);
        session.close(window(&[pin.clone()], 0), Some(Vec::new()));
        let (mut session, has_crashed) = open();
        assert!(!has_crashed && session.pinned() == [pin.clone()]);
        // Now the pinned one is closed too, and only the empty tab stays.
        session.save(window(&[pin.clone()], 0));
        session.save(window(&[], 0));
        crash(session);
        let (mut session, has_crashed) = open();
        assert!(has_crashed && session.pinned().is_empty());
        let last = session.take_last().unwrap();
        assert_eq!((last.tabs, last.active), (vec![a.clone(), b.clone()], 1));
        assert_eq!(last.others.len(), 1);
        assert_eq!(last.others[0].tabs, [c]);

        // Once answered, they do not come again.
        session.save(window(&[pin.clone()], 0));
        crash(session);
        let (mut session, _) = open();
        assert_eq!(session.pinned(), [pin.clone()]);
        assert!(!session.has_last());
        // What was opened since then takes their place.
        session.save(window(&[pin.clone(), b.clone()], 1));
        crash(session);
        let (mut session, _) = open();
        session.pinned();
        assert_eq!(session.take_last().unwrap().tabs, [b]);
        session.close(Saved::default(), Some(Vec::new()));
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
