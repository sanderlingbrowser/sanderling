//! Updates on macOS, where the program is one folder, `Sanderling.app`, that is signed as a
//! whole. It is replaced as a whole too.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::install::unpack;

/// The bundle that a program is in, as in `Sanderling.app/Contents/MacOS/sanderling`.
pub fn of(program: &Path) -> Option<PathBuf> {
    let bundle = program.ancestors().nth(3)?;
    (bundle.extension()? == "app").then(|| bundle.to_owned())
}

/// Puts the bundle that is in a package in the place of this one. What runs goes on running.
///
/// `package` is a tar file compressed with Zstandard, whose signature was checked, with one
/// folder in it that has the name of the bundle.
pub fn replace(bundle: &Path, package: impl Read) -> io::Result<()> {
    let (Some(folder), Some(name)) = (bundle.parent(), bundle.file_name()) else {
        return Err(io::Error::other("the bundle is not in a folder"));
    };
    // Next to it, because only then it can be moved in one step.
    let work = folder.join(format!(".{}.update", name.to_string_lossy()));
    let _ = fs::remove_dir_all(&work);
    let result = unpack(package, &work).and_then(|()| {
        let new = work.join(name);
        if !new.join("Contents/MacOS").is_dir() {
            return Err(io::Error::other("there is no bundle in the package"));
        }
        let old = work.join("old");
        fs::rename(bundle, &old)?;
        fs::rename(&new, bundle).inspect_err(|_| {
            let _ = fs::rename(&old, bundle);
        })
    });
    let _ = fs::remove_dir_all(&work);
    result
}
