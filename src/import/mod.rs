//! Brings over what the user has in Brave or Chrome. Everything here only reads the other
//! browser's files. Its cookies are encrypted so that no other program can read them, and that is
//! left alone: `sign_ins` asks the browser itself for them, with the user's help.

mod browsers;
mod icons;
mod preferences;
pub mod sign_ins;

use std::path::{Path, PathBuf};

use serde_json::Value;
use url::Url;

use crate::bookmarks::Item;
use crate::settings::Settings;

pub use browsers::{Source, find};
pub use icons::Icons;

/// What there is to import from a source.
#[derive(Default)]
pub struct Found {
    pub bookmarks: Bookmarks,
    pub settings: Settings,
}

#[derive(Default)]
pub struct Bookmarks {
    pub bar: Vec<Item>,
    pub other: Vec<Item>,
    /// How many pages there are in both.
    pub count: usize,
}

/// Reads the source's files. What is not there counts as empty.
pub fn read(source: &Source) -> Found {
    let folder = source.folder();
    let mut icons = icons::Icons::open(&folder.join("Favicons"));
    let bookmarks = read_json(&folder.join("Bookmarks"))
        .map(|file| bookmarks(&file, &mut |url| icons.as_mut()?.of(url)))
        .unwrap_or_default();
    let preferences = read_json(&folder.join("Preferences")).unwrap_or_default();
    let secure = read_json(&folder.join("Secure Preferences")).unwrap_or_default();
    Found {
        bookmarks,
        settings: preferences::settings(&preferences, &secure, source.browser.has_google),
    }
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Reads the file `Bookmarks`.
fn bookmarks(file: &Value, icon: &mut dyn FnMut(&str) -> Option<String>) -> Bookmarks {
    let mut count = 0;
    let mut root = |name: &str| items(&file["roots"][name], icon, &mut count);
    let bar = root("bookmark_bar");
    let mut other = root("other");
    let mobile = root("synced");
    if !mobile.is_empty() {
        other.push(Item::Folder {
            title: "Mobile bookmarks".into(),
            items: mobile,
        });
    }
    Bookmarks { bar, other, count }
}

fn items(
    folder: &Value,
    icon: &mut dyn FnMut(&str) -> Option<String>,
    count: &mut usize,
) -> Vec<Item> {
    let children = folder["children"].as_array().into_iter().flatten();
    children
        .filter_map(|child| {
            let title = child["name"].as_str().unwrap_or_default().to_owned();
            if child["type"] == "folder" {
                return Some(Item::Folder {
                    title,
                    items: items(child, icon, count),
                });
            }
            let url = child["url"].as_str()?;
            // The others are scripts and pages of the other browser, which would not open.
            if !matches!(Url::parse(url).ok()?.scheme(), "http" | "https" | "file") {
                return None;
            }
            *count += 1;
            Some(Item::Page {
                title,
                url: url.to_owned(),
                icon: icon(url),
            })
        })
        .collect()
}

impl Source {
    /// Where the other browser keeps this profile.
    pub fn folder(&self) -> PathBuf {
        self.data.join(&self.profile)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reading_bookmarks() {
        let page = |name: &str, url: &str| json!({"type": "url", "name": name, "url": url});
        let file = json!({"roots": {
            "bookmark_bar": {"children": [
                page("A", "https://a.example/"),
                {"type": "folder", "name": "F", "children": [
                    page("B", "http://b.example/"),
                    page("Script", "javascript:alert(1)"),
                    {"type": "folder", "name": "Empty", "children": []},
                ]},
                page("Settings", "chrome://settings/"),
            ]},
            "other": {"children": [page("C", "https://c.example/")]},
            "synced": {"children": [page("D", "https://d.example/")]},
        }});
        let found = bookmarks(&file, &mut |url| {
            url.contains("a.example").then(|| "x".into())
        });
        let page = |title: &str, url: &str, icon: Option<&str>| Item::Page {
            title: title.into(),
            url: url.into(),
            icon: icon.map(str::to_owned),
        };
        let folder = |title: &str, items| Item::Folder {
            title: title.into(),
            items,
        };
        assert_eq!(found.count, 4);
        assert!(
            found.bar
                == [
                    page("A", "https://a.example/", Some("x")),
                    folder(
                        "F",
                        vec![
                            page("B", "http://b.example/", None),
                            folder("Empty", vec![])
                        ]
                    ),
                ]
        );
        assert!(
            found.other
                == [
                    page("C", "https://c.example/", None),
                    folder(
                        "Mobile bookmarks",
                        vec![page("D", "https://d.example/", None)]
                    ),
                ]
        );
        let nothing = bookmarks(&json!({}), &mut |_| None);
        assert_eq!(nothing.count, 0);
    }
}
