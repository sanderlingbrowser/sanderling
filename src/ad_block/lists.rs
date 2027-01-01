//! Where the filter lists come from: the folder `lists` next to the program, and newer versions
//! from the site of their authors, which are kept in the data folder.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use std::{fs, thread};

use servo::Downloader;
use url::Url;

use super::AdBlocker;
use super::filters::{CacheData, Filters, is_list};
use crate::whole_file;

const FOLDER: &str = "lists";
const LISTS: [(&str, &str); 2] = [
    ("easylist.txt", "https://easylist.to/easylist/easylist.txt"),
    (
        "easyprivacy.txt",
        "https://easylist.to/easylist/easyprivacy.txt",
    ),
];
/// Sanderling: compiled binary cache of `Filters` stored in the writable data folder.
const CACHE: &str = "filters.bin";
/// What the lists themselves ask for.
const UPDATE_AFTER: Duration = Duration::from_secs(4 * 24 * 3600);
/// How long to wait after a failure.
const RETRY_AFTER: Duration = Duration::from_secs(6 * 3600);
/// So that pages come first when the browser starts.
const START_DELAY: Duration = Duration::from_secs(60);
/// Its time says when the last update was.
const UPDATED: &str = "updated";
/// EasyList is about 2 MB.
const LARGEST: usize = 32 << 20;

/// Where the lists are.
#[derive(Clone)]
pub struct Folders {
    /// Those that came with the program.
    pub program: Option<PathBuf>,
    /// For newer ones. None to do without.
    pub data: Option<PathBuf>,
}

impl Folders {
    /// `data` is the browser's folder for its files.
    pub fn new(data: Option<&Path>) -> Self {
        let program = std::env::current_exe().ok();
        // During development the program is in `target/release` or `target/release/deps`.
        let program = program
            .iter()
            .flat_map(|program| program.ancestors().skip(1).take(4));
        Self {
            program: program
                // An app on a Mac has its program in `MacOS` and its files next to that.
                .flat_map(|folder| [folder.join(FOLDER), folder.join("Resources").join(FOLDER)])
                .find(|folder| folder.join(LISTS[0].0).is_file()),
            data: data.map(|data| data.join(FOLDER)),
        }
    }

    fn cache_path(&self) -> Option<PathBuf> {
        self.data.as_ref().map(|folder| folder.join(CACHE))
    }

    /// Sanderling: fingerprints every candidate list file (existence, byte length, and mtime)
    /// so any update or new bundled release invalidates the compiled cache automatically.
    fn fingerprint(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(LISTS.len() * 2 * 24);
        for folder in [&self.program, &self.data] {
            for (name, _) in LISTS {
                match folder
                    .as_ref()
                    .and_then(|dir| fs::metadata(dir.join(name)).ok())
                {
                    Some(meta) if meta.is_file() => {
                        out.push(1);
                        out.extend_from_slice(&meta.len().to_le_bytes());
                        let (secs, nanos) = meta
                            .modified()
                            .ok()
                            .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
                            .map_or((0u64, 0u32), |d| (d.as_secs(), d.subsec_nanos()));
                        out.extend_from_slice(&secs.to_le_bytes());
                        out.extend_from_slice(&nanos.to_le_bytes());
                    }
                    _ => out.push(0),
                }
            }
        }
        out
    }

    /// Sanderling: tries loading compiled filters from the binary cache first, falling back to
    /// raw text parsing and returning data to persist the cache after waking waiting requests.
    fn load_with_cache(&self) -> (Option<Filters>, Option<(PathBuf, CacheData, Vec<u8>)>) {
        let fingerprint = self.fingerprint();
        if let Some(cache_path) = self.cache_path()
            && let Ok(bytes) = whole_file::read(&cache_path)
            && let Some(filters) = Filters::from_cache_bytes(&bytes, &fingerprint)
        {
            return (Some(filters), None);
        }
        self.read_for_cache(fingerprint)
    }

    fn read_for_cache(
        &self,
        fingerprint: Vec<u8>,
    ) -> (Option<Filters>, Option<(PathBuf, CacheData, Vec<u8>)>) {
        let texts: Vec<String> = LISTS
            .iter()
            .filter_map(|(name, _)| self.newest(name))
            .collect();
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        if texts.is_empty() {
            return (None, None);
        }
        if let Some(cache_path) = self.cache_path() {
            let (filters, cache_data) = Filters::read_for_cache(&texts);
            let to_save = cache_data.map(|data| (cache_path, data, fingerprint));
            (Some(filters), to_save)
        } else {
            (Some(Filters::read(&texts)), None)
        }
    }

    /// The version that is newer, as a new release can come with newer ones.
    fn newest(&self, name: &str) -> Option<String> {
        let folders = [&self.program, &self.data].into_iter().flatten();
        folders
            .filter_map(|folder| fs::read_to_string(folder.join(name)).ok())
            .filter(|text| is_list(text))
            .max_by_key(|text| version(text))
    }

    /// How long until the next update.
    fn wait(&self) -> Option<Duration> {
        let updated = self.data.as_ref()?.join(UPDATED);
        let time = fs::metadata(updated).and_then(|file| file.modified());
        // A time in the future, from a clock that was wrong, counts as long ago.
        let age = time
            .ok()
            .and_then(|time| SystemTime::now().duration_since(time).ok());
        Some(age.map_or(Duration::ZERO, |age| UPDATE_AFTER.saturating_sub(age)))
    }

    /// Fetches both lists, and returns whether one is new.
    fn update(&self, get: impl Fn(Url) -> Option<Vec<u8>>) -> Result<bool, String> {
        let folder = self.data.as_ref().ok_or("there is no folder for them")?;
        let write = |name: &str, text: &str| whole_file::write(&folder.join(name), text.as_bytes());
        let mut has_new = false;
        for (name, url) in LISTS {
            let url = Url::parse(url).map_err(|error| error.to_string())?;
            let text = get(url)
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .filter(|text| is_list(text))
                .ok_or_else(|| format!("{name} did not arrive whole"))?;
            let old = self.newest(name);
            if old.is_none_or(|old| version(&old) < version(&text)) {
                write(name, &text).map_err(|error| error.to_string())?;
                has_new = true;
            }
        }
        write(UPDATED, "").map_err(|error| error.to_string())?;
        Ok(has_new)
    }
}

/// Such as `202612241752`, the time it was made.
fn version(text: &str) -> u64 {
    text.lines()
        .take(10)
        .find_map(|line| line.strip_prefix("! Version:"))
        .and_then(|version| version.trim().parse().ok())
        .unwrap_or_default()
}

/// Sanderling: publishes compiled filters to `AdBlocker` first (waking any waiting requests) and
/// then writes the binary cache atomically in the background.
fn publish_and_save(
    blocker: &AdBlocker,
    filters: Option<Filters>,
    to_save: Option<(PathBuf, CacheData, Vec<u8>)>,
) {
    let shared = filters.map(Arc::new);
    blocker.set_shared_filters(shared.clone());
    if let (Some(filters), Some((cache_path, cache_data, fingerprint))) = (shared, to_save)
        && let Some(bytes) = filters.to_cache_bytes(cache_data, fingerprint)
    {
        let _ = whole_file::write(&cache_path, &bytes);
    }
}

/// Reads the lists on another thread.
pub fn load(blocker: &Arc<AdBlocker>, folders: &Folders) {
    if !blocker.is_on() || blocker.has_filters() {
        return;
    }
    blocker.begin_loading();
    let (reader, folders) = (blocker.clone(), folders.clone());
    let thread = thread::Builder::new()
        .name("Filter lists".into())
        .spawn(move || {
            let (filters, to_save) =
                std::panic::catch_unwind(|| folders.load_with_cache()).unwrap_or_default();
            if filters.is_none() {
                eprintln!("sanderling: there are no filter lists, so ads are not blocked");
            }
            publish_and_save(&reader, filters, to_save);
        });
    if thread.is_err() {
        // Pages must not wait for ever.
        blocker.set_filters(None);
    }
}

/// Keeps the lists up to date while the browser runs.
pub fn keep_up_to_date(blocker: &Arc<AdBlocker>, folders: Folders, downloader: Downloader) {
    let blocker = blocker.clone();
    // Without the thread the lists stay as they are.
    let _ = thread::Builder::new()
        .name("Filter list updates".into())
        .spawn(move || {
            let mut least = START_DELAY;
            while let Some(wait) = folders.wait() {
                thread::sleep(wait.max(least));
                least = RETRY_AFTER;
                // Nobody needs them while it is off.
                if !blocker.is_on() {
                    continue;
                }
                match folders.update(|url| downloader.get(url, LARGEST)) {
                    Ok(true) => {
                        let fingerprint = folders.fingerprint();
                        let (filters, to_save) = folders.read_for_cache(fingerprint);
                        publish_and_save(&blocker, filters, to_save);
                    }
                    Ok(false) => {}
                    Err(error) => eprintln!("sanderling: filter lists: {error}"),
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(version: u64) -> String {
        format!(
            "[Adblock Plus 2.0]\n! Version: {version}\n{}",
            "||a.com^\n".repeat(10_000)
        )
    }

    #[test]
    fn updates() {
        let folder = std::env::temp_dir().join(format!("sanderling-lists-{}", std::process::id()));
        let folders = Folders {
            program: Some(folder.join("program")),
            data: Some(folder.join("data")),
        };
        let program = folders.program.as_ref().unwrap();
        fs::create_dir_all(program).unwrap();
        for (name, _) in LISTS {
            fs::write(program.join(name), list(5)).unwrap();
        }
        assert_eq!(folders.wait(), Some(Duration::ZERO));
        assert!(folders.update(|_| None).is_err());
        assert!(
            folders
                .update(|_| Some(b"<html>not a list".into()))
                .is_err()
        );
        assert_eq!(folders.wait(), Some(Duration::ZERO));
        // Older ones do not take the place of newer ones.
        assert_eq!(folders.update(|_| Some(list(4).into())), Ok(false));
        assert_eq!(folders.update(|_| Some(list(6).into())), Ok(true));
        assert_eq!(version(&folders.newest(LISTS[1].0).unwrap()), 6);
        assert!(folders.wait().unwrap() > UPDATE_AFTER / 2);
        // A new release brings newer ones.
        fs::write(program.join(LISTS[1].0), list(7)).unwrap();
        assert_eq!(version(&folders.newest(LISTS[1].0).unwrap()), 7);
        fs::remove_dir_all(folder).unwrap();
    }
}
