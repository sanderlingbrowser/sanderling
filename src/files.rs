//! The system's window for choosing files, for pages that take uploads and for opening a file.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::thread;

use rfd::{AsyncFileDialog, FileHandle};
use servo::{EventLoopWaker, FilePicker};
use winit::window::Window;

/// Lets the user choose what a page wants. The page gets the answer without coming back here.
pub fn choose(window: &Window, mut picker: FilePicker, waker: Box<dyn EventLoopWaker>) {
    let mut dialog = AsyncFileDialog::new().set_parent(window);
    let extensions: Vec<_> = picker
        .filter_patterns()
        .iter()
        .map(|pattern| pattern.0.clone())
        .collect();
    if !extensions.is_empty() {
        dialog = dialog
            .add_filter("Files that the page asks for", &extensions)
            // Pages leave out kinds that they take after all, and Servo does not know every kind.
            .add_filter("All files", &["*"]);
    }
    // Asked for here, because macOS only shows windows from the main thread.
    let chosen: Chosen = match (picker.select_directory(), picker.allow_select_multiple()) {
        (true, true) => Box::pin(paths(dialog.pick_folders())),
        (true, false) => Box::pin(path(dialog.pick_folder())),
        (false, true) => Box::pin(paths(dialog.pick_files())),
        (false, false) => Box::pin(path(dialog.pick_file())),
    };
    thread::spawn(move || {
        match pollster::block_on(chosen) {
            Some(paths) => {
                picker.select(&paths);
                picker.submit();
            }
            None => picker.dismiss(),
        }
        waker.wake();
    });
}

type Chosen = Pin<Box<dyn Future<Output = Option<Vec<PathBuf>>> + Send>>;

async fn paths(files: impl Future<Output = Option<Vec<FileHandle>>>) -> Option<Vec<PathBuf>> {
    Some(files.await?.into_iter().map(PathBuf::from).collect())
}

async fn path(file: impl Future<Output = Option<FileHandle>>) -> Option<Vec<PathBuf>> {
    Some(vec![file.await?.into()])
}

/// Lets the user choose a file to look at. `open` gets its path on another thread.
pub fn open(window: &Window, open: impl FnOnce(PathBuf) + Send + 'static) {
    let chosen = path(AsyncFileDialog::new().set_parent(window).pick_file());
    let chosen: Chosen = Box::pin(chosen);
    thread::spawn(move || {
        if let Some(path) = pollster::block_on(chosen).and_then(|mut paths| paths.pop()) {
            open(path);
        }
    });
}

/// Lets the user choose where to save a PDF. `save` gets the path on another thread, or None.
pub fn save_as(window: &Window, name: &str, save: impl FnOnce(Option<PathBuf>) + Send + 'static) {
    let dialog = AsyncFileDialog::new()
        .set_parent(window)
        .set_file_name(sanderling::downloads::safe(name))
        .add_filter("PDF", &["pdf"]);
    let chosen: Chosen = Box::pin(path(dialog.save_file()));
    thread::spawn(move || save(pollster::block_on(chosen).and_then(|mut paths| paths.pop())));
}
