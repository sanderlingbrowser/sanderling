//! `chrome.permissions`: what extensions may do besides what is in their manifest, once the user
//! has allowed it.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{Value, json};
use servo::StringRequest;

use super::companions::Program;
use super::desktop_capture::CaptureWish;
use super::manifest::{Access, Extension, parse_patterns};
use crate::whole_file;

/// The file in the extension's folder with what the user has allowed.
const FILE: &str = "permissions.json";
/// Of sites, in the question.
const MOST_NAMES: usize = 4;

/// What an extension waits for the user to allow.
pub struct Question {
    pub id: u64,
    pub extension_id: String,
    pub wish: Wish,
    pub asked_at: Instant,
}

pub enum Wish {
    Access {
        /// What is new of what it asks for.
        access: Access,
        request: StringRequest,
    },
    /// To start it, and talk to it.
    Program(Program),
    Capture(CaptureWish),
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

/// What a new version of an extension may do and the old one may not, each to go after "can". Sites
/// are compared one by one, since [`wishes`] does not name them all.
pub fn added(old: &Access, new: &Access) -> Vec<String> {
    let is_new = |origin: &&String| !are_covered(origin, &old.origins);
    let more = Access {
        permissions: new.permissions.clone(),
        origins: new.origins.iter().filter(is_new).cloned().collect(),
    };
    let known = wishes(&Access {
        permissions: old.permissions.clone(),
        origins: Vec::new(),
    });
    let mut wishes = wishes(&more);
    let has_history = known.iter().any(|wish| wish == CHANGE_HISTORY);
    wishes.retain(|wish| !known.contains(wish) && !(has_history && wish == READ_HISTORY));
    wishes
}

/// The question to the user, as sentences.
pub fn describe(access: &Access) -> String {
    match wishes(access).as_slice() {
        [wish] => format!("It wants to {wish}."),
        wishes => format!("It wants to:\n• {}", wishes.join("\n• ")),
    }
}

/// Permissions that let an extension do nothing to worry about, or nothing without access to
/// sites, which the user hears about anyway.
const HARMLESS: [&str; 22] = [
    "activeTab",
    "alarms",
    "contextMenus",
    "declarativeContent",
    "declarativeNetRequestWithHostAccess",
    "fontSettings",
    "gcm",
    "identity",
    "idle",
    "menus",
    "offscreen",
    "power",
    "publicSuffix",
    "scripting",
    "search",
    "sessions",
    "sidePanel",
    "storage",
    "unlimitedStorage",
    "webRequest",
    "webRequestAuthProvider",
    "webRequestBlocking",
];

/// The older way to ask for the permission `favicon`, among the sites.
const ICONS: &str = "chrome://favicon";
const READ_ICONS: &str = "read the icons of websites you have visited";
const READ_HISTORY: &str = "read your browsing history";
const CHANGE_HISTORY: &str = "read and change your browsing history";

/// What it lets an extension do, each to go after "can".
pub fn wishes(access: &Access) -> Vec<String> {
    let mut wishes = Vec::new();
    let (icons, origins): (Vec<_>, Vec<_>) = access
        .origins
        .iter()
        .partition(|origin| origin.starts_with(ICONS));
    if origins
        .iter()
        .any(|origin| *origin == "<all_urls>" || parts(origin).is_some_and(|(_, host)| host == "*"))
    {
        wishes.push("read and change everything on all websites".to_owned());
    } else if !origins.is_empty() {
        let mut hosts: Vec<_> = origins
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
    if !icons.is_empty() {
        wishes.push(READ_ICONS.into());
    }
    let permissions = access.permissions.iter();
    let permissions = permissions.filter(|name| !HARMLESS.contains(&name.as_str()));
    for name in permissions {
        let wish = match name.as_str() {
            "bookmarks" => "read and change your bookmarks".into(),
            "clipboardRead" => "read what you copy".into(),
            "clipboardWrite" => "change what you have copied".into(),
            "cookies" => "read and change cookies of the websites that it may use".into(),
            "declarativeNetRequest" => "block content on any page".into(),
            "debugger" => "control any page you open, as if it were you".into(),
            "desktopCapture" => "record your screen, asking you each time".into(),
            "downloads" => "manage your downloads".into(),
            "favicon" => READ_ICONS.into(),
            "history" => CHANGE_HISTORY.into(),
            "notifications" => "show notifications".into(),
            "tabs" | "webNavigation" | "declarativeNetRequestFeedback" => READ_HISTORY.into(),
            "tabCapture" => "record the tabs that you use it on".into(),
            "userScripts" => "run scripts from others on websites".into(),
            "nativeMessaging" => "talk to other programs on this computer".into(),
            "privacy" => "change your privacy settings".into(),
            "proxy" => "send everything you open through another computer".into(),
            other => format!("use “{other}”"),
        };
        if !wishes.contains(&wish) {
            wishes.push(wish);
        }
    }
    if wishes.iter().any(|wish| wish == CHANGE_HISTORY) {
        wishes.retain(|wish| wish != READ_HISTORY);
    }
    wishes
}

/// Gives the extension what the user has allowed before.
pub fn load(extension: &Extension, folder: &Path) -> Result<(), Box<dyn Error>> {
    match std::fs::read(path(folder)) {
        Ok(bytes) => extension.set_granted_access(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub fn save(extension: &Extension, folder: &Path) -> Result<(), String> {
    let text = json!(extension.granted_access()).to_string();
    whole_file::write(&path(folder), text.as_bytes())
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
        assert_eq!(
            wishes(&access(&["tabs", "history", "storage"], &[])),
            [CHANGE_HISTORY]
        );
        // As Tampermonkey asks for it.
        assert_eq!(
            wishes(&access(
                &["favicon"],
                &["chrome://favicon/", "https://a.example/*"]
            )),
            ["read and change everything on a.example", READ_ICONS]
        );
    }
}
