//! Notes errors that end a part of the engine (panics) in a small file on this computer, so that
//! they can be found later. It is sent nowhere, and says nothing about pages.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::panic::{self, PanicHookInfo};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The name of the file, in Sanderling's data folder.
pub const FILE: &str = "crashes.txt";

/// The file starts again beyond this size, so that a page that fails over and over cannot fill the
/// disk.
const MAX_SIZE: u64 = 64 * 1024;

/// How messages of the standard library start, up to where there may be something from a page.
const KNOWN_MESSAGES: [&str; 9] = [
    "called `Option::unwrap()` on a `None` value",
    "called `Result::unwrap()` on an `Err` value",
    "index out of bounds",
    "range start index",
    "range end index",
    "assertion `left == right` failed",
    "assertion `left != right` failed",
    "RefCell already borrowed",
    "RefCell already mutably borrowed",
];

/// From now on, adds each panic to `file`. It is still printed as before.
pub fn note_in(file: PathBuf) {
    let print = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        print(info);
        // There is nobody to tell when this fails too.
        let _ = add(&file, &describe(info));
    }));
}

fn add(file: &Path, line: &str) -> std::io::Result<()> {
    if fs::metadata(file).is_ok_and(|file| file.len() > MAX_SIZE) {
        fs::remove_file(file)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(file)?;
    // In one go, because several threads can fail at once.
    file.write_all(line.as_bytes())
}

fn describe(info: &PanicHookInfo) -> String {
    let time = SystemTime::now().duration_since(UNIX_EPOCH);
    let place = info.location().map(ToString::to_string);
    let payload = info.payload();
    let message = match payload.downcast_ref::<&'static str>() {
        Some(message) => message,
        None => payload.downcast_ref::<String>().map_or("", |m| known(m)),
    };
    format!(
        "{} s since 1970, {} {} on {}, at {}: {}\n",
        time.unwrap_or_default().as_secs(),
        crate::NAME,
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        place.as_deref().unwrap_or("an unknown place"),
        message.replace('\n', " "),
    )
}

/// The part of a message that is the same for all pages. A message that was put together while the
/// browser ran can contain an address or text of a page.
fn known(message: &str) -> &'static str {
    KNOWN_MESSAGES
        .into_iter()
        .find(|known| message.starts_with(known))
        .unwrap_or("(message left out, as it may say something about a page)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_without_page_data() {
        let message = "called `Result::unwrap()` on an `Err` value: \"https://example.com/\"";
        assert_eq!(known(message), KNOWN_MESSAGES[1]);
        assert!(!known("no such page: https://example.com/").contains("example"));
    }

    #[test]
    fn size_is_limited() {
        let file = std::env::temp_dir().join(format!("crashes-{}.txt", std::process::id()));
        let line = "x".repeat(1000);
        for _ in 0..200 {
            add(&file, &line).unwrap();
        }
        let size = fs::metadata(&file).unwrap().len();
        fs::remove_file(&file).unwrap();
        assert!(size <= MAX_SIZE + 1000, "{size}");
    }
}
