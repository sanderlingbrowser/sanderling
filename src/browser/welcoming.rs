//! What the page for somebody new asks and changes. See `crate::welcome` for the page.

use sanderling::resources;
use serde::Deserialize;
use serde_json::{Value, json};
use servo::WebViewId;
use winit::window::Theme;

use super::Browser;
use super::settings_page::{self, Change};
use crate::settings_page::Question;
use crate::updates::released_version;
use crate::mood;
use crate::{default_browser, private, welcome};

/// It can do less than the settings: nothing that deletes, and nothing about sites.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Wish {
    Get,
    Set(Change),
    Import,
    BecomeDefaultBrowser,
    /// How much the processors have worked for the browser. The scene rests where it is too much.
    Resources,
    /// Whether these words of theirs say that they need help. They are not kept.
    NeedsHelp(String),
    /// They have said something: the browser takes the colours of the beach.
    Heard,
    /// Makes the first tab ready, which can take seconds without a graphics card.
    Prepare,
    /// Starts browsing.
    Done(Ending),
}

/// What the first tab goes on from.
#[derive(Deserialize)]
struct Ending {
    /// Their answer, only to see whether they need help. It is not kept. Empty after a skip.
    #[serde(default)]
    words: String,
    /// The names of the settings that it has changed.
    #[serde(default)]
    sets: Vec<String>,
    /// Those that were already as the answer wants them.
    #[serde(default)]
    had: Vec<String>,
    /// How many seconds the beach has moved, so that it goes on from there.
    time: f32,
}

/// More than these would be a list.
const MOST_TOLD: usize = 3;

/// What somebody would call this setting now. None if it does nothing new.
fn told(state: &Value, name: &str) -> Option<String> {
    let value = &state[name];
    let is = |wanted: bool, words: &str| (value.as_bool() == Some(wanted)).then(|| words.to_owned());
    match name {
        "appearance" => value.as_str().map(|look| format!("{look} colors")),
        "zoom" => value.as_f64().filter(|zoom| *zoom > 1.0).map(|_| "bigger text".to_owned()),
        "vertical_tabs" => is(true, "tabs at the side"),
        "reopen_tabs" => is(true, "tabs that stay"),
        "sleep_after_minutes" => Some("tabs that rest sooner".to_owned()),
        "bookmarks_bar" => is(false, "no bookmarks bar"),
        "notification_questions" => is(false, "no notification requests"),
        "location_questions" => is(false, "no location requests"),
        "usage_report" => is(false, "no daily report"),
        "keep_history" => is(false, "no history"),
        "gmail_ahead" => is(true, "Gmail kept ready"),
        "search" => {
            let engines = state["engines"].as_array()?;
            let engine = engines.iter().find(|engine| engine["address"] == *value)?;
            Some(format!("{} for search", engine["name"].as_str()?))
        }
        _ => None,
    }
}

/// The line in the first tab: what came of the answer, and nothing that did not. Empty if that is
/// nothing.
fn arrival(told: Vec<String>, had: Vec<String>) -> String {
    match (list(told), list(had)) {
        (Some(told), _) => format!("From your words: {told}."),
        (None, Some(had)) => format!("Already on: {had}."),
        (None, None) => String::new(),
    }
}

/// None if there is nothing in it.
fn list(mut told: Vec<String>) -> Option<String> {
    let more = told.len().saturating_sub(MOST_TOLD);
    if more > 0 {
        told.truncate(MOST_TOLD);
        told.push(format!("{more} more"));
    }
    let last = told.pop()?;
    Some(if told.is_empty() { last } else { format!("{} and {last}", told.join(", ")) })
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

    /// A new tab takes its place, on the same beach. Going back to the page would only be in the way.
    fn end_welcome(&mut self, tab: WebViewId, ending: Ending) {
        let Some(index) = self.tabs.index(tab) else { return };
        let id = self.tabs.id_at(index);
        let mut line = self.arrival_line(&ending);
        self.stay_at_beach(ending.time);
        if mood::needs_help(&ending.words) {
            // The tab then shows who can help, and nothing else.
            mood::answer(&ending.words, self.theme == Theme::Dark);
            line.clear();
        }
        // It may take a while without a graphics card. The page stays until the first picture is there.
        self.get_beach_ready();
        self.tabs.open(None, true);
        self.arrival = self.tabs.id_at(self.tabs.active_index()).map(|first| (first, line));
        self.follow_mood();
        if let Some(index) = id.and_then(|id| self.tabs.index_of(id)) {
            self.tabs.close(index);
        }
    }

    fn stay_at_beach(&mut self, time: f32) {
        if self.settings.mood.unwrap_or(true) && !private::is_private() {
            mood::stay(if time.is_finite() { time.clamp(0.0, 1e5) } else { 0.0 });
            self.follow_mood();
        }
    }

    fn get_beach_ready(&mut self) {
        if !private::is_private() {
            let (room, scene) = (self.room(), mood::scene(self.theme == Theme::Dark));
            self.get_shore_ready((room.width - room.left, room.height - room.top), Some(&scene));
        }
    }

    fn arrival_line(&self, ending: &Ending) -> String {
        let mut state = self.settings_state();
        if state["appearance"].is_null() && self.page_theme == Theme::Dark {
            // As the system has it.
            state["appearance"] = json!("dark");
        }
        let all = |names: &[String]| names.iter().filter_map(|name| told(&state, name)).collect();
        arrival(all(&ending.sets), all(&ending.had))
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
                    "processor_seconds": all.processor_time.as_secs_f64(),
                    "processors": std::thread::available_parallelism().map_or(1, usize::from),
                })
            }
            Ok(Wish::NeedsHelp(words)) => json!({ "help": mood::needs_help(&words) }),
            Ok(Wish::Heard) => {
                // First the page goes on.
                question.answer(json!({}));
                return self.stay_at_beach(0.0);
            }
            Ok(Wish::Prepare) => {
                question.answer(json!({}));
                return self.get_beach_ready();
            }
            Ok(Wish::Done(ending)) => {
                let tab = question.tab;
                question.answer(json!({}));
                return self.end_welcome(tab, ending);
            }
            Err(error) => json!({ "error": error.to_string() }),
        };
        question.answer(answer);
    }

    /// The page needs no more than this to know.
    fn welcome_state(&self) -> Value {
        const NAMES: [&str; 19] = [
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
            "name",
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
        assert!(matches!(read(r#"{"done":{"time":40.5}}"#), Ok(Wish::Done(ending)) if ending.words.is_empty()));
        assert!(matches!(read(r#""heard""#), Ok(Wish::Heard)));
        assert!(matches!(read(r#"{"needs_help":"a"}"#), Ok(Wish::NeedsHelp(_))));
        assert!(may_set(r#"{"set":{"name":"Ada"}}"#));
    }

    #[test]
    fn the_first_tab_says_only_what_has_changed() {
        let state = json!({
            "appearance": "dark", "zoom": 1.25, "interface_size": 1.25, "vertical_tabs": false,
            "location_questions": false, "search": "https://b.test/", "reopen_tabs": true,
            "engines": [{ "name": "A", "address": null }, { "name": "B", "address": "https://b.test/" }],
        });
        let all = |names: &[&str]| names.iter().filter_map(|name| told(&state, name)).collect::<Vec<_>>();
        let line = |names: &[&str], had: &[&str]| arrival(all(names), all(had));
        let nothing = ["vertical_tabs", "updates", "name"];
        assert_eq!(line(&nothing, &nothing), "");
        assert_eq!(line(&nothing, &["appearance", "zoom", "interface_size"]), "Already on: dark colors and bigger text.");
        assert_eq!(line(&["zoom", "interface_size"], &["appearance"]), "From your words: bigger text.");
        let many = ["appearance", "zoom", "search", "location_questions", "reopen_tabs"];
        assert_eq!(line(&many, &[]), "From your words: dark colors, bigger text, B for search and 2 more.");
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
