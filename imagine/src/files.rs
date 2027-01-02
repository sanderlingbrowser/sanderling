//! The files of the models. They are fetched once, when the user has agreed to it, and are always
//! the same. See `avatar-LICENSES.txt` next to them for who made them.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::{fs, io, process};

use sha2::{Digest, Sha256};

/// Fetches an address, which has at most so many bytes, and says how many have come. It ends
/// when that returns false. None if it cannot be had.
pub type Fetch = Box<dyn Fn(&str, usize, &dyn Fn(usize) -> bool) -> Option<Vec<u8>> + Send + Sync>;

const SOURCE: &str = "https://github.com/sanderlingbrowser/sanderling/releases/download/models-1/";

struct File {
    /// Here, as in [`crate::FILES`].
    name: &'static str,
    /// There.
    from: &'static str,
    size: usize,
    sha256: &'static str,
}

/// The largest ones come last.
const ALL: [File; 6] = [
    File {
        name: "words.txt",
        from: "avatar-words-1.txt",
        size: 647_339,
        sha256: "8313187ee1d59bd1f0d27a0ffbe567cf2e0b441386b6d7953836c8c5f285cb54",
    },
    File {
        name: "people.sand",
        from: "avatar-people-1.bin",
        size: 8_837_895,
        sha256: "cb97af4724619c894fe4653d70c74d8562a50336598d0cd8c252b2f8900fb4a7",
    },
    File {
        name: "eye.sand",
        from: "avatar-eye-1.bin",
        size: 11_199_715,
        sha256: "18b82fff6737b79e6c2cd90becc5413f9668c57ad93509f9b4eab3ebcb0f15ab",
    },
    File {
        name: "words.sand",
        from: "avatar-words-1.bin",
        size: 30_528_385,
        sha256: "41d97452f8adb7d99849b3604bb55772617e27d292ec7589b7f8c541fb2ff25b",
    },
    File {
        name: "picture.sand",
        from: "avatar-picture-1.bin",
        size: 212_225_925,
        sha256: "5bc9a54c666f4cc030ef8964237fbfc38c70956cb65d003c5e4d95d15c2a13e7",
    },
    File {
        name: "solid.sand",
        from: "avatar-solid-1.bin",
        size: 236_183_863,
        sha256: "41897ca9789449a080a08da2fe4e39d82073148fca00a33452dd5143af3d5431",
    },
];

/// How many bytes are fetched in all.
pub fn size() -> u64 {
    ALL.iter().map(|file| file.size as u64).sum()
}

pub(crate) struct Files(pub PathBuf);

impl Files {
    fn has(&self, file: &File) -> bool {
        // They only get their names once they are whole and right.
        fs::metadata(self.0.join(file.name)).is_ok_and(|data| data.len() == file.size as u64)
    }

    pub fn are_there(&self) -> bool {
        ALL.iter().all(|file| self.has(file))
    }

    /// How many bytes are still to be fetched.
    pub fn missing(&self) -> u64 {
        ALL.iter().filter(|file| !self.has(file)).map(|file| file.size as u64).sum()
    }

    /// Takes away what has been damaged since, so that it can be fetched again.
    pub fn mend(&self) {
        for file in &ALL {
            let path = self.0.join(file.name);
            if fs::read(&path).is_ok_and(|content| hash(&content) != file.sha256) {
                let _ = fs::remove_file(path);
            }
        }
    }

    /// Fetches what is missing. `progress` gets the number of bytes that are there, and returns
    /// whether anybody still waits for them.
    pub fn fetch(&self, fetch: &Fetch, progress: &dyn Fn(u64) -> bool) -> Result<(), String> {
        fs::create_dir_all(&self.0).map_err(|error| describe(&error))?;
        let mut done = 0;
        for file in &ALL {
            if !self.has(file) {
                let address = format!("{SOURCE}{}", file.from);
                let content = fetch(&address, file.size, &|count| progress(done + count as u64))
                    .ok_or("It could not be downloaded. Is there a connection?")?;
                if content.len() != file.size || hash(&content) != file.sha256 {
                    return Err("It did not arrive as it should. Please try again.".into());
                }
                write(&self.0.join(file.name), &content).map_err(|error| describe(&error))?;
            }
            done += file.size as u64;
            if !progress(done) {
                return Err("The download was stopped.".into());
            }
        }
        Ok(())
    }
}

fn write(path: &Path, content: &[u8]) -> io::Result<()> {
    // Two copies of the browser can do this at the same time.
    let new = path.with_extension(format!("{}.new", process::id()));
    let written = fs::write(&new, content).and_then(|()| fs::rename(&new, path));
    if written.is_err() {
        let _ = fs::remove_file(&new);
    }
    written
}

fn hash(content: &[u8]) -> String {
    Sha256::digest(content).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn describe(error: &io::Error) -> String {
    match error.kind() {
        ErrorKind::StorageFull => "There is no room on the disk for it.".into(),
        _ => format!("It could not be saved: {error}"),
    }
}

#[cfg(test)]
impl Files {
    /// Empty files of the right sizes.
    pub fn pretend(&self) {
        fs::create_dir_all(&self.0).unwrap();
        for file in &ALL {
            let new = fs::File::create(self.0.join(file.name)).unwrap();
            new.set_len(file.size as u64).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_right_files() {
        let folder = std::env::temp_dir().join(format!("sanderling-imagine-{}", process::id()));
        let files = Files(folder.clone());
        let none: Fetch = Box::new(|_, _, _| None);
        assert!(files.fetch(&none, &|_| true).is_err());
        let wrong: Fetch = Box::new(|_, size, _| Some(vec![0; size]));
        assert!(files.fetch(&wrong, &|_| true).is_err());
        assert!(!files.are_there() && fs::read_dir(&folder).unwrap().count() == 0);
        // A damaged one goes, so that it comes again.
        fs::write(folder.join(ALL[0].name), vec![0; ALL[0].size]).unwrap();
        assert!(files.has(&ALL[0]));
        assert_eq!(files.missing(), size() - ALL[0].size as u64);
        files.mend();
        assert!(!files.has(&ALL[0]) && files.missing() == size());
        fs::remove_dir_all(folder).unwrap();
        assert_eq!(size() / 1_000_000, 499);
        assert!(ALL.iter().all(|file| crate::FILES.contains(&file.name)));
    }
}
