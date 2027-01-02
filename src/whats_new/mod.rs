//! What has changed since the last version, as a page of the browser's own at
//! `sanderling://whats-new`. It opens once after an update. README.md says how to write the notes.
//!
//! The page cannot ask the browser anything, and has all it needs in the program.

use std::path::Path;

use sanderling::whole_file;
use sanderling_updater::Version;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::settings_page::SCHEME;

pub const HOST: &str = "whats-new";
/// Keeps which version this computer has used last.
const FILE: &str = "whats-new.json";
const NOTES: &str = include_str!("notes.json");

/// Nothing but its own files.
pub const POLICY: &str = "default-src 'none'; script-src sanderling://whats-new/page.js; \
    style-src sanderling://whats-new/page.css; font-src sanderling://whats-new/gabarito.woff2; \
    img-src data:; connect-src sanderling://whats-new/notes.json; \
    base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

pub const PAGE: &str = include_str!("page.html");

/// The content of a file that the page asks for, and its type.
pub fn file(path: &str) -> Option<(&'static [u8], &'static str)> {
    Some(match path {
        "/page.css" => (include_bytes!("page.css"), "text/css; charset=utf-8"),
        "/page.js" => (include_bytes!("page.js"), "text/javascript; charset=utf-8"),
        "/gabarito.woff2" => (include_bytes!("gabarito.woff2"), "font/woff2"),
        "/notes.json" => (NOTES.as_bytes(), "application/json"),
        _ => return None,
    })
}

#[derive(Deserialize)]
struct Note {
    version: String,
}

/// What is kept from one start to the next.
#[derive(Deserialize, Serialize)]
struct Record {
    version: String,
}

/// The page with the notes of the newest versions open.
pub fn address(count: usize) -> Url {
    Url::parse(&format!("{SCHEME}://{HOST}/?new={count}")).expect("is an address")
}

/// Call this once at each start. Returns the page to show if this is the first start of a newer
/// version. `data` is the browser's folder, and `is_new` says whether it has just been made: then
/// everything is new, and nothing has changed.
pub fn after_update(data: &Path, is_new: bool, version: &Version) -> Option<Url> {
    let path = data.join(FILE);
    let record = whole_file::read(&path).ok();
    let record = record.and_then(|text| serde_json::from_slice::<Record>(&text).ok());
    let before = record.and_then(|record| Version::parse(&record.version).ok());
    // Going back to an older version is no news, nor is coming from there again.
    if before.as_ref().is_some_and(|before| before >= version) {
        return None;
    }
    let record = Record {
        version: version.to_string(),
    };
    let text = serde_json::to_vec(&record).map_err(std::io::Error::other);
    if let Err(error) = text.and_then(|text| whole_file::write(&path, &text)) {
        // Otherwise it would come again at every start.
        eprintln!("sanderling: could not save {}: {error}", path.display());
        return None;
    }
    if is_new {
        return None;
    }
    let count = count_new(before.as_ref(), version);
    (count > 0).then(|| address(count))
}

/// How many versions have notes that are news. Nobody knows what came before the first version that
/// kept a record, so then it is only this one.
fn count_new(before: Option<&Version>, now: &Version) -> usize {
    let notes: Vec<Note> = serde_json::from_str(NOTES).unwrap_or_default();
    let versions = notes
        .iter()
        .filter_map(|note| Version::parse(&note.version).ok());
    versions
        .filter(|version| match before {
            Some(before) => version > before && version <= now,
            None => version == now,
        })
        .count()
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn notes_are_complete() {
        let notes: Vec<Value> = serde_json::from_str(NOTES).unwrap();
        let script = include_str!("page.js");
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        let versions: Vec<_> = notes
            .iter()
            .map(|note| version(&text(&note["version"])))
            .collect();
        assert!(versions.is_sorted_by(|newer, older| newer > older));
        for note in &notes {
            assert!(!text(&note["title"]).is_empty());
            // X takes 280 characters, and the page adds about 110.
            let share = text(&note["share"]);
            assert!(share.chars().count() <= 150, "{share}");
            let items = note["items"].as_array().unwrap();
            assert!((1..=6).contains(&items.len()));
            for item in items {
                let kind = text(&item[0]);
                assert!(script.contains(&format!("\n  {kind}: ")), "{kind}");
                assert!(!text(&item[1]).is_empty() && !text(&item[2]).is_empty());
            }
        }
    }

    #[test]
    fn counts_what_was_skipped() {
        let notes: Vec<Note> = serde_json::from_str(NOTES).unwrap();
        let newest = version(&notes[0].version);
        let third = version(&notes[2].version);
        assert_eq!(count_new(Some(&third), &newest), 2);
        assert_eq!(count_new(Some(&newest), &newest), 0);
        assert_eq!(count_new(None, &newest), 1);
        assert_eq!(count_new(None, &version("0.0.0-test.1")), 0);
    }

    #[test]
    fn shows_each_version_once() {
        let folder = std::env::temp_dir().join(format!("sanderling-news-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let notes: Vec<Note> = serde_json::from_str(NOTES).unwrap();
        let [newest, second, third] = [0, 1, 2].map(|index| version(&notes[index].version));
        // Somebody new.
        assert_eq!(after_update(&folder, true, &third), None);
        assert_eq!(after_update(&folder, false, &third), None);
        assert_eq!(after_update(&folder, false, &newest), Some(address(2)));
        assert_eq!(after_update(&folder, false, &newest), None);
        // Back, and forward again.
        assert_eq!(after_update(&folder, false, &second), None);
        assert_eq!(after_update(&folder, false, &newest), None);
        // From a version that kept no record, or with a damaged one.
        std::fs::write(folder.join(FILE), "{").unwrap();
        assert_eq!(after_update(&folder, false, &second), Some(address(1)));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
