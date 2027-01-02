//! The files of the voice. They are fetched once, when the user has agreed to it, and are always the
//! same: these versions, with these contents.

use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::{fs, process};

use ipc_channel::ipc::IpcSharedMemory;
use sha2::{Digest, Sha256};

use crate::speaker::Model;
use crate::{Fetch, VoiceInfo, voices};

/// Our own copies, so that nobody else learns who uses the voice. They are unchanged, and come from
/// https://huggingface.co/gradium/phonon-31m-en at 92741c5b07d085ff840e26fea8ce43110b87852f and
/// https://huggingface.co/gradium/phonon-voices at 48cc4f312168a83651a71485b58640f09ad4bc36.
const SOURCE: &str = "https://github.com/sanderlingbrowser/sanderling/releases/download/models-1/";

/// A newer voice gets another folder.
const FOLDER: &str = "phonon-31m-en";

struct File {
    name: &'static str,
    size: usize,
    sha256: &'static str,
}

const CONFIG: File = File {
    name: "config.json",
    size: 4634,
    sha256: "b5d0f88353638370d94035b7d73d7d6577c0554d78f8d7ecfd40490aae39ae85",
};
const TOKENIZER: File = File {
    name: "tokenizer.json",
    size: 277_967,
    sha256: "691a00068fa7b989f2f3e5ae5daa2d1a5bb319f2d5360deafcfb19a8bb6e7936",
};
const WEIGHTS: File = File {
    name: "model.q8.gguf",
    size: 64_512_352,
    sha256: "a7d9aad2cd6dc66473f24a08bc6d2939030ef4d751ef82349361fbef3272dbae",
};
/// All voices have the same size.
const VOICE: usize = 256_136;

/// Each file with its address. The largest one comes last, so that all small ones are there then.
fn all() -> impl Iterator<Item = (File, String)> {
    let voices = voices().iter().map(|voice| {
        let file = File { name: voice.file, size: VOICE, sha256: voice.sha256 };
        (file, format!("{SOURCE}phonon-voice-{}.safetensors", voice.id))
    });
    voices.chain([CONFIG, TOKENIZER, WEIGHTS].map(|file| {
        let address = format!("{SOURCE}{FOLDER}-{}", file.name);
        (file, address)
    }))
}

/// How many bytes are fetched in all.
pub(crate) fn size() -> u64 {
    all().map(|(file, _)| file.size as u64).sum()
}

pub(crate) struct Files(PathBuf);

impl Files {
    /// `folder` is for this crate alone.
    pub(crate) fn new(folder: &Path) -> Self {
        Self(folder.join(FOLDER))
    }

    fn has(&self, file: &File) -> bool {
        // They only get their names once they are whole and right.
        fs::metadata(self.0.join(file.name)).is_ok_and(|data| data.len() == file.size as u64)
    }

    pub(crate) fn are_there(&self) -> bool {
        all().all(|(file, _)| self.has(&file))
    }

    /// Fetches what is missing. `progress` gets the number of bytes that are there, and
    /// returns whether anybody still waits for them.
    pub(crate) fn fetch(
        &self,
        fetch: &Fetch,
        progress: &dyn Fn(u64) -> bool,
    ) -> Result<(), String> {
        fs::create_dir_all(&self.0).map_err(|error| describe(&error))?;
        let mut done = 0;
        for (file, address) in all() {
            if !self.has(&file) {
                let content = fetch(&address, file.size, &|count| progress(done + count as u64))
                    .ok_or("The voice could not be downloaded. Is there a connection?")?;
                if content.len() != file.size || hash(&content) != file.sha256 {
                    return Err("The voice did not arrive as it should. Please try again.".into());
                }
                self.write(&file, &content).map_err(|error| describe(&error))?;
            }
            done += file.size as u64;
            if !progress(done) {
                return Err("The download was stopped.".into());
            }
        }
        Ok(())
    }

    fn write(&self, file: &File, content: &[u8]) -> io::Result<()> {
        // Two copies of the browser can do this at the same time.
        let new = self.0.join(format!("{}.{}.new", file.name, process::id()));
        let written =
            fs::write(&new, content).and_then(|()| fs::rename(&new, self.0.join(file.name)));
        if written.is_err() {
            let _ = fs::remove_file(&new);
        }
        written
    }

    fn read(&self, file: &str) -> io::Result<Vec<u8>> {
        fs::read(self.0.join(file))
    }

    pub(crate) fn model(&self) -> io::Result<Model> {
        Ok(Model {
            config: self.read(CONFIG.name)?,
            tokenizer: self.read(TOKENIZER.name)?,
            weights: IpcSharedMemory::from_bytes(&self.read(WEIGHTS.name)?),
        })
    }

    pub(crate) fn voice(&self, voice: &VoiceInfo) -> io::Result<Vec<u8>> {
        self.read(voice.file)
    }
}

fn hash(content: &[u8]) -> String {
    Sha256::digest(content).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn describe(error: &io::Error) -> String {
    match error.kind() {
        ErrorKind::StorageFull => "There is no room on the disk for the voice.".into(),
        _ => format!("The voice could not be saved: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::env;

    use super::*;

    #[test]
    fn only_the_right_files() {
        let folder = env::temp_dir().join(format!("sanderling-voice-files-{}", process::id()));
        let files = Files::new(&folder);
        assert!(!files.are_there());
        let none: Fetch = Box::new(|_, _, _| None);
        assert!(files.fetch(&none, &|_| true).is_err());
        // The size is right, and the content is not.
        let wrong: Fetch = Box::new(|_, size, _| Some(vec![0; size]));
        let seen = RefCell::new(Vec::new());
        assert!(
            files
                .fetch(&wrong, &|count| {
                    seen.borrow_mut().push(count);
                    true
                })
                .is_err()
        );
        assert!(!files.are_there());
        assert!(seen.borrow().is_empty());
        assert_eq!(fs::read_dir(&files.0).unwrap().count(), 0);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn about_66_megabytes() {
        assert_eq!(size() / 1_000_000, 66);
    }
}
