//! `chrome.tabCapture`: the sound and the picture of a tab, for a page of an extension. The user must have clicked
//! something of the extension's in that tab, as in Chrome. The page then gets it from the engine
//! with `navigator.mediaDevices.getUserMedia`, which takes the name that this gives it.

use std::collections::HashSet;

use sanderling_media::capture;
use serde_json::{Value, json};

use super::{Extensions, Installed};

impl Extensions {
    /// Tells extensions which tabs are captured now, and which no longer.
    pub(super) fn pass_on_captures(&self) {
        let changes = capture::changes();
        if self.captures_seen.replace(changes) == changes {
            return;
        }
        let captured = self.tabs().into_iter().map(|tab| tab.id());
        let captured: HashSet<_> = captured.filter(|tab| capture::is_captured(*tab)).collect();
        let before = self.captured.replace(captured.clone());
        for tab in captured.symmetric_difference(&before) {
            let status = if captured.contains(tab) { "active" } else { "stopped" };
            // Not for one that has closed.
            if let Some(id) = self.tab_ids.borrow().get(tab).copied() {
                let info = json!([{ "tabId": id, "status": status, "fullscreen": false }]);
                self.fire("tabCapture.onStatusChanged", &info.to_string());
            }
        }
    }
}

impl Installed {
    /// Carries out `chrome.tabCapture.{name}`.
    pub(super) fn call_tab_capture(
        &self,
        extensions: &Extensions,
        name: &str,
        details: &Value,
    ) -> Result<Option<Value>, String> {
        match name {
            "getMediaStreamId" => {
                let tab = match details["targetTabId"].as_u64() {
                    Some(id) => extensions.tab(id)?,
                    None => extensions.active().ok_or("There is no active tab.")?,
                };
                // Pages of other origins cannot use the name.
                if let Some(id) = details["consumerTabId"].as_u64() {
                    let url = extensions.tab(id)?.url();
                    if !url.is_some_and(|url| self.extension.owns(&url)) {
                        return Err("The consumer tab is not a page of the extension.".into());
                    }
                }
                if !(tab.url()).is_some_and(|url| self.extension.may_capture(tab.id(), &url)) {
                    return Err("Extension has not been invoked for the current page (see \
                        activeTab permission). Chrome pages cannot be captured."
                        .into());
                }
                if capture::is_captured(tab.id()) {
                    return Err("Cannot capture a tab with an active stream.".into());
                }
                let name = capture::grant(capture::Source::Tab(tab.id()), self.origin());
                Ok(Some(json!(name)))
            }
            "getCapturedTabs" => {
                let tabs = extensions.tabs();
                let captured = tabs.iter().filter(|tab| capture::is_captured(tab.id()));
                let describe = captured.map(|tab| {
                    let id = extensions.tab_id(tab.id());
                    json!({ "tabId": id, "status": "active", "fullscreen": false })
                });
                Ok(Some(describe.collect()))
            }
            _ => Err(format!(
                "Sanderling does not support chrome.tabCapture.{name} yet."
            )),
        }
    }

    /// Ends all that it captures.
    pub(super) fn stop_capture(&self) {
        capture::end_of(&self.origin());
    }

    fn origin(&self) -> String {
        format!("chrome-extension://{}", self.extension.id)
    }
}
