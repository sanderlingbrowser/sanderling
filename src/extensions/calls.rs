//! The functions of the `chrome` API that the browser carries out for an extension's own pages.

use std::time::Instant;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use image::DynamicImage;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use serde_json::{Map, Value, json};
use servo::user_contents::MatchPattern;
use servo::{LoadStatus, StringRequest, WebView, WebViewId, WorldMessage};
use url::Url;

use super::cookies;
use super::downloads;
use super::idle;
use super::manifest::{Access, ContentScript, Extension, best_icon, resolve};
use super::permissions;
use super::session::{Alarm, Audience, document_id, frame_id, milliseconds};
use super::{Button, Extensions, Icon, Installed, TabTarget};

/// What a picture that a script has drawn starts with, as `api.js` sends it.
const PIXELS: &str = "data:image/png;base64,";
/// In letters. Buttons are small, and scripts are asked for no more than twice their size.
const LARGEST_ICON: usize = 1 << 20;

/// None for undefined.
type Answer = Result<Option<Value>, String>;

impl Extensions {
    pub(super) fn tab_id(&self, webview: WebViewId) -> u64 {
        *self.tab_ids.borrow_mut().entry(webview).or_insert_with(|| {
            let id = self.last_tab_id.get() + 1;
            self.last_tab_id.set(id);
            self.rules.set_tab(webview, id);
            id
        })
    }

    fn tabs(&self) -> Vec<WebView> {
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
    fn windows(&self) -> (Vec<u64>, u64) {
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

    fn active(&self) -> Option<WebView> {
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
        let size = tab.size();
        let mut details = json!({
            "id": self.tab_id(tab.id()),
            "index": index,
            "windowId": window,
            "active": is_active,
            "highlighted": is_active,
            "selected": is_active,
            "pinned": false,
            "audible": false,
            "mutedInfo": { "muted": false },
            "discarded": asleep.is_some(),
            "autoDiscardable": true,
            "incognito": false,
            "groupId": -1,
            "status": if asleep.is_some() { "unloaded" } else { status(tab) },
            "width": size.width,
            "height": size.height,
        });
        // Where the user is shows only to extensions that may know it.
        let (url, title) = match asleep {
            Some((url, title)) => (Some(url), title),
            None => (tab.url(), tab.page_title().unwrap_or_default()),
        };
        if let Some(url) = url
            && (extension.has_permission("tabs")
                || extension.may_use(tab.id(), &url)
                || extension.owns(&url))
        {
            details["url"] = json!(url);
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
        let mut sender = json!({
            "id": extension.id,
            "url": from.url,
            "origin": origin,
        });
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
            ("runtime", "reload") => {
                self.close_offscreen(extensions);
                let mut session = self.session.borrow_mut();
                session.sleep();
                session.installed(&|extension| extensions.open(extension));
                Ok(None)
            }
            ("runtime", "getContexts") => answer(json!([])),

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
                if !extension.has_permission("webNavigation") {
                    return Err("The extension does not have the permission for this.".into());
                }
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
                let (Some(all), true) = (&mut *bookmarks, extension.has_permission("bookmarks"))
                else {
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
                if !extension.has_permission("notifications") {
                    return Err("The extension does not have the permission for this.".into());
                }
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
            ("idle", "queryState") => {
                let limit = idle::limit(first)?;
                let state = idle::state(extensions.last_input.get(), Instant::now(), limit);
                answer(json!(state.name()))
            }
            ("idle", "setDetectionInterval") => {
                self.idle.borrow_mut().set_limit(idle::limit(first)?);
                Ok(None)
            }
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
                if is_user && !extension.has_permission(namespace) {
                    return Err("The extension does not have the permission for this.".into());
                }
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
                answer(
                    extensions
                        .tabs()
                        .iter()
                        .map(describe)
                        .filter(|tab| is_wanted(tab, details, extensions.current_window()))
                        .filter(|tab| {
                            patterns.is_empty()
                                || tab["url"]
                                    .as_str()
                                    .and_then(|url| Url::parse(url).ok())
                                    .is_some_and(|url| patterns.iter().any(|p| p.matches(&url)))
                        })
                        .collect(),
                )
            }
            "get" => answer(describe(&tab_or_active()?)),
            "getCurrent" => Ok(extensions
                .tabs()
                .iter()
                .find(|tab| tab.id() == webview.id())
                .map(describe)),
            "create" => {
                let url = self.address(&details["url"])?;
                let url = url.unwrap_or_else(blank);
                let active = details["active"].as_bool().unwrap_or(true);
                answer(describe(&extensions.open_tab(url, active)?))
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
                    .tabs()
                    .iter()
                    .map(|tab| extensions.describe_tab(tab, &self.extension))
                    .filter(|tab| tab["windowId"] == id)
                    .collect();
            }
            window
        };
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
                let tab = extensions.open_tab(url, true)?;
                let mut window = describe(current);
                window["tabs"] = json!([extensions.describe_tab(&tab, &self.extension)]);
                answer(window)
            }
            _ => Err(format!(
                "Sanderling does not support chrome.windows.{name} yet."
            )),
        }
    }

    fn call_alarms(&self, name: &str, args: &[Value]) -> Answer {
        if !self.extension.has_permission("alarms") {
            return Err("The extension does not have the alarms permission.".into());
        }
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

    fn open_tab(&self, url: Url, active: bool) -> Result<WebView, String> {
        let environment = self.environment().ok_or("There is no window.")?;
        environment.tabs.open(url, active)
    }
}

fn answer(value: Value) -> Answer {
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
            "windowType" => wanted == "normal",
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
