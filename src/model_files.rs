//! Gets the small models that some features need, once the user starts one of those. They come from
//! Sanderling's own release files, so that nobody else learns who uses what. The request says
//! nothing about the user.

use std::path::Path;

use servo::Downloader;
use sha2::{Digest, Sha256};
use url::Url;

const SOURCE: &str = "https://github.com/sanderlingbrowser/sanderling/releases/download/models-1/";

/// A file with a fixed content, so that nobody can put something else there. Another content needs
/// another name.
pub struct ModelFile {
    pub name: &'static str,
    pub size: usize,
    pub sha256: &'static str,
}

impl ModelFile {
    /// Waits for the file, and says how many percent are there. It ends when that returns false. None
    /// if the file can't be had, or is not the right one.
    pub fn get(&self, downloader: &Downloader, progress: &dyn Fn(u8) -> bool) -> Option<Vec<u8>> {
        #[cfg(feature = "test-updates")]
        if let Some(folder) = std::env::var_os("SANDERLING_TEST_MODELS") {
            let bytes = std::fs::read(Path::new(&folder).join(self.name)).ok()?;
            return self.is(&bytes).then_some(bytes);
        }
        let url = Url::parse(SOURCE).ok()?.join(self.name).ok()?;
        let progress = |bytes: usize| progress((bytes * 100 / self.size.max(1)).min(100) as u8);
        let bytes = downloader.get_with_progress(url, self.size, &progress)?;
        self.is(&bytes).then_some(bytes)
    }

    /// The same, into a file. Half a file never lies there.
    pub fn fetch(&self, downloader: &Downloader, to: &Path, progress: &dyn Fn(u8) -> bool) -> Option<()> {
        let bytes = self.get(downloader, progress)?;
        let new = to.with_extension("new");
        std::fs::write(&new, bytes).and_then(|()| std::fs::rename(&new, to)).ok()
    }

    fn is(&self, bytes: &[u8]) -> bool {
        let sum: String = Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect();
        bytes.len() == self.size && sum == self.sha256
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_right_bytes() {
        let file = ModelFile {
            name: "a.bin",
            size: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        };
        assert!(file.is(b"abc") && !file.is(b"abd") && !file.is(b"abcd"));
    }
}
