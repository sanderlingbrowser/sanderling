//! The functions of the `chrome` API that the browser carries out for an extension's own pages.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use image::DynamicImage;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use net_traits::pub_domains::reg_suffix;
use sanderling_media::capture;
use serde_json::{Map, Value, json};
use servo::user_contents::MatchPattern;
use servo::{LoadStatus, Sites, StorageType, StringRequest, WebView, WebViewId, WorldMessage};
use url::Url;

use super::cookies;
use super::downloads;
use super::idle;
use super::manifest::{Access, ContentScript, Extension, best_icon, resolve};
use super::permissions;
use super::session::{Alarm, Audience, document_id, frame_id, milliseconds};
use super::{Button, EmptyTab, Extensions, Icon, Installed, SITE_WORLD, TabTarget};

/// What a picture that a script has drawn starts with, as `api.js` sends it.
const PIXELS: &str = "data:image/png;base64,";
/// In letters. Buttons are small, and scripts are asked for no more than twice their size.
const LARGEST_ICON: usize = 1 << 20;
/// The same as in Chrome.
const MOST_TOP_SITES: usize = 10;

/// None for undefined.
pub(super) type Answer = Result<Option<Value>, String>;

/// Above the ids of all real windows, plus the id of a tab: that of a tab that an extension has
/// opened as a small window.
pub(super) const POPUP_WINDOWS: u64 = 1 << 30;

impl Extensions {
    pub(super) fn tab_id(&self, webview: WebViewId) -> u64 {
        *self.tab_ids.borrow_mut().entry(webview).or_insert_with(|| {
            let environment = self.environment.borrow();
            let key = (environment.as_ref()).and_then(|it| it.tabs.key(webview));
            let id = match key {
                Some(key) => self.kept_id(key),
                None => self.new_id(),
            };
            self.rules.set_tab(webview, id);
            id
        })
    }

    fn new_id(&self) -> u64 {
        let id = self.last_tab_id.get() + 1;
        self.last_tab_id.set(id);
        id
    }

    /// The id of a tab that may have no page yet.
    pub(super) fn kept_id(&self, key: u64) -> u64 {
        *(self.kept_ids.borrow_mut().entry(key)).or_insert_with(|| self.new_id())
    }

    pub(super) fn empty_tabs(&self) -> Vec<EmptyTab> {
        self.environment()
            .map(|environment| environment.tabs.empty())
            .unwrap_or_default()
    }

    /// As Chrome describes one with its page for new tabs.
    fn describe_empty(&self, tab: &EmptyTab, extension: &Extension) -> Value {
        let mut details = json!({
            "id": self.kept_id(tab.key), "index": tab.index, "windowId": tab.window,
            "active": true, "highlighted": true, "selected": true, "pinned": false, "audible": false,
            "mutedInfo": { "muted": false }, "discarded": false, "autoDiscardable": true,
            "incognito": false, "groupId": self.group_of(self.kept_id(tab.key)), "status": "complete",
        });
        if extension.has_permission("tabs") {
            details["url"] = json!("chrome://newtab/");
            details["title"] = json!("New Tab");
        }
        details
    }

    /// All tabs, as scripts know them.
    fn describe_tabs(&self, extension: &Extension) -> Vec<Value> {
        let tabs = self.tabs();
        let empty = self.empty_tabs();
        let empty = empty.iter().map(|tab| self.describe_empty(tab, extension));
        let all = tabs.iter().map(|tab| self.describe_tab(tab, extension));
        all.chain(empty).collect()
    }

    pub(super) fn tabs(&self) -> Vec<WebView> {
        self.environment()
            .map(|environment| environment.tabs.all())
            .unwrap_or_default()
    }

    /// Whether it is a tab, and not a popup or a background page.
    pub(super) fn is_tab(&self, webview: WebViewId) -> bool {
        self.tabs().iter().any(|tab| tab.id() == webview)
    }

    pub(super) fn tab(&self, id: u64) -> Result<WebView, String> {
        self.tabs()
            .into_iter()
            .find(|tab| self.tab_id(tab.id()) == id)
            .ok_or_else(|| format!("No tab with id: {id}."))
    }

    /// The ids of the windows, and that of the one that was used last.
    pub(super) fn windows(&self) -> (Vec<u64>, u64) {
        self.environment()
            .map_or((vec![1], 1), |environment| environment.tabs.windows())
    }

    pub(super) fn current_window(&self) -> u64 {
        self.windows().1
    }

    /// The window that a tab is in. One that has just left it was in the last used one, most
    /// likely.
    pub(super) fn window_of(&self, tab: WebViewId) -> u64 {
        self.environment()
            .and_then(|environment| environment.tabs.place(tab))
            .map_or_else(|| self.current_window(), |place| place.window)
    }

    pub(super) fn active(&self) -> Option<WebView> {
        let active = self.environment()?.tabs.active()?;
        self.tabs().into_iter().find(|tab| tab.id() == active)
    }

    /// Call this when the user clicks on something of the extension's.
    pub(super) fn used_tab(&self, extension: &Extension) -> Option<Value> {
        let tab = self.active()?;
        extension.used_on(&tab);
        Some(self.describe_tab(&tab, extension))
    }

    /// Whether the extension may run scripts in the page of a tab.
    pub(super) fn may_use_tab(&self, extension: &Extension, id: u64) -> bool {
        let tab = self.tab(id).ok();
        tab.and_then(|tab| Some(extension.may_use(tab.id(), &tab.url()?)))
            .unwrap_or(false)
    }

    pub(super) fn audience(&self, target: TabTarget) -> Option<Audience> {
        Some(Audience::Tab {
            webview: self.tab(target.tab).ok()?.id(),
            frame: target.frame,
            document: target.document,
        })
    }

    pub(super) fn describe_tab(&self, tab: &WebView, extension: &Extension) -> Value {
        let place = self
            .environment()
            .and_then(|environment| environment.tabs.place(tab.id()));
        let (window, index, is_active) = match place {
            Some(place) => (place.window, Some(place.index), place.is_active),
            None => (
                self.current_window(),
                self.tabs().iter().position(|other| other.id() == tab.id()),
                self.environment()
                    .is_some_and(|environment| environment.tabs.active() == Some(tab.id())),
            ),
        };
        let asleep = self
            .environment()
            .and_then(|environment| environment.tabs.asleep(tab.id()));
        let is_pinned =
            (self.environment()).is_some_and(|environment| environment.tabs.is_pinned(tab.id()));
        let size = tab.size();
        let mut details = json!({
            "id": self.tab_id(tab.id()),
            "index": index,
            "windowId": window,
            "active": is_active,
            "highlighted": is_active,
            "selected": is_active,
            "pinned": is_pinned,
            "audible": capture::is_audible(tab.id()),
            "mutedInfo": { "muted": false },
            "discarded": asleep.is_some(),
            "autoDiscardable": true,
            "incognito": false,
            "groupId": self.group_of(self.tab_id(tab.id())),
            "status": if asleep.is_some() { "unloaded" } else { status(tab) },
            "width": size.width,
            "height": size.height,
        });
        // Where the user is shows only to extensions that may know it.
        let (url, title) = match asleep {
            Some((url, title)) => (Some(url), title),
            None => (tab.url(), tab.page_title().unwrap_or_default()),
        };
        // One that has only just opened has no address yet, which is an empty one for scripts.
        let may_know = extension.has_permission("tabs")
            || (url.as_ref())
                .is_some_and(|url| extension.may_use(tab.id(), url) || extension.owns(url));
        if may_know {
            details["url"] = json!(url.map_or(String::new(), String::from));
            details["title"] = json!(title);
        }
        details
    }

    /// `MessageSender`, as JSON.
    pub(super) fn sender(
        &self,
        extension: &Extension,
        webview: &WebView,
        from: &WorldMessage,
    ) -> String {
        let origin = if extension.owns(&from.url) {
            format!("chrome-extension://{}", extension.id)
        } else {
            from.site.origin().ascii_serialization()
        };
        let mut sender = json!({ "url": from.url, "origin": origin });
        // Websites have no id.
        if from.world != SITE_WORLD {
            sender["id"] = json!(extension.id);
        }
        if self.tabs().iter().any(|tab| tab.id() == webview.id()) {
            sender["tab"] = self.describe_tab(webview, extension);
            sender["frameId"] = json!(frame_id(from.document, from.is_top_level));
            sender["documentId"] = json!(document_id(from.document));
            sender["documentLifecycle"] = json!("active");
        }
        sender.to_string()
    }

    pub(super) fn describe_button(&self, installed: &Installed) -> Option<Button> {
        let extension = &*installed.extension;
        // An empty tab has no page, but the buttons are there all the same.
        let active = self.active().map(|tab| tab.id());
        let get = |property| installed.action(property, active.map(|tab| self.tab_id(tab)));
        let text = |property| get(property).and_then(|value| value.as_str().map(str::to_owned));
        let shows_count = {
            let rule_sets = installed.rule_sets.borrow();
            rule_sets.as_ref().is_some_and(|sets| sets.shows_count)
        };
        let blocked = active.map_or(0, |tab| self.rules.blocked(tab, &extension.id));
        let blocked = match blocked {
            count if shows_count && count > 0 => count.to_string(),
            _ => String::new(),
        };
        Some(Button {
            title: text("title")
                .or_else(|| extension.title.clone())
                .unwrap_or_else(|| extension.name.clone()),
            icon: text("icon")
                .and_then(|icon| match icon.strip_prefix(PIXELS) {
                    Some(picture) => Some(Icon::Data(picture.to_owned())),
                    None => resolve(&extension.folder, icon.trim_start_matches('/'))
                        .ok()
                        .map(Icon::File),
                })
                .or_else(|| extension.icon.clone().map(Icon::File)),
            badge: text("badge")
                .filter(|badge| !badge.is_empty())
                .unwrap_or(blocked),
            badge_background: get("badge background").unwrap_or_default(),
            enabled: get("enabled").is_none_or(|enabled| enabled != false),
        })
    }

    /// The page to show for an extension's button.
    pub(super) fn popup(&self, installed: &Installed) -> Option<Url> {
        let tab = self.active().map(|tab| self.tab_id(tab.id()));
        let set = installed.action("popup", tab);
        let popup = match &set {
            Some(popup) => popup.as_str(),
            None => installed.extension.popup.as_deref(),
        };
        installed
            .extension
            .url(popup.filter(|popup| !popup.is_empty())?)
    }
}

impl Installed {
    /// Carries out `chrome.{api}(...args)`.
    pub(super) fn call(
        &self,
        extensions: &Extensions,
        webview: &WebView,
        api: &str,
        args: &[Value],
    ) -> Answer {
        let extension = &*self.extension;
        let (namespace, name) = api.split_once('.').unwrap_or((api, ""));
        let first = args.first().unwrap_or(&Value::Null);
        match (namespace, name) {
            ("tabs", _) => self.call_tabs(extensions, webview, name, args),
            ("debugger", _) => self.call_debugger(extensions, name, args),
            ("tabGroups", _) => self.call_tab_groups(extensions, name, args),
            ("windows", _) => self.call_windows(extensions, name, args),
            ("alarms", _) => self.call_alarms(name, args),
            ("action", _) => self.call_action(extensions, name, first),

            ("runtime", "getPlatformInfo") => {
                let os = match std::env::consts::OS {
                    "windows" => "win",
                    "macos" => "mac",
                    other => other,
                };
                let arch = match std::env::consts::ARCH {
                    "x86_64" => "x86-64",
                    "aarch64" => "arm64",
                    "x86" => "x86-32",
                    other => other,
                };
                answer(json!({ "os": os, "arch": arch, "nacl_arch": arch }))
            }
            ("runtime", "openOptionsPage") => {
                let page = extension
                    .options_page
                    .as_ref()
                    .and_then(|page| extension.url(page))
                    .ok_or("Could not create an options page.")?;
                extensions.open_tab(page, true)?;
                Ok(None)
            }
            // It would open when the extension is removed, which Sanderling leaves to the user.
            ("runtime", "setUninstallURL") => Ok(None),
            // The browser looks for them by itself, so this is as new as it gets.
            ("runtime", "requestUpdateCheck") => {
                answer(match extensions.waiting_version(&extension.id) {
                    Some(version) => json!({ "status": "update_available", "version": version }),
                    None => json!({ "status": "no_update", "version": "" }),
                })
            }
            ("runtime", "reload") if extensions.update_now(&extension.id) => Ok(None),
            ("runtime", "reload") => {
                self.close_offscreen(extensions);
                extensions.forget_panels_of(&extension.id);
                let mut session = self.session.borrow_mut();
                session.sleep();
                session.installed(&|extension| extensions.open(extension));
                Ok(None)
            }
            ("runtime", "getPanels") => answer(extensions.panel_contexts(self)),
            ("sidePanel", _) => self.call_side_panel(extensions, name, first),

            // Content scripts run on local files if they ask to.
            ("extension", "isAllowedFileSchemeAccess") => answer(json!(false)),
            ("extension", "isAllowedIncognitoAccess") => answer(json!(false)),

            ("permissions", "contains") => {
                let missing = permissions::missing(extension, permissions::wanted(first)?);
                answer(json!(missing.is_empty()))
            }
            ("permissions", "getAll") => answer(json!(extension.access())),
            ("permissions", "remove") => {
                let unwanted = permissions::wanted(first)?;
                let mut access = extension.granted_access();
                let is_unwanted = |has: &Access| {
                    unwanted
                        .permissions
                        .iter()
                        .all(|name| has.permissions.contains(name))
                        && unwanted
                            .origins
                            .iter()
                            .all(|origin| has.origins.contains(origin))
                };
                if !is_unwanted(&access) {
                    let has_it = permissions::missing(extension, unwanted).is_empty();
                    return if has_it {
                        Err("You cannot remove required permissions.".into())
                    } else {
                        answer(json!(false))
                    };
                }
                access
                    .permissions
                    .retain(|name| !unwanted.permissions.contains(name));
                access
                    .origins
                    .retain(|origin| !unwanted.origins.contains(origin));
                extensions.change_access(self, access)?;
                let args = json!([unwanted]).to_string();
                self.fire(extensions, "permissions.onRemoved", &args);
                answer(json!(true))
            }

            ("commands", "getAll") => answer(
                extension
                    .commands
                    .iter()
                    .map(|command| {
                        json!({
                            "name": command.name,
                            "description": command.description,
                            "shortcut": command.shortcut,
                        })
                    })
                    .collect(),
            ),

            ("webNavigation", "getFrame" | "getAllFrames") => {
                let Some(tab) = first["tabId"]
                    .as_u64()
                    .and_then(|id| extensions.tab(id).ok())
                else {
                    return answer(Value::Null);
                };
                let mut frames = self.session.borrow().frames(tab.id());
                if !frames.iter().any(|frame| frame["frameId"] == 0) {
                    frames.push(json!({
                        "frameId": 0,
                        "parentFrameId": -1,
                        "url": tab.url(),
                        "errorOccurred": false,
                    }));
                }
                if name == "getAllFrames" {
                    return answer(json!(frames));
                }
                let wanted = |frame: &Value| match &first["documentId"] {
                    Value::Null => frame["frameId"] == first["frameId"],
                    id => frame["documentId"] == *id,
                };
                answer(json!(frames.into_iter().find(wanted)))
            }

            ("contextMenus", _) => match &mut *self.menus.borrow_mut() {
                Some(menus) => menus.call(name, args),
                None => Err("The extension does not have the permission for this.".into()),
            },
            ("bookmarks", _) => {
                let mut bookmarks = extensions.bookmarks.borrow_mut();
                let Some(all) = &mut *bookmarks else {
                    return Err("The extension does not have the permission for this.".into());
                };
                let (value, events) = all.call(name, args)?;
                drop(bookmarks);
                extensions.bookmark_events(&events);
                answer(value)
            }
            ("cookies", "getAllCookieStores") => {
                let tabs = extensions.tabs();
                let tabs: Vec<_> = tabs.iter().map(|tab| extensions.tab_id(tab.id())).collect();
                answer(json!([{ "id": cookies::STORE, "tabIds": tabs }]))
            }
            ("cookies", _) => cookies::call(extension, name, first).map(Some),
            ("notifications", _) => {
                let mut notifications = self.notifications.borrow_mut();
                let done = notifications.call(extension, name, args)?;
                drop(notifications);
                extensions.notifications_changed.set(true);
                extensions.notifications_closed(self, &done.closed, false);
                answer(done.answer)
            }
            ("downloads", _) => {
                let downloads = extensions.served.downloads();
                let downloads = downloads.ok_or("Nothing can be saved here.")?;
                downloads::call(downloads, extension, name, first).map(Some)
            }
            ("proxy", _) => extensions.call_proxy(extension, name, first),
            ("idle", "queryState") => {
                let limit = idle::limit(first)?;
                let state = idle::state(extensions.last_input.get(), Instant::now(), limit);
                answer(json!(state.name()))
            }
            ("idle", "setDetectionInterval") => {
                self.idle.borrow_mut().set_limit(idle::limit(first)?);
                Ok(None)
            }
            ("management", "getAll") => {
                let all = extensions.all();
                answer(
                    all.iter()
                        .map(|it| describe_extension(&it.extension))
                        .collect(),
                )
            }
            ("management", "get") => {
                let id = first.as_str().unwrap_or_default();
                let found = extensions.get(id);
                let found =
                    found.ok_or_else(|| format!("Failed to find extension with id {id}."))?;
                answer(describe_extension(&found.extension))
            }
            ("history", _) => extensions.change_history(name, first),
            ("topSites", "get") => {
                let past = extensions.history.borrow().clone();
                let pages = past.map_or_else(Vec::new, |past| past.favorites(MOST_TOP_SITES));
                let pages = pages.into_iter();
                answer(
                    pages
                        .map(|(url, title)| json!({ "url": url, "title": title }))
                        .collect(),
                )
            }
            ("search", "query") => {
                let words = first["text"].as_str().unwrap_or_default().trim();
                let url = Some(words).filter(|words| !words.is_empty());
                let environment = extensions.environment().ok_or("There are no tabs.")?;
                let url = url.and_then(|words| environment.tabs.search(words));
                let url = url.ok_or("The query needs a text.")?;
                let tab = match first["tabId"].as_u64() {
                    Some(id) => Some(extensions.tab(id)?),
                    None if matches!(first["disposition"].as_str(), None | Some("CURRENT_TAB")) => {
                        extensions.active()
                    }
                    None => None,
                };
                match tab {
                    Some(tab) => tab.load(url),
                    None => {
                        extensions.open_tab(url, true)?;
                    }
                }
                Ok(None)
            }
            ("browsingData", "remove") => {
                clear_data(extensions, first, args.get(1).unwrap_or(&Value::Null))
            }
            // The page finds out about the screen. This is only for the permission.
            ("system", "display.getInfo") => Ok(None),
            ("fontSettings", "getFontList") => answer(json!([])),
            ("declarativeNetRequest", _) => match &mut *self.rule_sets.borrow_mut() {
                Some(rule_sets) => {
                    extensions.buttons_changed.set(true);
                    rule_sets.call(name, first)
                }
                None => Err("The extension does not have the permission for this.".into()),
            },
            ("scripting" | "userScripts", _) => {
                let is_user = namespace == "userScripts";
                let registered = if is_user {
                    &self.user_scripts
                } else {
                    &self.registered
                };
                let mut registered = registered.borrow_mut();
                let (Some(registered), Some(environment)) =
                    (registered.as_mut(), extensions.environment())
                else {
                    return Err("The extension does not have the permission for this.".into());
                };
                let prepare = |script: &ContentScript| self.prepare(script);
                registered.call(name, first, &environment.content, &prepare)
            }
            _ => Err(format!("Sanderling does not support chrome.{api} yet.")),
        }
    }

    fn call_tabs(
        &self,
        extensions: &Extensions,
        webview: &WebView,
        name: &str,
        args: &[Value],
    ) -> Answer {
        let extension = &*self.extension;
        let describe = |tab: &WebView| extensions.describe_tab(tab, extension);
        // Several functions have an optional tab id before their other argument.
        let tab_or_active = || match args.first().and_then(Value::as_u64) {
            Some(id) => extensions.tab(id),
            None => extensions.active().ok_or_else(|| "No active tab.".into()),
        };
        let details = args.iter().rfind(|arg| arg.is_object());
        let details = details.unwrap_or(&Value::Null);
        if matches!(name, "get" | "update" | "remove") {
            let wanted = args.first().and_then(Value::as_u64);
            let empty = extensions.empty_tabs();
            let empty = empty.iter().find(|tab| match wanted {
                Some(id) => extensions.kept_id(tab.key) == id,
                None => name == "update" && tab.window == extensions.current_window(),
            });
            if let Some(tab) = empty {
                let tabs = extensions.environment().ok_or("There are no tabs.")?.tabs;
                match name {
                    "remove" => {
                        tabs.close_empty(tab.key)?;
                        return Ok(None);
                    }
                    "update" => {
                        if let Some(url) = self.address(&details["url"])? {
                            tabs.fill(tab.key, url)?;
                        }
                    }
                    _ => {}
                }
                return answer(extensions.describe_empty(tab, extension));
            }
        }
        match name {
            "query" => {
                // `parse_patterns` leaves out those for an extension's own pages. No pattern at all
                // means every tab.
                let mut patterns = Vec::new();
                for text in strings(&details["url"]) {
                    let pattern: MatchPattern = (text.parse())
                        .map_err(|error| format!("Invalid url pattern '{text}': {error}"))?;
                    patterns.push(pattern);
                }
                let current = extensions.current_window();
                let mut tabs = extensions.describe_tabs(extension);
                self.set_popups_apart(extensions, &mut tabs, details);
                let names_popup = (details["windowId"].as_u64()).is_some_and(|id| id > POPUP_WINDOWS);
                answer(
                    tabs.into_iter()
                        .map(|tab| match names_popup {
                            true => self.in_own_window(extensions, tab),
                            false => tab,
                        })
                        .filter(|tab| is_wanted(tab, details, current))
                        .filter(|tab| {
                            patterns.is_empty()
                                || tab["url"]
                                    .as_str()
                                    .and_then(|url| Url::parse(url).ok())
                                    .is_some_and(|url| patterns.iter().any(|p| p.matches(&url)))
                        })
                        .map(|tab| self.in_own_window(extensions, tab))
                        .collect(),
                )
            }
            "get" => answer(self.in_own_window(extensions, describe(&tab_or_active()?))),
            "getCurrent" => Ok(extensions
                .tabs()
                .iter()
                .find(|tab| tab.id() == webview.id())
                .map(describe)),
            "create" => {
                let url = self.address(&details["url"])?;
                let url = url.unwrap_or_else(blank);
                let active = details["active"].as_bool().unwrap_or(true);
                let tab = extensions.open_tab(url, active)?;
                if details["pinned"] == true
                    && let Some(environment) = extensions.environment()
                {
                    environment.tabs.set_pinned(tab.id(), true)?;
                }
                answer(describe(&tab))
            }
            "update" => {
                let tab = tab_or_active()?;
                if let Some(url) = self.address(&details["url"])? {
                    tab.load(url);
                }
                if details["active"] == true || details["highlighted"] == true {
                    let environment = extensions.environment().ok_or("There are no tabs.")?;
                    environment.tabs.activate(tab.id())?;
                }
                if let Some(is_pinned) = details["pinned"].as_bool() {
                    let environment = extensions.environment().ok_or("There are no tabs.")?;
                    environment.tabs.set_pinned(tab.id(), is_pinned)?;
                }
                answer(describe(&tab))
            }
            "reload" => {
                tab_or_active()?.reload();
                Ok(None)
            }
            "goBack" => {
                let tab = tab_or_active()?;
                if !tab.can_go_back() {
                    return Err("Cannot find a next page in history.".into());
                }
                tab.go_back(1);
                Ok(None)
            }
            "goForward" => {
                let tab = tab_or_active()?;
                if !tab.can_go_forward() {
                    return Err("Cannot find a next page in history.".into());
                }
                tab.go_forward(1);
                Ok(None)
            }
            "duplicate" => {
                let url = tab_or_active()?.url().unwrap_or_else(blank);
                answer(describe(&extensions.open_tab(url, true)?))
            }
            "getZoom" => answer(json!(tab_or_active()?.page_zoom())),
            "setZoom" => {
                let tab = tab_or_active()?;
                let zoom = args.iter().rev().find_map(Value::as_f64).unwrap_or(1.0);
                // 0 is for the usual size.
                let zoom = if zoom == 0.0 { 1.0 } else { zoom };
                tab.set_page_zoom(zoom.clamp(0.25, 5.0) as f32);
                Ok(None)
            }
            "remove" => {
                let environment = extensions.environment().ok_or("There are no tabs.")?;
                let ids = args.first().unwrap_or(&Value::Null);
                let ids = ids
                    .as_array()
                    .map_or(std::slice::from_ref(ids), Vec::as_slice);
                for id in ids {
                    let tab = extensions.tab(id.as_u64().ok_or("Invalid tab id.")?)?;
                    environment.tabs.close(tab.id())?;
                }
                Ok(None)
            }
            "highlight" => {
                let wanted = match &details["tabs"] {
                    Value::Array(all) => all.first().and_then(Value::as_u64),
                    one => one.as_u64(),
                };
                let window = details["windowId"].as_u64();
                let window = window.unwrap_or_else(|| extensions.current_window());
                let tabs = extensions.tabs();
                let is_it = |tab: &&WebView| {
                    let tab = extensions.describe_tab(tab, extension);
                    tab["windowId"] == window && tab["index"].as_u64() == wanted
                };
                let tab = tabs.iter().find(is_it);
                let tab = tab.ok_or("No tab at this index.")?;
                let environment = extensions.environment().ok_or("There are no tabs.")?;
                environment.tabs.activate(tab.id())?;
                Ok(None)
            }
            "group" | "ungroup" | "move" => self.arrange_tabs(extensions, name, args),
            "detectLanguage" => answer(json!("und")),
            _ => Err(format!(
                "Sanderling does not support chrome.tabs.{name} yet."
            )),
        }
    }

    /// An address from a script. Relative ones are in the extension.
    fn address(&self, value: &Value) -> Result<Option<Url>, String> {
        let Some(text) = value.as_str() else {
            return Ok(None);
        };
        // The page for a new tab.
        if matches!(
            text.trim_end_matches('/'),
            "chrome://newtab" | "chrome://new-tab-page"
        ) {
            return Ok(Some(blank()));
        }
        let url = match Url::parse(text) {
            Ok(url) => Some(url),
            Err(_) => self.extension.url(text),
        };
        // Not `javascript:`, nor files of the user's.
        url.filter(|url| {
            matches!(url.scheme(), "http" | "https" | "data")
                || url.as_str() == "about:blank"
                || self.extension.owns(url)
        })
        .map(Some)
        .ok_or_else(|| format!("Invalid url: \"{text}\"."))
    }

    /// What an extension opens as a small window is a tab here. For `chrome.tabs.query` it is still
    /// in a window of its own, so the tab that was active before it still is in the other one.
    fn set_popups_apart(&self, extensions: &Extensions, tabs: &mut Vec<Value>, query: &Value) {
        let popups = self.popup_tabs.borrow();
        let popups: Vec<(u64, u64)> = (popups.iter())
            .map(|(popup, below)| (extensions.tab_id(*popup), *below))
            .collect();
        let below = |tab: &Value| {
            let is_same = |(popup, _): &&(u64, u64)| tab["id"] == *popup;
            popups.iter().find(is_same).map(|(_, below)| *below)
        };
        let names_window = ["currentWindow", "lastFocusedWindow"];
        if names_window.iter().all(|name| query[name].is_null()) && query["windowId"] != -2 {
            let is_active = |tab: &&Value| tab["active"] == true;
            let shown: Vec<_> = tabs.iter().filter(is_active).filter_map(below).collect();
            for tab in tabs.iter_mut() {
                if shown.iter().any(|id| tab["id"] == *id) {
                    tab["active"] = json!(true);
                    tab["highlighted"] = json!(true);
                }
            }
        }
        if let Some(ty) = query["windowType"].as_str() {
            tabs.retain(|tab| ty == if below(tab).is_some() { "popup" } else { "normal" });
        }
    }

    /// What a tab is for the extension that has opened it as a small window: the only one of a
    /// window of its own. Extensions close such a window by its id, which must not be that of the
    /// window with the user's tabs.
    fn in_own_window(&self, extensions: &Extensions, mut tab: Value) -> Value {
        let id = tab["id"].as_u64().unwrap_or_default();
        let popups = self.popup_tabs.borrow();
        if (popups.iter()).any(|(popup, _)| extensions.tab_id(*popup) == id) {
            tab["windowId"] = json!(POPUP_WINDOWS + id);
            tab["index"] = json!(0);
        }
        tab
    }

    /// The tab that the extension has opened as the small window with this id.
    fn popup_window(&self, extensions: &Extensions, id: Option<u64>) -> Option<WebView> {
        let tab = extensions.tab(id?.checked_sub(POPUP_WINDOWS)?).ok()?;
        let popups = self.popup_tabs.borrow();
        popups.iter().any(|(popup, _)| *popup == tab.id()).then_some(tab)
    }

    fn call_windows(&self, extensions: &Extensions, name: &str, args: &[Value]) -> Answer {
        let details = args.iter().rfind(|arg| arg.is_object());
        let details = details.unwrap_or(&Value::Null);
        let (ids, current) = extensions.windows();
        let describe = |id: u64| {
            let mut window = json!({
                "id": id,
                "focused": id == current,
                "alwaysOnTop": false,
                "incognito": false,
                "type": "normal",
                "state": "normal",
            });
            if details["populate"] == true {
                window["tabs"] = extensions
                    .describe_tabs(&self.extension)
                    .into_iter()
                    .filter(|tab| tab["windowId"] == id)
                    .collect();
            }
            window
        };
        let describe_popup = |tab: &WebView| {
            let tab = extensions.describe_tab(tab, &self.extension);
            let tab = self.in_own_window(extensions, tab);
            let mut window = describe(current);
            window["id"] = tab["windowId"].clone();
            window["type"] = json!("popup");
            window["focused"] = tab["active"].clone();
            window["tabs"] = json!([tab]);
            window
        };
        let popup = self.popup_window(extensions, args.first().and_then(Value::as_u64));
        match (name, popup) {
            ("get" | "update", Some(tab)) => {
                if name == "update" && details["focused"] == true {
                    let environment = extensions.environment().ok_or("There are no tabs.")?;
                    environment.tabs.activate(tab.id())?;
                }
                let mut window = describe_popup(&tab);
                if details["populate"] != true {
                    window.as_object_mut().map(|window| window.remove("tabs"));
                }
                return answer(window);
            }
            ("remove", Some(tab)) => {
                let environment = extensions.environment().ok_or("There are no tabs.")?;
                environment.tabs.close(tab.id())?;
                return Ok(None);
            }
            _ => {}
        }
        match name {
            "get" | "update" => {
                let wanted = args.first().and_then(Value::as_i64);
                let id = match wanted {
                    // -2 is for the current window.
                    None | Some(-2) => Some(current),
                    Some(wanted) => ids.into_iter().find(|id| *id as i64 == wanted),
                };
                answer(describe(id.ok_or("There is no window with this id.")?))
            }
            "getCurrent" | "getLastFocused" => answer(describe(current)),
            "getAll" => answer(ids.into_iter().map(describe).collect()),
            // Its pages open in tabs of the window that is there.
            "create" => {
                let url = match &details["url"] {
                    Value::Array(urls) => urls.first().unwrap_or(&Value::Null),
                    url => url,
                };
                let url = self.address(url)?.unwrap_or_else(blank);
                let is_popup = matches!(details["type"].as_str(), Some("popup" | "panel"));
                let below = is_popup.then(|| {
                    let tabs = extensions.describe_tabs(&self.extension);
                    let is_below = |tab: &&Value| tab["windowId"] == current && tab["active"] == true;
                    tabs.iter().find(is_below).and_then(|tab| tab["id"].as_u64())
                });
                let tab = extensions.open_tab(url, true)?;
                if is_popup {
                    // Without another tab there is none below it, which no id is.
                    let below = below.flatten().unwrap_or_default();
                    let mut popups = self.popup_tabs.borrow_mut();
                    popups.retain(|(popup, _)| extensions.is_tab(*popup));
                    popups.push((tab.id(), below));
                    drop(popups);
                    return answer(describe_popup(&tab));
                }
                self.window_tabs.borrow_mut().push((current, tab.id()));
                let mut window = describe(current);
                window["tabs"] = json!([extensions.describe_tab(&tab, &self.extension)]);
                answer(window)
            }
            // Only what the extension has opened as a window, and of that the last. The others in
            // it are the user's.
            "remove" => {
                let id = args.first().and_then(Value::as_u64);
                let mut tabs = self.window_tabs.borrow_mut();
                // The user may have closed some.
                tabs.retain(|(_, tab)| extensions.is_tab(*tab));
                let last = tabs.iter().rposition(|(window, _)| Some(*window) == id);
                let last = last.ok_or("The extension can only close windows that it has opened.")?;
                let (_, tab) = tabs.remove(last);
                drop(tabs);
                let environment = extensions.environment().ok_or("There are no tabs.")?;
                environment.tabs.close(tab)?;
                Ok(None)
            }
            _ => Err(format!(
                "Sanderling does not support chrome.windows.{name} yet."
            )),
        }
    }

    fn call_alarms(&self, name: &str, args: &[Value]) -> Answer {
        let alarm_name = args.first().and_then(Value::as_str).unwrap_or_default();
        let mut session = self.session.borrow_mut();
        match name {
            "create" => {
                let details = args.get(1).unwrap_or(&Value::Null);
                let period = details["periodInMinutes"].as_f64();
                let wait = details["delayInMinutes"].as_f64().or(period);
                let scheduled_time = match (details["when"].as_f64(), wait) {
                    (Some(when), _) => when,
                    // As in Chrome, not more often than twice a minute.
                    (None, Some(minutes)) => milliseconds() + minutes.max(0.5) * 60_000.0,
                    (None, None) => return Err("The alarm has no time.".into()),
                };
                let alarm = Alarm {
                    name: alarm_name.to_owned(),
                    scheduled_time,
                    period_in_minutes: period.map(|minutes| minutes.max(0.5)),
                };
                session.change_alarms(|alarms| alarms.insert(alarm.name.clone(), alarm));
                Ok(None)
            }
            "get" => Ok(session.alarms().get(alarm_name).map(|alarm| json!(alarm))),
            "getAll" => answer(
                session
                    .alarms()
                    .values()
                    .map(|alarm| json!(alarm))
                    .collect(),
            ),
            "clear" => {
                let removed = session.change_alarms(|alarms| alarms.remove(alarm_name));
                answer(json!(removed.is_some()))
            }
            "clearAll" => {
                session.change_alarms(|alarms| alarms.clear());
                answer(json!(true))
            }
            _ => Err(format!(
                "Sanderling does not support chrome.alarms.{name} yet."
            )),
        }
    }

    /// What was set for this tab, or else for all of them.
    fn action(&self, property: &str, tab: Option<u64>) -> Option<Value> {
        let session = self.session.borrow();
        let get = |tab| session.action.get(&(property.to_owned(), tab)).cloned();
        tab.and_then(|tab| get(Some(tab))).or_else(|| get(None))
    }

    fn call_action(&self, extensions: &Extensions, name: &str, details: &Value) -> Answer {
        // `enable` and `disable` have only the tab.
        let tab = details["tabId"].as_u64().or(details.as_u64());
        let set = |property: &str, value: Value| {
            extensions.buttons_changed.set(true);
            let mut session = self.session.borrow_mut();
            let key = (property.to_owned(), tab);
            if value.is_null() {
                session.action.remove(&key);
            } else {
                session.action.insert(key, value);
            }
            Ok(None)
        };
        let get =
            |property: &str, default: Value| answer(self.action(property, tab).unwrap_or(default));
        match name {
            "setIcon" => match best_icon(&details["path"]) {
                Some(icon) if icon.len() <= LARGEST_ICON => set("icon", json!(icon)),
                _ => Err("Icon invalid.".into()),
            },
            "setTitle" => set("title", details["title"].clone()),
            "getTitle" => get(
                "title",
                json!(
                    self.extension
                        .title
                        .as_ref()
                        .unwrap_or(&self.extension.name)
                ),
            ),
            "setBadgeText" => set("badge", details["text"].clone()),
            "getBadgeText" => get("badge", json!("")),
            "setBadgeBackgroundColor" => set("badge background", details["color"].clone()),
            "getBadgeBackgroundColor" => get("badge background", json!([0, 0, 0, 0])),
            "setBadgeTextColor" => set("badge color", details["color"].clone()),
            "setPopup" => set("popup", details["popup"].clone()),
            "getPopup" => {
                let popup = match self.action("popup", tab) {
                    Some(popup) => popup.as_str().map(str::to_owned),
                    None => self.extension.popup.clone(),
                };
                let url = popup.and_then(|popup| self.extension.url(&popup));
                answer(json!(url.map(String::from).unwrap_or_default()))
            }
            "enable" => set("enabled", json!(true)),
            "disable" => set("enabled", json!(false)),
            "isEnabled" => get("enabled", json!(true)),
            "openPopup" => {
                let environment = extensions.environment().ok_or("There is no window.")?;
                environment.tabs.open_popup(&self.extension.id)?;
                Ok(None)
            }
            "getUserSettings" => answer(json!({ "isOnToolbar": false })),
            _ => Err(format!(
                "Sanderling does not support chrome.action.{name} yet."
            )),
        }
    }
}

impl Extensions {
    /// `chrome.tabs.captureVisibleTab`.
    pub(super) fn capture(&self, extension: &Extension, args: &[Value], request: StringRequest) {
        let Some(tab) = self.active() else {
            return request.failure("There is no active tab.".into());
        };
        let url = tab.url();
        if !url.is_some_and(|url| extension.may_use(tab.id(), &url) || extension.owns(&url)) {
            return request
                .failure("Either the '<all_urls>' or 'activeTab' permission is required.".into());
        }
        let details = args.iter().rfind(|arg| arg.is_object());
        let details = details.unwrap_or(&Value::Null);
        // JPEG unless it says otherwise, as in Chrome.
        let is_png = details["format"] == "png";
        let quality = details["quality"].as_u64().unwrap_or(92).clamp(1, 100) as u8;
        tab.take_screenshot(None, move |picture| {
            let picture = match picture {
                Ok(picture) => picture,
                Err(_) => return request.failure("Failed to capture tab: unknown error".into()),
            };
            let mut bytes = Vec::new();
            let (done, kind) = if is_png {
                let encoder = PngEncoder::new(&mut bytes);
                (picture.write_with_encoder(encoder), "png")
            } else {
                let encoder = JpegEncoder::new_with_quality(&mut bytes, quality);
                let picture = DynamicImage::ImageRgba8(picture).into_rgb8();
                (picture.write_with_encoder(encoder), "jpeg")
            };
            match done {
                Ok(()) => {
                    let text = BASE64_STANDARD.encode(bytes);
                    request.success(format!(r#"{{"value":"data:image/{kind};base64,{text}"}}"#));
                }
                Err(error) => request.failure(format!("Failed to capture tab: {error}")),
            }
        });
    }

    pub(super) fn open_tab(&self, url: Url, active: bool) -> Result<WebView, String> {
        let environment = self.environment().ok_or("There is no window.")?;
        environment.tabs.open(url, active)
    }
}

/// As in `chrome.management`.
fn describe_extension(extension: &Extension) -> Value {
    let access = extension.access();
    let options = extension.options_page.as_ref();
    json!({
        "id": extension.id,
        "name": extension.name,
        "shortName": extension.name,
        "version": extension.version,
        "description": "",
        "type": "extension",
        "enabled": true,
        "mayDisable": true,
        "installType": "normal",
        "isApp": false,
        "offlineEnabled": false,
        "optionsUrl": options.and_then(|page| extension.url(page)).map_or(String::new(), String::from),
        "permissions": access.permissions,
        "hostPermissions": access.origins,
    })
}

/// `chrome.browsingData.remove`. The kinds of data that Sanderling has none of are done at once.
fn clear_data(extensions: &Extensions, options: &Value, kinds: &Value) -> Answer {
    let is_wanted = |names: &[&str]| names.iter().any(|name| kinds[name] == true);
    let environment = extensions.environment().ok_or("The browser is closing.")?;
    let since = options["since"].as_f64().filter(|since| *since > 0.0);
    let sites = (options["origins"].as_array()).map(|origins| {
        let origins = origins.iter().filter_map(Value::as_str);
        let hosts =
            origins.filter_map(|origin| Some(Url::parse(origin).ok()?.host_str()?.to_owned()));
        hosts.collect::<Vec<_>>()
    });
    if is_wanted(&["history"]) && sites.is_some() {
        return Err("The history cannot be removed for some sites only.".into());
    }
    let mut storage = StorageType::empty();
    storage.set(StorageType::Cookies, is_wanted(&["cookies"]));
    storage.set(StorageType::Local, is_wanted(&["localStorage"]));
    let has_databases = is_wanted(&["indexedDB"]);
    let (has_workers, has_caches) = (is_wanted(&["serviceWorkers"]), is_wanted(&["cacheStorage"]));
    let is_kept = has_databases || has_workers || has_caches || !storage.is_empty();
    if since.is_some() && sites.is_none() && is_kept {
        return Err(
            "Sanderling does not know how old cookies and the data of sites are. \
                    It can remove all of them, or those of some origins."
                .into(),
        );
    }
    let data = environment.servo.site_data_manager();
    match &sites {
        Some(sites) => {
            let sites: Vec<_> = sites.iter().map(|host| reg_suffix(host)).collect();
            data.clear_site_data(&sites, storage);
        }
        None => {
            if storage.contains(StorageType::Cookies) {
                data.clear_cookies(None);
            }
            if storage.contains(StorageType::Local) {
                let sites = data.site_data(StorageType::Local);
                // Not the data of extensions, whose names have no dot.
                let names: Vec<_> = sites.iter().map(|site| site.name()).collect();
                let names = names.iter().map(|name| &**name);
                let names: Vec<_> = names.filter(|name| name.contains('.')).collect();
                data.clear_site_data(&names, StorageType::Local);
            }
        }
    }
    let origins = options["origins"].as_array().map(|origins| {
        let origins = origins
            .iter()
            .filter_map(|origin| Url::parse(origin.as_str()?).ok());
        Sites::Origins(
            origins
                .map(|url| url.origin().ascii_serialization())
                .collect(),
        )
    });
    let origins = origins.unwrap_or(Sites::All);
    let mut is_done = true;
    // First, as workers could fill the rest again.
    if has_workers {
        data.forget_service_workers(&origins);
    }
    if has_caches {
        is_done &= data.forget_caches(&origins);
    }
    if has_databases {
        is_done &= data.forget_databases(&origins);
    }
    if is_wanted(&["cache"]) {
        environment.servo.network_manager().clear_cache();
    }
    // Only the list. The files stay, as in Chrome.
    if is_wanted(&["downloads"])
        && let Some(downloads) = extensions.served.downloads()
    {
        let since = Duration::from_secs_f64(since.unwrap_or(0.0).min(1e15) / 1000.0);
        let late = |item: &crate::downloads::Item| {
            let started = item.started.duration_since(UNIX_EPOCH);
            started.is_ok_and(|started| started >= since)
        };
        let items = downloads.items();
        let ids: Vec<_> = items
            .iter()
            .filter(|item| late(item))
            .map(|item| item.id)
            .collect();
        downloads.forget(&ids);
    }
    if is_wanted(&["history"])
        && let Some(past) = &*extensions.history.borrow()
    {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0.0, |now| now.as_secs_f64() * 1000.0);
        let last = since.map(|since| (now - since).max(0.0) / 1000.0);
        past.clear(last.map(Duration::from_secs_f64));
        // It shows which sites were visited.
        data.forget_machine_code();
    }
    if !is_done {
        return Err("Some databases are in use and could not be removed.".into());
    }
    // Sanderling keeps nothing of the other kinds: no passwords and no texts of forms.
    Ok(None)
}

pub(super) fn answer(value: Value) -> Answer {
    Ok(Some(value))
}

fn blank() -> Url {
    Url::parse("about:blank").expect("it is a valid address")
}

fn status(tab: &WebView) -> &'static str {
    match tab.load_status() {
        LoadStatus::Complete | LoadStatus::Stopped => "complete",
        LoadStatus::Started | LoadStatus::HeadParsed => "loading",
    }
}

/// Whether a tab has all the properties that `chrome.tabs.query` was given.
fn is_wanted(tab: &Value, query: &Value, current_window: u64) -> bool {
    let empty = Map::new();
    query
        .as_object()
        .unwrap_or(&empty)
        .iter()
        .all(|(name, wanted)| match name.as_str() {
            "currentWindow" | "lastFocusedWindow" => {
                wanted.is_null() || *wanted == (tab["windowId"] == current_window)
            }
            // -2 is for the current window.
            "windowId" if *wanted == -2 => tab["windowId"] == current_window,
            // Checked by `set_popups_apart`.
            "windowType" => true,
            // Checked by the caller, because it can be a pattern.
            "url" => true,
            "muted" => wanted == false,
            _ => wanted.is_null() || tab.get(name) == Some(wanted),
        })
}

/// A string, or an array of them.
fn strings(value: &Value) -> Vec<String> {
    match value {
        Value::String(text) => vec![text.clone()],
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}
