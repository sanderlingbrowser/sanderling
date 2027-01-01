//! Reads an unpacked extension from a folder.

use std::collections::{BTreeMap, HashSet};
use std::error::Error;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{PoisonError, RwLock, RwLockReadGuard};

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use servo::user_contents::{MatchPattern, UserScriptFallback, UserScriptFilter, UserScriptRunAt};
use servo::{WebView, WebViewId};
use sha2::{Digest, Sha256};
use url::Url;

use super::permissions::are_covered;
use super::protocol::SCHEME;

/// Manifest keys that do something Sanderling cannot do yet.
const UNSUPPORTED_KEYS: [&str; 3] = ["devtools_page", "externally_connectable", "omnibox"];

/// The user can also give this one to an extension that does not have it in its manifest. As in
/// Chrome, any page of an extension can ask to read the clipboard.
pub(super) const CLIPBOARD_READ: &str = "clipboardRead";

/// Permissions for functions that Sanderling does not have yet.
const UNSUPPORTED_PERMISSIONS: [&str; 5] = [
    "debugger",
    "desktopCapture",
    "history",
    "identity",
    "tabCapture",
];

pub struct Extension {
    pub manifest_version: u32,
    /// 32 letters from a to p. The same as in Chrome if the manifest has a `key`, and otherwise
    /// made from the folder's path.
    pub id: String,
    pub name: String,
    pub content_scripts: Vec<ContentScript>,
    pub background: Option<Background>,
    /// The page that opens from the extension's button, within its folder.
    pub popup: Option<String>,
    pub options_page: Option<String>,
    /// The page for the panel at the side of the window.
    pub(super) side_panel: Option<String>,
    pub commands: Vec<Command>,
    /// What the button looks like at first: a picture, and a text for when the mouse is over it.
    pub icon: Option<PathBuf>,
    pub title: Option<String>,
    /// Such as `storage`, without the sites.
    pub permissions: Vec<String>,
    /// The sites it may read from, as patterns.
    pub hosts: Vec<String>,
    host_patterns: Vec<MatchPattern>,
    /// What it may ask the user for while it runs.
    pub(super) optional: Access,
    /// What the user has allowed of that.
    granted: RwLock<Granted>,
    /// The tab that the user has last used the extension on, and its site. With the permission
    /// `activeTab` the extension may use that site there.
    active_tab: RwLock<Option<(WebViewId, String)>>,
    /// All tabs and sites that `active_tab` has had. Scripts may still be there.
    used_in: RwLock<HashSet<(WebViewId, String)>>,
    /// The page that takes the place of a new tab.
    pub new_tab: Option<String>,
    /// The parts of the extension that will not work, for the person who loads it.
    pub unsupported: Vec<String>,
    /// Files with rules for requests.
    pub(super) rule_files: Vec<RuleFile>,
    pub(super) version: String,
    pub(super) folder: PathBuf,
    /// Files that web pages may load.
    pub(super) accessible: Vec<AccessibleFiles>,
    /// For the extension's own pages.
    pub(super) content_security_policy: String,
    /// Pages that get no API and an origin of their own, so that they can run what the
    /// extension does not trust, and the policy for them.
    pub(super) sandboxed_pages: Vec<String>,
    pub(super) sandbox_policy: String,
    /// The manifest, with its texts in the user's language.
    pub(super) manifest: Value,
    /// By name in lower case. `$1` to `$9` are left for the script to fill in.
    pub(super) messages: BTreeMap<String, String>,
}

/// Permissions, with the sites apart from the others.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct Access {
    pub permissions: Vec<String>,
    pub origins: Vec<String>,
}

#[derive(Default)]
struct Granted {
    access: Access,
    patterns: Vec<MatchPattern>,
}

#[derive(Clone, Deserialize)]
pub struct RuleFile {
    pub id: String,
    pub enabled: bool,
    pub path: String,
}

pub struct Background {
    /// The page to load, within the extension's folder.
    pub page: String,
    /// The page's HTML, if it is not a file of the extension.
    pub html: Option<String>,
    /// The script that the HTML stands in for, if it was written as a service worker.
    pub worker: Option<String>,
    /// Whether it asks to never be put to sleep.
    pub persistent: bool,
}

pub struct Command {
    pub name: String,
    pub description: String,
    /// Such as `Alt+Shift+D`. Empty if there is none.
    pub shortcut: String,
}

pub(super) struct AccessibleFiles {
    /// With `*` for any run of characters.
    pub(super) names: Vec<String>,
    pub(super) matches: Vec<MatchPattern>,
}

pub struct ContentScript {
    pub filter: UserScriptFilter,
    pub run_at: UserScriptRunAt,
    pub place: ScriptPlace,
    pub js: Vec<SourceFile>,
    pub css: Vec<SourceFile>,
}

/// Where a content script runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ScriptPlace {
    /// Among the page's own scripts.
    Page,
    /// Apart from them, with the extension's other content scripts.
    Isolated,
    /// Apart from both, in the world with this name, for `chrome.userScripts`.
    User {
        id: String,
        /// Whether it can send messages to the extension.
        can_send: bool,
    },
}

pub struct SourceFile {
    /// Relative to the extension's folder, with forward slashes.
    pub name: String,
    pub text: String,
}

#[derive(Deserialize)]
struct Manifest {
    manifest_version: u32,
    name: String,
    key: Option<String>,
    default_locale: Option<String>,
    version: String,
    #[serde(default)]
    permissions: Vec<Value>,
    #[serde(default)]
    host_permissions: Vec<String>,
    #[serde(default)]
    optional_permissions: Vec<Value>,
    #[serde(default)]
    optional_host_permissions: Vec<String>,
    #[serde(default)]
    chrome_url_overrides: Overrides,
    background: Option<ManifestBackground>,
    action: Option<Action>,
    browser_action: Option<Action>,
    page_action: Option<Action>,
    options_page: Option<String>,
    options_ui: Option<Options>,
    side_panel: Option<SidePanel>,
    #[serde(default)]
    commands: BTreeMap<String, ManifestCommand>,
    #[serde(default)]
    web_accessible_resources: Vec<Resources>,
    content_security_policy: Option<Policy>,
    #[serde(default)]
    sandbox: Sandbox,
    #[serde(default)]
    content_scripts: Vec<ManifestContentScript>,
    #[serde(default)]
    declarative_net_request: ManifestRules,
    #[serde(default)]
    icons: BTreeMap<String, String>,
}

#[derive(Default, Deserialize)]
struct Overrides {
    newtab: Option<String>,
}

#[derive(Default, Deserialize)]
struct Sandbox {
    #[serde(default)]
    pages: Vec<String>,
}

#[derive(Default, Deserialize)]
struct ManifestRules {
    #[serde(default)]
    rule_resources: Vec<RuleFile>,
}

#[derive(Deserialize)]
struct ManifestBackground {
    service_worker: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    page: Option<String>,
    #[serde(default)]
    scripts: Vec<String>,
    /// Only pages of manifest version 2 have this, and there it is the default.
    persistent: Option<bool>,
}

#[derive(Deserialize)]
struct Action {
    default_popup: Option<String>,
    default_title: Option<String>,
    /// A path, or several by size.
    #[serde(default)]
    default_icon: Value,
}

#[derive(Deserialize)]
struct SidePanel {
    default_path: Option<String>,
}

#[derive(Deserialize)]
struct Options {
    page: Option<String>,
}

#[derive(Deserialize)]
struct ManifestCommand {
    #[serde(default)]
    description: String,
    #[serde(default)]
    suggested_key: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Resources {
    /// Manifest version 2: for every site.
    Name(String),
    Group {
        resources: Vec<String>,
        #[serde(default)]
        matches: Vec<String>,
    },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Policy {
    /// Manifest version 2.
    Text(String),
    ByUse {
        extension_pages: Option<String>,
        sandbox: Option<String>,
    },
}

/// The same as Chrome's.
const DEFAULT_SANDBOX_POLICY: &str = "sandbox allow-scripts allow-forms allow-popups allow-modals; \
     script-src 'self' 'unsafe-inline' 'unsafe-eval'; child-src 'self'";

/// Whether pages with this policy get an origin of their own.
fn gives_own_origin(policy: &str) -> bool {
    policy.split(';').any(|directive| {
        let mut words = directive.split_whitespace();
        words
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case("sandbox"))
            && !words.any(|word| word.eq_ignore_ascii_case("allow-same-origin"))
    })
}

/// From the manifest, or from `chrome.scripting.registerContentScripts`.
#[derive(Deserialize)]
pub(super) struct ManifestContentScript {
    matches: Vec<String>,
    #[serde(alias = "excludeMatches", default)]
    exclude_matches: Vec<String>,
    #[serde(alias = "includeGlobs", default)]
    include_globs: Vec<String>,
    #[serde(alias = "excludeGlobs", default)]
    exclude_globs: Vec<String>,
    #[serde(default)]
    js: Vec<String>,
    #[serde(default)]
    css: Vec<String>,
    #[serde(alias = "runAt", default)]
    run_at: RunAt,
    #[serde(alias = "allFrames", default)]
    all_frames: bool,
    #[serde(default)]
    match_about_blank: bool,
    /// Counts instead of `match_about_blank` if it is there.
    #[serde(alias = "matchOriginAsFallback")]
    match_origin_as_fallback: Option<bool>,
    #[serde(default)]
    world: World,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RunAt {
    DocumentStart,
    DocumentEnd,
    #[default]
    DocumentIdle,
}

#[derive(Default, Deserialize, PartialEq)]
#[serde(rename_all = "UPPERCASE")]
enum World {
    #[default]
    Isolated,
    Main,
}

#[derive(Deserialize)]
struct Message {
    message: String,
    #[serde(default)]
    placeholders: BTreeMap<String, Placeholder>,
}

#[derive(Deserialize)]
struct Placeholder {
    content: String,
}

impl Extension {
    /// What it needs that Sanderling does not have yet, in words for the user.
    pub fn missing_parts(&self) -> String {
        let parts = self.unsupported.iter().map(|name| match name.as_str() {
            "debugger" => "controlling pages as a developer tool",
            "desktopCapture" => "recording the screen",
            "devtools_page" => "developer tools",
            "externally_connectable" => "messages from websites",
            "history" => "your browsing history",
            "identity" => "signing in through the browser",
            "omnibox" => "words of its own in the address bar",
            "tabCapture" => "recording a tab",
            other => other,
        });
        parts.collect::<Vec<_>>().join(", ")
    }

    pub fn has_permission(&self, name: &str) -> bool {
        let has = |names: &[String]| names.iter().any(|permission| permission == name);
        has(&self.permissions) || has(&self.granted().access.permissions)
    }

    /// Whether it has the permission that a function or event of `chrome` needs now. The user or the
    /// extension itself can take one back at any time.
    ///
    /// `api` is its name without `chrome.`, and may have more after it. Those that need none, or
    /// not always the same, are for everyone here.
    pub(super) fn may_call(&self, api: &str) -> bool {
        if api.starts_with("system.display.") {
            return self.has_permission("system.display");
        }
        let (namespace, name) = api.split_once('.').unwrap_or((api, ""));
        match namespace {
            "alarms" | "bookmarks" | "contextMenus" | "cookies" | "downloads" | "fontSettings"
            | "idle" | "notifications" | "offscreen" | "proxy" | "sidePanel" | "userScripts"
            | "webNavigation" | "webRequest" => self.has_permission(namespace),
            "declarativeNetRequest" => {
                self.has_permission(namespace)
                    || self.has_permission("declarativeNetRequestWithHostAccess")
            }
            // Older ones have these as functions of `chrome.tabs`, which need no permission.
            "scripting" if self.manifest_version == 2 => {
                matches!(name, "executeScript" | "insertCSS" | "removeCSS")
                    || self.has_permission(namespace)
            }
            "scripting" => self.has_permission(namespace),
            _ => true,
        }
    }

    /// Whether it has the permission, or can get it.
    pub(super) fn can_have_permission(&self, name: &str) -> bool {
        self.has_permission(name) || self.optional.permissions.iter().any(|it| it == name)
    }

    fn granted(&self) -> RwLockReadGuard<'_, Granted> {
        self.granted.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the user has allowed besides what is in the manifest.
    pub(super) fn granted_access(&self) -> Access {
        self.granted().access.clone()
    }

    pub(super) fn set_granted_access(&self, mut access: Access) {
        // A new version may have it in the manifest, or not ask for it any more.
        access
            .permissions
            .retain(|name| self.optional.permissions.contains(name) || name == CLIPBOARD_READ);
        access
            .origins
            .retain(|origin| are_covered(origin, &self.optional.origins));
        let patterns = parse_patterns(&access.origins).unwrap_or_default();
        *self.granted.write().unwrap_or_else(PoisonError::into_inner) =
            Granted { access, patterns };
    }

    /// All permissions that it has now.
    pub(super) fn access(&self) -> Access {
        let mut access = self.granted_access();
        access.permissions.splice(0..0, self.permissions.clone());
        access.origins.splice(0..0, self.hosts.clone());
        access
    }

    /// Whether it may read from this address.
    pub fn has_access_to(&self, url: &Url) -> bool {
        // The user would have to allow files, as in Chrome, and there is no way to yet.
        if url.scheme() == "file" {
            return false;
        }
        let is_among =
            |patterns: &[MatchPattern]| patterns.iter().any(|pattern| pattern.matches_site(url));
        is_among(&self.host_patterns) || is_among(&self.granted().patterns)
    }

    /// Whether scripts of this extension can be in a document. `url` is its address, and `site` the
    /// one that decides what may be done there. The process of the page says which extension a
    /// script belongs to, and may have been taken over.
    ///
    /// Only the site counts, because scripts stay when a page changes its path. For the same reason
    /// they may go on where the user has clicked the extension earlier.
    pub fn may_be_in(&self, tab: WebViewId, url: &Url, site: &Url) -> bool {
        if url.scheme() == SCHEME {
            return url.host_str() == Some(&self.id);
        }
        self.has_scripts_for(site) || self.has_access_to(site) || {
            let used = self.used_in.read().unwrap_or_else(PoisonError::into_inner);
            used.contains(&(tab, site.origin().ascii_serialization()))
        }
    }

    /// Whether the manifest has scripts for pages of this site.
    fn has_scripts_for(&self, site: &Url) -> bool {
        site.scheme() != "file"
            && (self.content_scripts.iter())
                .flat_map(|script| &script.filter.matches)
                .any(|pattern| pattern.matches_site(site))
    }

    /// Whether it may use a document with this address in this tab.
    pub fn may_use(&self, tab: WebViewId, url: &Url) -> bool {
        self.has_access_to(url) || {
            let active = self.active_tab.read();
            active
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .is_some_and(|(id, site)| *id == tab && *site == url.origin().ascii_serialization())
        }
    }

    /// The user has clicked something of the extension's while this page was open.
    pub(super) fn used_on(&self, tab: &WebView) {
        if self.has_permission("activeTab")
            && let Some(url) = tab.url()
            && matches!(url.scheme(), "http" | "https")
        {
            let site = url.origin().ascii_serialization();
            let mut active = self
                .active_tab
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            *active = Some((tab.id(), site.clone()));
            let mut used = (self.used_in.write()).unwrap_or_else(PoisonError::into_inner);
            used.insert((tab.id(), site));
        }
    }

    /// `language` is the user's, such as `en-US`.
    pub fn load(folder: &Path, language: &str) -> Result<Self, Box<dyn Error>> {
        Self::load_from(folder, None, language)
            .map_err(|error| format!("{}: {error}", folder.display()).into())
    }

    /// Reads one that was added from a file, whose folder says nothing about it. `id` is the one
    /// that it is known to have.
    pub(super) fn load_program(
        folder: &Path,
        id: Option<String>,
        language: &str,
    ) -> Result<Self, Box<dyn Error>> {
        let id = match id {
            Some(id) => id,
            None => id_of_program(folder)?,
        };
        Self::load_from(folder, Some(id), language)
    }

    fn load_from(
        folder: &Path,
        id: Option<String>,
        language: &str,
    ) -> Result<Self, Box<dyn Error>> {
        let folder = folder.canonicalize()?;
        let mut json: Value = read_json(&folder.join("manifest.json"))?;
        let manifest: Manifest =
            Deserialize::deserialize(&json).map_err(|error| format!("manifest.json: {error}"))?;
        if !matches!(manifest.manifest_version, 2 | 3) {
            return Err("only manifest versions 2 and 3 are supported".into());
        }

        let id = match (id, &manifest.key) {
            (Some(id), _) => id,
            (None, Some(key)) => id_from_key(key)?,
            (None, None) => extension_id(folder.as_os_str().as_encoded_bytes()),
        };
        let mut messages = match &manifest.default_locale {
            Some(default_locale) => read_messages(&folder, default_locale, language)?,
            None => BTreeMap::new(),
        };
        messages.insert("@@extension_id".into(), id.clone());
        messages.insert("@@ui_locale".into(), language.replace('-', "_"));
        messages.extend(text_direction(language));
        localize(&mut json, &messages);

        let mut verified_dirs = HashSet::new();
        let content_scripts = manifest
            .content_scripts
            .into_iter()
            .map(|script| script.load_cached(&folder, &messages, &mut verified_dirs))
            .collect::<Result<_, _>>()?;
        // Version 2 has the sites among the permissions.
        let Access {
            permissions,
            origins: hosts,
        } = Access::new(&manifest.permissions, manifest.host_permissions);
        let optional = Access::new(
            &manifest.optional_permissions,
            manifest.optional_host_permissions,
        );
        let unsupported = UNSUPPORTED_KEYS
            .into_iter()
            .filter(|key| json.get(key).is_some())
            .chain(
                UNSUPPORTED_PERMISSIONS
                    .into_iter()
                    .filter(|name| permissions.iter().any(|permission| permission == name)),
            )
            .map(str::to_owned)
            .collect();
        let commands = manifest
            .commands
            .into_iter()
            .map(|(name, command)| Command {
                name,
                description: fill_in_messages(&command.description, &messages),
                shortcut: command.shortcut(),
            })
            .collect();
        let accessible = manifest
            .web_accessible_resources
            .into_iter()
            .map(Resources::load)
            .collect::<Result<_, _>>()?;
        let action = manifest
            .action
            .or(manifest.browser_action)
            .or(manifest.page_action);
        let (extension_pages, sandbox) = match manifest.content_security_policy {
            Some(Policy::Text(policy)) => (Some(policy), None),
            Some(Policy::ByUse {
                extension_pages,
                sandbox,
            }) => (extension_pages, sandbox),
            None => (None, None),
        };
        let icon = action
            .as_ref()
            .and_then(|action| best_icon(&action.default_icon))
            .or_else(|| best_icon(&serde_json::json!(manifest.icons)))
            .and_then(|path| {
                resolve_cached(&folder, path.trim_start_matches('/'), Some(&mut verified_dirs)).ok()
            });
        let title = action
            .as_ref()
            .and_then(|action| action.default_title.as_ref())
            .map(|title| fill_in_messages(title, &messages));
        Ok(Self {
            manifest_version: manifest.manifest_version,
            id,
            icon,
            title,
            rule_files: manifest.declarative_net_request.rule_resources,
            name: json["name"].as_str().unwrap_or(&manifest.name).to_owned(),
            content_scripts,
            background: manifest
                .background
                .and_then(|background| background.load(manifest.manifest_version)),
            popup: action
                .and_then(|action| action.default_popup)
                .filter(|popup| !popup.is_empty()),
            options_page: manifest
                .options_ui
                .and_then(|options| options.page)
                .or(manifest.options_page),
            side_panel: (manifest.side_panel)
                .and_then(|panel| panel.default_path)
                .filter(|path| !path.is_empty()),
            commands,
            permissions,
            host_patterns: parse_patterns(&hosts)?,
            hosts,
            optional,
            granted: RwLock::default(),
            active_tab: RwLock::default(),
            used_in: RwLock::default(),
            new_tab: manifest
                .chrome_url_overrides
                .newtab
                .map(|page| page.trim_start_matches('/').to_owned()),
            unsupported,
            version: manifest.version,
            folder,
            accessible,
            content_security_policy: extension_pages
                .unwrap_or_else(|| "script-src 'self'; object-src 'self'".into()),
            sandboxed_pages: manifest.sandbox.pages,
            // A policy that forgets to sandbox the page must not give it the extension's origin.
            sandbox_policy: sandbox
                .filter(|policy| gives_own_origin(policy))
                .unwrap_or_else(|| DEFAULT_SANDBOX_POLICY.into()),
            manifest: json,
            messages,
        })
    }
}

impl Access {
    fn new(permissions: &[Value], hosts: Vec<String>) -> Self {
        let (origins, permissions) = permissions
            .iter()
            .filter_map(|permission| permission.as_str().map(str::to_owned))
            .chain(hosts)
            .partition(|permission| permission == "<all_urls>" || permission.contains("://"));
        Self {
            permissions,
            origins,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.permissions.is_empty() && self.origins.is_empty()
    }
}

impl ManifestBackground {
    fn load(self, manifest_version: u32) -> Option<Background> {
        let persistent = manifest_version == 2 && self.persistent.unwrap_or(true);
        if let Some(page) = self.page {
            return Some(Background {
                page: page.trim_start_matches('/').to_owned(),
                html: None,
                worker: None,
                persistent,
            });
        }
        let kind = match self.kind.as_deref() {
            Some("module") => " type=\"module\"",
            _ => "",
        };
        let scripts: String = self
            .scripts
            .iter()
            .chain(&self.service_worker)
            .map(|script| {
                let script = script
                    .trim_start_matches('/')
                    .replace('&', "&amp;")
                    .replace('"', "&quot;");
                format!("<script{kind} src=\"/{script}\"></script>\n")
            })
            .collect();
        // A service worker's page has the address of its script, for `location`. See `protocol.rs`.
        let page = match &self.service_worker {
            Some(script) => {
                // Some write `./worker.js`, which no address of a page has.
                let script = script.trim_start_matches("./");
                script.trim_start_matches('/').to_owned()
            }
            None => "_generated_background_page.html".to_owned(),
        };
        (!scripts.is_empty()).then(|| Background {
            page,
            html: Some(format!(
                "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\">\n{scripts}</head></html>\n"
            )),
            worker: self.service_worker,
            persistent,
        })
    }
}

impl ManifestCommand {
    fn shortcut(&self) -> String {
        let platform = if cfg!(windows) {
            "windows"
        } else if cfg!(target_os = "macos") {
            "mac"
        } else {
            "linux"
        };
        self.suggested_key
            .get(platform)
            .or_else(|| self.suggested_key.get("default"))
            .cloned()
            .unwrap_or_default()
    }
}

impl Resources {
    fn load(self) -> Result<AccessibleFiles, Box<dyn Error>> {
        let (names, matches) = match self {
            Self::Name(name) => (vec![name], vec!["<all_urls>".to_owned()]),
            Self::Group { resources, matches } => (resources, matches),
        };
        Ok(AccessibleFiles {
            names: names
                .iter()
                .map(|name| name.trim_start_matches('/').to_owned())
                .collect(),
            matches: parse_patterns(&matches)?,
        })
    }
}

impl ManifestContentScript {
    pub(super) fn load(
        self,
        folder: &Path,
        messages: &BTreeMap<String, String>,
    ) -> Result<ContentScript, Box<dyn Error>> {
        let mut verified_dirs = HashSet::new();
        self.load_cached(folder, messages, &mut verified_dirs)
    }

    fn load_cached(
        self,
        folder: &Path,
        messages: &BTreeMap<String, String>,
        verified_dirs: &mut HashSet<PathBuf>,
    ) -> Result<ContentScript, Box<dyn Error>> {
        let mut css = read_sources_cached(folder, &self.css, verified_dirs)?;
        for file in &mut css {
            file.text = fill_in_messages(&file.text, messages);
        }
        let fallback = match (self.match_origin_as_fallback, self.match_about_blank) {
            (Some(true), _) => UserScriptFallback::Origin,
            (None, true) => UserScriptFallback::Creator,
            _ => UserScriptFallback::None,
        };
        // Only the site is known then, as in Chrome.
        let is_whole_site = |pattern: &String| {
            let rest = pattern.split_once("://").map(|(_, rest)| rest);
            pattern == "<all_urls>"
                || rest
                    .is_some_and(|rest| rest.split_once('/').is_some_and(|(_, path)| path == "*"))
        };
        if fallback == UserScriptFallback::Origin && !self.matches.iter().all(is_whole_site) {
            return Err(
                "The path component for scripts with \"match_origin_as_fallback\" must be \"*\"."
                    .into(),
            );
        }
        Ok(ContentScript {
            filter: UserScriptFilter {
                matches: parse_patterns(&self.matches)?,
                exclude_matches: parse_patterns(&self.exclude_matches)?,
                include_globs: self.include_globs,
                exclude_globs: self.exclude_globs,
                all_frames: self.all_frames,
                fallback,
                ..UserScriptFilter::default()
            },
            run_at: match self.run_at {
                RunAt::DocumentStart => UserScriptRunAt::DocumentStart,
                RunAt::DocumentEnd => UserScriptRunAt::DocumentEnd,
                RunAt::DocumentIdle => UserScriptRunAt::DocumentIdle,
            },
            place: match self.world {
                World::Isolated => ScriptPlace::Isolated,
                World::Main => ScriptPlace::Page,
            },
            js: read_sources_cached(folder, &self.js, verified_dirs)?,
            css,
        })
    }
}

/// The path of the smallest picture that is sharp on a button, from a path or an object with
/// paths by size.
pub(super) fn best_icon(icons: &Value) -> Option<String> {
    let Value::Object(by_size) = icons else {
        return icons.as_str().map(str::to_owned);
    };
    let sizes = by_size
        .iter()
        .filter_map(|(size, path)| Some((size.parse::<u32>().ok()?, path.as_str()?)));
    // Twice the 16 pixels that a button has, for screens with small pixels.
    let (_, path) = sizes.min_by_key(|(size, _)| (*size < 32, size.abs_diff(32)))?;
    Some(path.to_owned())
}

pub(super) fn parse_patterns(patterns: &[String]) -> Result<Vec<MatchPattern>, Box<dyn Error>> {
    patterns
        .iter()
        // Chrome skips patterns for schemes that it does not know, such as ftp.
        // An extension's pages are not for other extensions, and `chrome://favicon/` is for
        // pictures alone, see `permissions::ICONS`.
        .filter(|pattern| {
            !["ftp://", "chrome-extension://", "chrome://"]
                .iter()
                .any(|scheme| pattern.starts_with(scheme))
        })
        .map(|pattern| {
            pattern
                .parse()
                .map_err(|error| format!("manifest.json: {pattern}: {error}").into())
        })
        .collect()
}

pub(super) fn read_sources(
    folder: &Path,
    names: &[String],
) -> Result<Vec<SourceFile>, Box<dyn Error>> {
    let mut verified_dirs = HashSet::new();
    read_sources_cached(folder, names, &mut verified_dirs)
}

fn read_sources_cached(
    folder: &Path,
    names: &[String],
    verified_dirs: &mut HashSet<PathBuf>,
) -> Result<Vec<SourceFile>, Box<dyn Error>> {
    names
        .iter()
        .map(|name| {
            let name = name.trim_start_matches('/');
            let text = resolve_cached(folder, name, Some(verified_dirs))
                .and_then(|path| read_text(&path))
                .map_err(|error| format!("{name}: {error}"))?;
            Ok(SourceFile {
                name: name.to_owned(),
                text,
            })
        })
        .collect()
}

/// The path of a file in the extension. Fails if it is anywhere else, also through a link.
pub(super) fn resolve(folder: &Path, name: &str) -> Result<PathBuf, Box<dyn Error>> {
    resolve_cached(folder, name, None)
}

/// Sanderling: resolves a relative path under an already-canonicalized extension `folder` without
/// per-file `Path::canonicalize()` (`NtCreateFile` + `GetFinalPathNameByHandleW` on Windows).
/// Rejects prefixes/root paths, checks each component with `symlink_metadata`, and falls back to
/// `canonicalize()` + `starts_with(folder)` if `..` or any symlink/reparse point is encountered.
fn resolve_cached(
    folder: &Path,
    name: &str,
    mut verified_dirs: Option<&mut HashSet<PathBuf>>,
) -> Result<PathBuf, Box<dyn Error>> {
    let mut parts = Vec::new();
    for component in Path::new(name).components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => parts.push(part),
            Component::ParentDir => return resolve_canonical(folder, name),
            Component::Prefix(_) | Component::RootDir => {
                return Err("this file is outside the extension's folder".into());
            }
        }
    }
    let mut current = folder.to_path_buf();
    let last = parts.len().saturating_sub(1);
    for (index, part) in parts.into_iter().enumerate() {
        current.push(part);
        let is_last = index == last;
        if !is_last
            && verified_dirs
                .as_ref()
                .is_some_and(|dirs| dirs.contains(&current))
        {
            continue;
        }
        let metadata = fs::symlink_metadata(&current)?;
        if is_link(&metadata) {
            return resolve_canonical(folder, name);
        }
        if !is_last
            && metadata.is_dir()
            && let Some(dirs) = verified_dirs.as_deref_mut()
        {
            dirs.insert(current.clone());
        }
    }
    Ok(current)
}

fn resolve_canonical(folder: &Path, name: &str) -> Result<PathBuf, Box<dyn Error>> {
    let path = folder.join(name).canonicalize()?;
    if path.starts_with(folder) {
        Ok(path)
    } else {
        Err("this file is outside the extension's folder".into())
    }
}

#[cfg(windows)]
fn is_link(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    // FILE_ATTRIBUTE_REPARSE_POINT (0x0400) covers symlinks, junctions, and mount points.
    metadata.file_type().is_symlink() || (metadata.file_attributes() & 0x0400) != 0
}

#[cfg(not(windows))]
fn is_link(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

fn read_text(path: &Path) -> Result<String, Box<dyn Error>> {
    let text = fs::read_to_string(path)?;
    Ok(match text.strip_prefix('\u{feff}') {
        Some(text) => text.to_owned(),
        None => text,
    })
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, Box<dyn Error>> {
    let name = path.file_name().unwrap_or_default().display();
    let text = read_text(path).map_err(|error| format!("{name}: {error}"))?;
    serde_json::from_str(&without_comments(&text))
        .map_err(|error| format!("{name}: {error}").into())
}

/// Blanks out `//` and `/* */`, which Chrome allows in an extension's JSON. Keeps line breaks, so
/// that errors still name the right line.
fn without_comments(json: &str) -> String {
    let mut output = String::with_capacity(json.len());
    let mut characters = json.chars().peekable();
    let mut in_string = false;
    while let Some(character) = characters.next() {
        match (character, characters.peek()) {
            ('\\', Some(_)) if in_string => {
                output.push(character);
                output.extend(characters.next());
                continue;
            }
            ('"', _) => in_string = !in_string,
            ('/', Some('/')) if !in_string => {
                while characters.next_if(|&next| next != '\n').is_some() {}
                continue;
            }
            ('/', Some('*')) if !in_string => {
                characters.next();
                let mut previous = ' ';
                for next in characters.by_ref() {
                    if next == '\n' {
                        output.push(next);
                    }
                    if previous == '*' && next == '/' {
                        break;
                    }
                    previous = next;
                }
                continue;
            }
            _ => {}
        }
        output.push(character);
    }
    output
}

/// The first half of the SHA-256 hash, with the letters a to p for the digits 0 to f.
pub(super) fn extension_id(bytes: &[u8]) -> String {
    letters(&Sha256::digest(bytes)[..16])
}

/// Writes bytes as in extensions' ids.
pub(super) fn letters(bytes: &[u8]) -> String {
    bytes
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 15])
        .map(|digit| char::from(b'a' + digit))
        .collect()
}

/// From the `key` in a manifest.
fn id_from_key(key: &str) -> Result<String, Box<dyn Error>> {
    let key = BASE64_STANDARD
        .decode(key.split_whitespace().collect::<String>())
        .map_err(|error| format!("manifest.json: key: {error}"))?;
    Ok(extension_id(&key))
}

/// The id for an extension from a file that is not signed. A new version of it gets the same.
fn id_of_program(folder: &Path) -> Result<String, Box<dyn Error>> {
    #[derive(Deserialize)]
    struct Names {
        name: String,
        key: Option<String>,
        default_locale: Option<String>,
    }
    let names: Names = read_json(&folder.join("manifest.json"))?;
    if let Some(key) = &names.key {
        return id_from_key(key);
    }
    // The name in the extension's own language does not change with the user's.
    let messages = match &names.default_locale {
        Some(locale) => read_messages(folder, locale, locale)?,
        None => BTreeMap::new(),
    };
    let name = fill_in_messages(&names.name, &messages);
    Ok(extension_id(format!("name:{name}").as_bytes()))
}

/// The messages for `en_US`, say, then those for `en`, then those for the default.
fn read_messages(
    folder: &Path,
    default_locale: &str,
    language: &str,
) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
    let locale = language.replace('-', "_");
    let parent = locale.split('_').next().unwrap_or_default().to_owned();
    let mut messages = BTreeMap::new();
    for (locale, required) in [(default_locale, true), (&parent, false), (&locale, false)] {
        // The locale from the manifest must not lead out of the folder.
        if !locale
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(format!("{locale} is not a locale").into());
        }
        let path = folder.join("_locales").join(locale).join("messages.json");
        if !required && !path.exists() {
            continue;
        }
        let file: BTreeMap<String, Message> =
            read_json(&path).map_err(|error| format!("_locales/{locale}/{error}"))?;
        messages.extend(
            file.into_iter()
                .map(|(name, message)| (name.to_lowercase(), message.with_placeholders())),
        );
    }
    Ok(messages)
}

impl Message {
    /// Puts the content of placeholders in place of `$NAME$`.
    fn with_placeholders(self) -> String {
        let placeholders: BTreeMap<_, _> = self
            .placeholders
            .into_iter()
            .map(|(name, placeholder)| (name.to_lowercase(), placeholder.content))
            .collect();
        let mut output = String::with_capacity(self.message.len());
        let mut rest = self.message.as_str();
        while let Some(start) = rest.find('$') {
            output.push_str(&rest[..start]);
            rest = &rest[start..];
            let content = rest[1..].find('$').and_then(|length| {
                let content = placeholders.get(&rest[1..=length].to_lowercase())?;
                Some((content, length + 2))
            });
            let (text, length) = match content {
                Some((content, length)) => (content.as_str(), length),
                None if rest.starts_with("$$") => ("$$", 2),
                None => ("$", 1),
            };
            output.push_str(text);
            rest = &rest[length..];
        }
        output + rest
    }
}

fn text_direction(language: &str) -> [(String, String); 4] {
    let right_to_left = matches!(
        language.split(['-', '_']).next(),
        Some("ar" | "fa" | "he" | "iw" | "ur")
    );
    let (direction, reversed, start, end) = if right_to_left {
        ("rtl", "ltr", "right", "left")
    } else {
        ("ltr", "rtl", "left", "right")
    };
    [
        ("@@bidi_dir".into(), direction.into()),
        ("@@bidi_reversed_dir".into(), reversed.into()),
        ("@@bidi_start_edge".into(), start.into()),
        ("@@bidi_end_edge".into(), end.into()),
    ]
}

fn localize(json: &mut Value, messages: &BTreeMap<String, String>) {
    match json {
        Value::String(text) if text.contains("__MSG_") => *text = fill_in_messages(text, messages),
        Value::Array(items) => items.iter_mut().for_each(|item| localize(item, messages)),
        Value::Object(items) => items.values_mut().for_each(|item| localize(item, messages)),
        _ => {}
    }
}

/// Puts messages in place of `__MSG_name__`. Leaves names that have no message.
pub(super) fn fill_in_messages(text: &str, messages: &BTreeMap<String, String>) -> String {
    const START: &str = "__MSG_";
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(START) {
        output.push_str(&rest[..start]);
        rest = &rest[start + START.len()..];
        let message = rest
            .find("__")
            .and_then(|end| Some((messages.get(&rest[..end].to_lowercase())?, end + 2)));
        match message {
            Some((message, length)) => {
                output.push_str(&message.replace("$$", "$"));
                rest = &rest[length..];
            }
            None => output.push_str(START),
        }
    }
    output + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_made_as_chrome_makes_them() {
        // SHA-256 of nothing starts with e3b0c44298fc1c149afbf4c8996fb924.
        assert_eq!(extension_id(b""), "odlameecjipmbmbejkplpemijjgpljce");
    }

    #[test]
    fn comments() {
        let json = "{ // one\n \"a\": \"http://x/*y*/\\\"//\", /* two\n */ \"b\": 1 }";
        let value: Value = serde_json::from_str(&without_comments(json)).unwrap();
        assert_eq!(value["a"], "http://x/*y*/\"//");
        assert_eq!(value["b"], 1);
    }

    #[test]
    fn messages() {
        let message: Message = serde_json::from_str(
            r#"{ "message": "$$5 for $User$, $1 $x", "placeholders": { "user": { "content": "$2" } } }"#,
        )
        .unwrap();
        assert_eq!(message.with_placeholders(), "$$5 for $2, $1 $x");

        let messages = BTreeMap::from([("name".to_owned(), "Tweaks".to_owned())]);
        assert_eq!(
            fill_in_messages("a __MSG_Name__ b __MSG_other__", &messages),
            "a Tweaks b __MSG_other__"
        );
    }

    #[test]
    fn scripts_belong_to_sites() {
        let extension = Extension::load(Path::new("tests/extension"), "en").unwrap();
        let can = |url: &str| {
            let url = Url::parse(url).unwrap();
            extension.has_scripts_for(&url) || extension.has_access_to(&url)
        };
        for own in [
            "http://127.0.0.1/a",
            "http://127.0.0.1:81/b?c",
            "http://plain.example/",
        ] {
            assert!(can(own), "{own}");
        }
        for other in [
            "http://evil.example/",
            "http://evil.example/127.0.0.1/",
            "file:///a",
            "about:blank",
        ] {
            assert!(!can(other), "{other}");
        }
    }
}
