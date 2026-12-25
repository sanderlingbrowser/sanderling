//! `chrome.permissions`: what extensions may do besides what is in their manifest, once the user
//! has allowed it.

use std::error::Error;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use servo::StringRequest;

use super::manifest::{Access, Extension, parse_patterns};

/// The file in the extension's folder with what the user has allowed.
const FILE: &str = "permissions.json";
/// Of sites, in the question.
const MOST_NAMES: usize = 4;

/// What an extension waits for the user to allow.
pub struct Question {
    pub id: u64,
    pub extension_id: String,
    /// What is new of what it asks for.
    pub access: Access,
    pub request: StringRequest,
}

/// What a call asks for.
pub fn wanted(details: &Value) -> Result<Access, String> {
    let access: Access = match details {
        Value::Null => Access::default(),
        details => serde_json::from_value(details.clone())
            .map_err(|error| format!("Invalid permissions: {error}"))?,
    };
    parse_patterns(&access.origins).map_err(|error| error.to_string())?;
    Ok(access)
}

/// What the extension does not have of this.
pub fn missing(extension: &Extension, wanted: Access) -> Access {
    let has = extension.access();
    Access {
        permissions: without(wanted.permissions, |name| has.permissions.contains(name)),
        origins: without(wanted.origins, |origin| are_covered(origin, &has.origins)),
    }
}

/// Fails if the extension may not even ask for it.
pub fn check(extension: &Extension, wanted: &Access) -> Result<(), String> {
    let optional = &extension.optional;
    let permission = wanted
        .permissions
        .iter()
        .find(|name| !optional.permissions.contains(name));
    let origin = wanted
        .origins
        .iter()
        .find(|origin| !are_covered(origin, &optional.origins));
    if permission.or(origin).is_some() {
        return Err("Only permissions specified in the manifest may be requested.".into());
    }
    Ok(())
}

fn without(names: Vec<String>, is_out: impl Fn(&String) -> bool) -> Vec<String> {
    names.into_iter().filter(|name| !is_out(name)).collect()
}

/// Whether one of the patterns has every site of this one.
pub fn are_covered(pattern: &str, by: &[String]) -> bool {
    by.iter().any(|other| covers(other, pattern))
}

fn covers(wide: &str, narrow: &str) -> bool {
    if wide == narrow || wide == "<all_urls>" {
        return true;
    }
    let (Some(wide), Some(narrow)) = (parts(wide), parts(narrow)) else {
        // `<all_urls>` also has files, which no other pattern for the web has. Nobody misses them.
        return narrow == "<all_urls>" && matches!(parts(wide), Some(("*", "*")));
    };
    let scheme = wide.0 == narrow.0 || (wide.0 == "*" && matches!(narrow.0, "http" | "https"));
    let host = match wide.1.strip_prefix("*") {
        Some("") => true,
        Some(below) => narrow.1 == wide.1 || narrow.1 == &below[1..] || narrow.1.ends_with(below),
        None => wide.1 == narrow.1,
    };
    scheme && host
}

/// The scheme and the host. The path does not count for permissions.
fn parts(pattern: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = pattern.split_once("://")?;
    Some((scheme, rest.split('/').next()?))
}

/// The question to the user, as sentences.
pub fn describe(access: &Access) -> String {
    let mut wishes = Vec::new();
    if access
        .origins
        .iter()
        .any(|origin| origin == "<all_urls>" || parts(origin).is_some_and(|(_, host)| host == "*"))
    {
        wishes.push("read and change everything on all websites".to_owned());
    } else if !access.origins.is_empty() {
        let mut hosts: Vec<_> = access
            .origins
            .iter()
            .filter_map(|origin| Some(parts(origin)?.1.trim_start_matches("*.")))
            .collect();
        hosts.sort_unstable();
        hosts.dedup();
        let more = hosts.len().saturating_sub(MOST_NAMES);
        hosts.truncate(MOST_NAMES);
        let mut names = hosts.join(", ");
        if more > 0 {
            names += &format!(" and {more} more");
        }
        wishes.push(format!("read and change everything on {names}"));
    }
    wishes.extend(access.permissions.iter().map(|name| match name.as_str() {
        "bookmarks" => "read and change your bookmarks".into(),
        "clipboardRead" => "read what you copy".into(),
        "clipboardWrite" => "change what you have copied".into(),
        "cookies" => "read and change cookies of the websites that it may use".into(),
        "declarativeNetRequest" => "block content on any page".into(),
        "downloads" => "manage your downloads".into(),
        "history" => "read and change your browsing history".into(),
        "notifications" => "show notifications".into(),
        "tabs" | "webNavigation" => "read your browsing history".into(),
        "userScripts" => "run scripts from others on websites".into(),
        other => format!("use “{other}”"),
    }));
    wishes.dedup();
    match wishes.as_slice() {
        [wish] => format!("It wants to {wish}."),
        wishes => format!("It wants to:\n• {}", wishes.join("\n• ")),
    }
}

/// Gives the extension what the user has allowed before.
pub fn load(extension: &Extension, folder: &Path) -> Result<(), Box<dyn Error>> {
    if extension.optional.is_empty() {
        return Ok(());
    }
    match std::fs::read(path(folder)) {
        Ok(bytes) => extension.set_granted_access(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub fn save(extension: &Extension, folder: &Path) -> Result<(), String> {
    let text = json!(extension.granted_access()).to_string();
    let unfinished = folder.join("permissions.new");
    std::fs::create_dir_all(folder)
        .and_then(|()| std::fs::write(&unfinished, text))
        .and_then(|()| std::fs::rename(&unfinished, path(folder)))
        .map_err(|error| format!("The permissions could not be saved: {error}"))
}

fn path(folder: &Path) -> PathBuf {
    folder.join(FILE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_that_have_others() {
        assert!(covers("<all_urls>", "https://a.example/*"));
        assert!(covers("*://*/*", "https://a.example/*"));
        assert!(covers("*://*/*", "<all_urls>"));
        assert!(covers("https://*.a.example/*", "https://a.example/b/*"));
        assert!(covers("https://*.a.example/*", "https://b.a.example/*"));
        assert!(!covers("https://*.a.example/*", "https://ba.example/*"));
        assert!(!covers("https://*.a.example/*", "http://a.example/*"));
        assert!(!covers("https://*/*", "*://a.example/*"));
        assert!(!covers("https://a.example/*", "https://*/*"));
        assert!(!covers("https://a.example/*", "<all_urls>"));
    }

    #[test]
    fn questions() {
        let access = |permissions: &[&str], origins: &[&str]| Access {
            permissions: permissions.iter().map(|&name| name.into()).collect(),
            origins: origins.iter().map(|&name| name.into()).collect(),
        };
        assert_eq!(
            describe(&access(
                &[],
                &[
                    "https://*.b.example/*",
                    "https://a.example/*",
                    "http://a.example/*"
                ]
            )),
            "It wants to read and change everything on a.example, b.example."
        );
        assert_eq!(
            describe(&access(&["bookmarks"], &["*://*/*"])),
            "It wants to:\n• read and change everything on all websites\n• read and change your bookmarks"
        );
    }
}
