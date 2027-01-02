//! What the page for somebody new asks and changes. See `crate::welcome` for the page.

use sanderling::resources;
use serde::Deserialize;
use serde_json::{Value, json};
use servo::WebViewId;

use super::Browser;
use super::settings_page::{self, Change};
use crate::settings_page::Question;
use crate::updates::released_version;
use crate::{default_browser, welcome};

/// It can do less than the settings: nothing that deletes, and nothing about sites.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Wish {
    Get,
    Set(Change),
    Import,
    BecomeDefaultBrowser,
    /// What the browser takes of the computer right now.
    Resources,
    /// Starts browsing.
    Done,
}

/// Whether the page comes by itself on a first start. In other builds it would be in the way of
/// tests, which all start with an empty profile.
pub(super) fn comes_by_itself() -> bool {
    released_version().is_some() || std::env::var_os("SANDERLING_WELCOME").is_some()
}

impl Browser {
    /// Shows the page, in the tab that has it if there is one.
    pub(super) fn show_welcome(&mut self) {
        let is_it = |index: &usize| self.tabs.url_at(*index).is_some_and(|url| welcome::is_it(&url));
        if let Some(index) = (0..self.tabs.count()).find(is_it) {
            return self.tabs.activate(index);
        }
        let is_free = self.tabs.url().is_none();
        self.go(welcome::address(), !is_free, true);
    }

    /// A new tab takes its place. Going back to the page would only be in the way.
    fn end_welcome(&mut self, tab: WebViewId) {
        let Some(index) = self.tabs.index(tab) else { return };
        let id = self.tabs.id_at(index);
        self.tabs.open(None, true);
        if let Some(index) = id.and_then(|id| self.tabs.index_of(id)) {
            self.tabs.close(index);
        }
    }

    /// Whether the user is looking at it. Notes of the browser wait until they are done.
    pub(super) fn is_welcoming(&self) -> bool {
        self.tabs.url().is_some_and(|url| welcome::is_it(&url))
    }

    pub(super) fn answer_welcome(&mut self, question: Question) {
        let answer = match Wish::deserialize(&question.content) {
            Ok(Wish::Get) => {
                self.refresh_default_browser();
                self.welcome_state()
            }
            Ok(Wish::Set(change)) if settings_page::is_for_welcome(&change) => {
                self.change_setting(change);
                self.welcome_state()
            }
            Ok(Wish::Set(_)) => json!({ "error": "This is only in the settings." }),
            Ok(Wish::Import) => {
                self.show_import();
                self.welcome_state()
            }
            Ok(Wish::BecomeDefaultBrowser) => match default_browser::become_default() {
                Ok(()) => {
                    self.refresh_default_browser();
                    self.welcome_state()
                }
                Err(error) => json!({ "error": error }),
            },
            Ok(Wish::Resources) => {
                let all = resources::current();
                json!({
                    "processes": all.processes,
                    "memory_bytes": all.memory_bytes,
                    "processor_seconds": all.processor_time.as_secs_f64(),
                    "processors": std::thread::available_parallelism().map_or(1, usize::from),
                    "scene_bytes": welcome::SCENE_BYTES,
                })
            }
            Ok(Wish::Done) => {
                let tab = question.tab;
                question.answer(json!({}));
                return self.end_welcome(tab);
            }
            Err(error) => json!({ "error": error.to_string() }),
        };
        question.answer(answer);
    }

    /// The page needs no more than this to know.
    fn welcome_state(&self) -> Value {
        const NAMES: [&str; 18] = [
            "ad_blocking",
            "appearance",
            "bookmarks_bar",
            "can_import",
            "default_browser",
            "engines",
            "gmail_ahead",
            "interface_size",
            "keep_history",
            "location_questions",
            "notification_questions",
            "pop_up_blocking",
            "reopen_tabs",
            "search",
            "sleep_after_minutes",
            "usage_report",
            "vertical_tabs",
            "zoom",
        ];
        let Value::Object(mut state) = self.settings_state() else {
            return Value::Null;
        };
        state.retain(|name, _| NAMES.contains(&name.as_str()));
        Value::Object(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn can_do_less_than_the_settings() {
        let read = |text: &str| serde_json::from_str::<Wish>(text);
        let may_set = |text: &str| match read(text) {
            Ok(Wish::Set(change)) => settings_page::is_for_welcome(&change),
            _ => false,
        };
        assert!(may_set(r#"{"set":{"appearance":"dark"}}"#));
        assert!(may_set(r#"{"set":{"search":null}}"#));
        for other in [
            r#"{"set":{"ad_blocking":false}}"#,
            r#"{"set":{"updates":false}}"#,
            r#"{"forget":null}"#,
            r#""restart""#,
        ] {
            assert!(!may_set(other), "{other}");
        }
        assert!(matches!(read(r#""done""#), Ok(Wish::Done)));
    }

    /// Everything that the page sets has to be something that it may set.
    #[test]
    fn the_page_only_sets_what_it_may() {
        let script = include_str!("../welcome/page.js");
        let mut count = 0;
        for line in script.lines().filter(|line| line.starts_with("  { for: ")) {
            let (_, set) = line.split_once("set: { ").unwrap();
            for one in set.split(" }").next().unwrap().split(", ") {
                let (name, value) = one.split_once(": ").unwrap();
                let wish = format!(r#"{{"set":{{"{name}":{value}}}}}"#);
                let wish = serde_json::from_str::<Wish>(&wish).expect(one);
                let Wish::Set(change) = wish else { panic!("{one}") };
                assert!(settings_page::is_for_welcome(&change), "{one}");
                count += 1;
            }
        }
        assert!(count > 10);
    }
}
