//! Where the filter lists come from: the folder `lists` next to the program, and newer versions
//! from the site of their authors, which are kept in the data folder.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use std::{fs, thread};

use servo::Downloader;
use url::Url;

use super::AdBlocker;
use super::filters::{Filters, is_list};
use crate::whole_file;

const FOLDER: &str = "lists";
const LISTS: [(&str, &str); 2] = [
    ("easylist.txt", "https://easylist.to/easylist/easylist.txt"),
    (
        "easyprivacy.txt",
        "https://easylist.to/easylist/easyprivacy.txt",
    ),
];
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

    fn read(&self) -> Option<Filters> {
        let selected: Vec<_> = LISTS
            .iter()
            .filter_map(|(name, _)| self.newest(name))
            .collect();
        let texts: Vec<&str> = selected.iter().map(|(_, text)| text.as_str()).collect();
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if selected.len() == LISTS.len()
            && selected.iter().all(|(bundled, _)| *bundled)
            && let Some(folder) = &self.program
            && let Some(filters) = super::image::read(folder, &texts)
        {
            return Some(filters);
        }
        (!texts.is_empty()).then(|| Filters::read(&texts))
    }

    /// Whether the selected list is bundled, and its text. The data folder wins a tied version.
    fn newest(&self, name: &str) -> Option<(bool, String)> {
        [(true, &self.program), (false, &self.data)].into_iter()
            .filter_map(|(bundled, folder)| Some((bundled, fs::read_to_string(folder.as_ref()?.join(name)).ok()?)))
            .filter(|(_, text)| is_list(text))
            .max_by_key(|(_, text)| version(text))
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
            if old.is_none_or(|(_, old)| version(&old) < version(&text)) {
                write(name, &text).map_err(|error| error.to_string())?;
                has_new = true;
            }
        }
        write(UPDATED, "").map_err(|error| error.to_string())?;
        Ok(has_new)
    }
}

/// Makes the optional index for the two text lists in a native Linux x64 package.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub fn compile_bundled(folder: &Path) -> std::io::Result<()> {
    let mut texts = Vec::new();
    for (name, _) in LISTS {
        let text = fs::read_to_string(folder.join(name))?;
        if !is_list(&text) {
            return Err(std::io::Error::other(format!("invalid filter list: {name}")));
        }
        texts.push(text);
    }
    super::image::write(folder, &texts.iter().map(String::as_str).collect::<Vec<_>>())
}

/// Such as `202612241752`, the time it was made.
fn version(text: &str) -> u64 {
    text.lines()
        .take(10)
        .find_map(|line| line.strip_prefix("! Version:"))
        .and_then(|version| version.trim().parse().ok())
        .unwrap_or_default()
}

/// Reads the lists on another thread.
pub fn load(blocker: &Arc<AdBlocker>, folders: &Folders) {
    if !blocker.is_on() || super::lock(&blocker.loaded).filters.is_some() {
        return;
    }
    blocker.begin_loading();
    let (reader, folders) = (blocker.clone(), folders.clone());
    let thread = thread::Builder::new()
        .name("Filter lists".into())
        .spawn(move || {
            let filters = std::panic::catch_unwind(|| folders.read()).unwrap_or_default();
            if filters.is_none() {
                eprintln!("sanderling: there are no filter lists, so ads are not blocked");
            }
            reader.set_filters(filters);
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
                    Ok(true) => blocker.set_filters(folders.read()),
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
        assert_eq!(version(&folders.newest(LISTS[1].0).unwrap().1), 6);
        assert!(folders.wait().unwrap() > UPDATE_AFTER / 2);
        // A new release brings newer ones.
        fs::write(program.join(LISTS[1].0), list(7)).unwrap();
        assert_eq!(version(&folders.newest(LISTS[1].0).unwrap().1), 7);
        fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn an_old_or_damaged_index_falls_back_to_the_selected_lists() {
        use super::super::{Answer, image};
        use crate::extensions::rules::Facts;
        use sha2::{Digest, Sha256};

        let root = std::env::temp_dir().join(format!("sanderling-filter-image-{}", std::process::id()));
        let program = root.join("program");
        let data = root.join("data");
        fs::create_dir_all(&program).unwrap();
        fs::create_dir_all(&data).unwrap();
        let folders = Folders { program: Some(program.clone()), data: Some(data.clone()) };
        let url = Url::parse("https://a.com/").unwrap();
        let facts = Facts::of_frame(&url, &Url::parse("https://b.org/").unwrap());
        let text = list(5);
        let neutral = text.replace("||a.com^", "||elsewhere.org^");
        fs::write(program.join(LISTS[0].0), &text).unwrap();
        fs::write(program.join(LISTS[1].0), &neutral).unwrap();
        compile_bundled(&program).unwrap();
        let texts = [text.as_str(), neutral.as_str()];
        let answer = || folders.read().unwrap().check(&facts);
        let path = program.join("compiled-v1.bin");
        let original = fs::read(&path).unwrap();
        let seal: [u8; 32] = Sha256::digest(&original[..72]).into();
        let loaded = || image::read_sealed(fs::File::open(&path).ok()?, &texts, &seal);
        assert!(loaded().is_some());
        assert_eq!(answer(), Answer::Block);
        for index in [0, 8, 40, original.len() - 1] {
            let mut changed = original.clone();
            changed[index] ^= 0x20;
            fs::write(&path, changed).unwrap();
            assert!(loaded().is_none());
            assert_eq!(answer(), Answer::Block);
        }
        let mut rehashed = original.clone();
        *rehashed.last_mut().unwrap() ^= 1;
        let changed_digest = Sha256::digest(&rehashed[72..]);
        rehashed[40..72].copy_from_slice(&changed_digest);
        fs::write(&path, rehashed).unwrap();
        assert!(loaded().is_none());
        assert_eq!(answer(), Answer::Block);
        fs::write(&path, &original[..original.len() / 2]).unwrap();
        assert!(loaded().is_none());
        assert_eq!(answer(), Answer::Block);
        fs::remove_file(&path).unwrap();
        assert_eq!(answer(), Answer::Block);
        fs::write(&path, original).unwrap();
        // A local edit can retain the same version and length.
        let edited = text.replace("a.com", "z.net");
        fs::write(program.join(LISTS[0].0), &edited).unwrap();
        assert!(image::read_sealed(fs::File::open(&path).unwrap(), &[&edited, &neutral], &seal).is_none());
        assert_eq!(answer(), Answer::Pass);
        fs::write(program.join(LISTS[0].0), &text).unwrap();
        for current in [neutral.clone(), neutral.replace("Version: 5", "Version: 6")] {
            fs::write(data.join(LISTS[0].0), current).unwrap();
            assert!(!folders.newest(LISTS[0].0).unwrap().0);
            assert_eq!(answer(), Answer::Pass);
        }
        fs::remove_dir_all(root).unwrap();
    }
}
