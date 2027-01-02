//! `chrome.debugger`: an extension controls a page with Chrome's DevTools protocol, as a program
//! that tests websites does.
//!
//! This is the strongest thing that an extension can do, so as long as it goes on, the window says
//! which extension does it, next to a button that ends it. What answers the protocol is a part of
//! the program, see [`PageControl`]. What a page is, and whose, is decided here.

use std::rc::Rc;
use std::time::Instant;

use serde_json::{Value, json};
use servo::{InputEventId, StringRequest, WebViewId};
use url::Url;

use super::{Extension, Extensions, Installed, SCHEME};

const VERSIONS: [&str; 4] = ["1.0", "1.1", "1.2", "1.3"];

/// What comes back from a method: its value, or an error with a `code` and a `message`.
pub type Answer = Result<Value, Value>;

/// Whether an extension may see what is at an address.
pub type Allows = Rc<dyn Fn(&Url) -> bool>;

/// Something that has happened in a controlled page.
pub struct ControlEvent {
    pub session: u64,
    pub method: String,
    pub params: Value,
}

/// What answers the protocol for the pages in tabs. A session is one extension's control of one
/// tab, by a number.
pub trait PageControl {
    fn start(&self, tab: WebViewId, allows: Allows) -> Result<u64, String>;
    fn end(&self, session: u64);
    /// `done` is always called, mostly later.
    fn call(&self, session: u64, method: &str, params: Value, done: Box<dyn FnOnce(Answer)>);
    /// How the protocol calls a tab.
    fn target(&self, tab: WebViewId) -> String;
    fn input_handled(&self, id: InputEventId);
    /// Does what is due. Returns what has happened, the sessions whose page is out of reach, and
    /// when to call this again.
    fn turn(&self) -> (Vec<ControlEvent>, Vec<u64>, Option<Instant>);
}

pub(super) struct Controlled {
    extension_id: String,
    tab: WebViewId,
    session: u64,
    /// The `Debuggee` that the extension has named, which it is told again in events.
    target: Value,
}

/// Why an extension may not control a page, if so.
fn refusal(extension: &Extension, url: Option<&Url>) -> Option<String> {
    let Some(url) = url else {
        // Nothing has loaded yet.
        return None;
    };
    match url.scheme() {
        "http" | "https" => {
            let is_store = match url.host_str() {
                Some("chromewebstore.google.com") => true,
                Some("chrome.google.com") => url.path().starts_with("/webstore"),
                _ => false,
            };
            is_store.then(|| "The extensions gallery cannot be scripted.".into())
        }
        "about" | "data" => None,
        // Who has made it stands in its path.
        "blob" => refusal(extension, Url::parse(url.path()).ok().as_ref()),
        SCHEME if extension.owns(url) => None,
        SCHEME => Some("Cannot access a chrome-extension:// URL of different extension".into()),
        "file" => Some("Cannot access a file:// URL".into()),
        _ => Some("Cannot access a chrome:// URL".into()),
    }
}

impl Extensions {
    /// Without this, `chrome.debugger` can attach to nothing.
    pub fn set_page_control(&self, control: Rc<dyn PageControl>) {
        self.page_control.replace(Some(control));
    }

    fn control(&self) -> Result<Rc<dyn PageControl>, String> {
        let control = self.page_control.borrow().clone();
        control.ok_or_else(|| "Pages cannot be controlled here.".into())
    }

    pub fn is_controlled(&self, tab: WebViewId) -> bool {
        self.controlled.borrow().iter().any(|it| it.tab == tab)
    }

    /// The names of the extensions that control one of these tabs, each once.
    pub fn controllers(&self, is_meant: impl Fn(WebViewId) -> bool) -> Vec<String> {
        let mut names = Vec::new();
        for it in self
            .controlled
            .borrow()
            .iter()
            .filter(|it| is_meant(it.tab))
        {
            let name = self
                .get(&it.extension_id)
                .map(|it| it.extension.name.clone());
            names.extend(name.filter(|name| !names.contains(name)));
        }
        names
    }

    /// The user wants no extension to control these tabs any more.
    pub fn stop_control(&self, is_meant: impl Fn(WebViewId) -> bool) {
        self.end_control(|it| is_meant(it.tab), Some("canceled_by_user"));
    }

    pub(super) fn end_control_of(&self, extension_id: &str) {
        self.end_control(|it| it.extension_id == extension_id, None);
    }

    /// A tab has closed, or has gone to another window.
    pub(super) fn control_lost(&self, tab: WebViewId) {
        self.end_control(|it| it.tab == tab, Some("target_closed"));
    }

    /// Without a reason, the extension does not hear of it.
    pub(super) fn end_control(&self, is_meant: impl Fn(&Controlled) -> bool, reason: Option<&str>) {
        let ended: Vec<_> = (self.controlled.borrow_mut())
            .extract_if(.., |it| is_meant(it))
            .collect();
        if ended.is_empty() {
            return;
        }
        for it in ended {
            if let Ok(control) = self.control() {
                control.end(it.session);
            }
            if let (Some(reason), Some(installed)) = (reason, self.get(&it.extension_id)) {
                let args = json!([it.target, reason]).to_string();
                installed.fire(self, "debugger.onDetach", &args);
            }
        }
    }

    /// An input that a [`PageControl`] has sent may have been handled.
    pub fn input_handled(&self, id: InputEventId) {
        if !self.controlled.borrow().is_empty()
            && let Ok(control) = self.control()
        {
            control.input_handled(id);
        }
    }

    pub(super) fn pass_on_control(&self) -> Option<Instant> {
        if self.controlled.borrow().is_empty() {
            return None;
        }
        let (events, lost, next) = self.control().ok()?.turn();
        for event in events {
            let found = (self.controlled.borrow().iter())
                .find(|it| it.session == event.session)
                .map(|it| (it.extension_id.clone(), it.target.clone()));
            if let Some((id, target)) = found
                && let Some(installed) = self.get(&id)
            {
                let args = json!([target, event.method, event.params]).to_string();
                installed.fire(self, "debugger.onEvent", &args);
            }
        }
        self.end_control(|it| lost.contains(&it.session), Some("target_closed"));
        next
    }

    /// The tab that a `Debuggee` names, and how to call it in errors.
    fn debuggee(&self, target: &Value) -> Result<(WebViewId, String), String> {
        if let Some(id) = target["tabId"].as_u64() {
            if (self.empty_tabs().iter()).any(|empty| self.kept_id(empty.key) == id) {
                return Err("Cannot access a chrome:// URL".into());
            }
            let tab = self
                .tab(id)
                .map_err(|_| format!("No tab with given id {id}."))?;
            return Ok((tab.id(), format!("tab with id: {id}")));
        }
        if let Some(name) = target["targetId"].as_str() {
            let control = self.control()?;
            let tab = self
                .tabs()
                .into_iter()
                .find(|tab| control.target(tab.id()) == name);
            let tab = tab.ok_or_else(|| format!("No target with given id {name}."))?;
            return Ok((tab.id(), format!("target with id: {name}")));
        }
        Err("Either tab id or target id must be specified.".into())
    }

    fn session_of(&self, extension: &Extension, target: &Value) -> Result<u64, String> {
        let (tab, what) = self.debuggee(target)?;
        let controlled = self.controlled.borrow();
        let is_it = |it: &&Controlled| it.tab == tab && it.extension_id == extension.id;
        let found = controlled.iter().find(is_it).map(|it| it.session);
        found.ok_or_else(|| format!("Debugger is not attached to the {what}."))
    }

    /// `chrome.debugger.sendCommand`.
    pub(super) fn send_command(
        &self,
        extension: &Extension,
        args: &[Value],
        request: StringRequest,
    ) {
        let Some((target, rest)) = args.split_first() else {
            return request.failure("No target.".into());
        };
        let Some(method) = rest.first().and_then(Value::as_str) else {
            return request.failure("No method.".into());
        };
        let found = self.session_of(extension, target);
        let found = found.and_then(|session| Ok::<_, String>((session, self.control()?)));
        let (session, control) = match found {
            Ok(found) => found,
            Err(error) => return request.failure(error),
        };
        let params = rest.get(1).filter(|params| params.is_object()).cloned();
        let params = params.unwrap_or_else(|| json!({}));
        let done = Box::new(move |answer: Answer| match answer {
            Ok(value) => request.success(json!({ "value": value }).to_string()),
            // As in Chrome, where the message is JSON.
            Err(error) => request.failure(error.to_string()),
        });
        control.call(session, method, params, done);
    }
}

impl Installed {
    pub(super) fn call_debugger(
        &self,
        extensions: &Extensions,
        name: &str,
        args: &[Value],
    ) -> Result<Option<Value>, String> {
        let extension = &self.extension;
        let target = args.first().unwrap_or(&Value::Null);
        match name {
            "attach" => {
                let version = args.get(1).and_then(Value::as_str).unwrap_or_default();
                if !VERSIONS.contains(&version) {
                    return Err(format!(
                        "Requested protocol version is not supported: {version}."
                    ));
                }
                let (tab, what) = extensions.debuggee(target)?;
                let is_there = (extensions.controlled.borrow().iter())
                    .any(|it| it.tab == tab && it.extension_id == extension.id);
                if is_there {
                    return Err(format!(
                        "Another debugger is already attached to the {what}."
                    ));
                }
                let environment = extensions.environment().ok_or("There are no tabs.")?;
                let asleep = environment.tabs.asleep(tab);
                let page = environment.tabs.all().into_iter().find(|it| it.id() == tab);
                let url = match &asleep {
                    Some((url, _)) => Some(url.clone()),
                    None => page.and_then(|page| page.url()),
                };
                if let Some(refusal) = refusal(extension, url.as_ref()) {
                    return Err(refusal);
                }
                if asleep.is_some() {
                    // This brings its page back.
                    environment.tabs.activate(tab)?;
                }
                let control = extensions.control()?;
                let its = extension.clone();
                let session =
                    control.start(tab, Rc::new(move |url| refusal(&its, Some(url)).is_none()))?;
                extensions.controlled.borrow_mut().push(Controlled {
                    extension_id: extension.id.clone(),
                    tab,
                    session,
                    target: target.clone(),
                });
                Ok(None)
            }
            "detach" => {
                let session = extensions.session_of(extension, target)?;
                extensions.end_control(|it| it.session == session, None);
                Ok(None)
            }
            "getTargets" => {
                let control = extensions.control()?;
                let tabs = extensions.tabs();
                let all = tabs.iter().map(|tab| {
                    let id = tab.id();
                    let asleep = (extensions.environment()).and_then(|it| it.tabs.asleep(id));
                    let (url, title) = asleep.map_or_else(
                        || (tab.url(), tab.page_title().unwrap_or_default()),
                        |(url, title)| (Some(url), title),
                    );
                    json!({
                        "id": control.target(id),
                        "tabId": extensions.tab_id(id),
                        "type": "page",
                        "title": title,
                        "url": url.map_or(String::new(), String::from),
                        "attached": extensions.controlled.borrow().iter().any(|it| it.tab == id),
                    })
                });
                Ok(Some(all.collect()))
            }
            _ => Err(format!(
                "Sanderling does not support chrome.debugger.{name} yet."
            )),
        }
    }
}
