//! Pictures as files, for systems that want them so.

use std::fs;
use std::path::{Path, PathBuf};

use image::{ExtendedColorType, ImageFormat};

use crate::Picture;

/// Removes what an earlier run has left, and makes the folder.
pub fn prepare(folder: &Path) -> std::io::Result<()> {
    if let Ok(entries) = fs::read_dir(folder) {
        for entry in entries.flatten() {
            if entry.path().extension().is_some_and(|extension| extension == "png") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    fs::create_dir_all(folder)
}

pub fn path(folder: &Path, id: u64, what: &str) -> PathBuf {
    folder.join(format!("{}-{id}-{what}.png", std::process::id()))
}

/// A notification without its picture is better than none.
pub fn write(folder: &Path, id: u64, what: &str, picture: &Picture) -> Option<PathBuf> {
    let path = path(folder, id, what);
    let Picture { width, height, pixels } = picture;
    let result = image::save_buffer_with_format(
        &path,
        pixels,
        *width,
        *height,
        ExtendedColorType::Rgba8,
        ImageFormat::Png,
    );
    match result {
        Ok(()) => Some(path),
        Err(error) => {
            log::warn!("No picture for a notification: {error}");
            None
        }
    }
}

pub fn remove(folder: &Path, id: u64) {
    for what in ["icon", "image"] {
        let _ = fs::remove_file(path(folder, id, what));
    }
}
