//! Tells the user, once, that the browser counts its users, and the setting for it.

use std::time::{Duration, Instant};

use url::Url;

use super::Browser;
use crate::notice::Notice;
use crate::usage::Usage;

/// How long the note shows if nobody answers it.
const SHOWN_FOR: Duration = Duration::from_secs(60);
const TEXT: &str = "Once a day, Sanderling reports that it was used, but not by whom.";
const BUTTONS: [&str; 3] = ["OK", "What is sent", "Turn off"];
const EXPLANATION: &str = "https://sanderlingbrowser.com/stats#sent";

impl Browser {
    /// Whether this copy counts its users at all. Others need no switch.
    pub(super) fn can_count_usage(&self) -> bool {
        self.shared.usage.is_some()
    }

    pub(super) fn counts_usage(&self) -> bool {
        let usage = self.shared.usage.as_ref();
        usage.map_or(self.settings.usage_report.unwrap_or(true), Usage::is_on)
    }

    pub(super) fn count_usage(&mut self, is_on: bool) {
        if let Some(usage) = &self.shared.usage {
            usage.turn(is_on);
        }
        self.settings.usage_report = (!is_on).then_some(false);
        self.save_settings();
    }

    /// Somebody has pressed a key or a button in this window.
    pub(super) fn note_usage(&mut self) {
        let Some(usage) = &self.shared.usage else {
            return;
        };
        if !usage.is_unknown() {
            return usage.used();
        }
        // One thing at a time.
        let is_free = self.notice.is_none() && self.import.is_none() && !self.tabs.is_fullscreen.get()
            && !self.is_welcoming();
        if is_free && !self.shared.is_telling.replace(true) {
            let room = self.room();
            let (context, fonts) = (self.context.clone(), &mut self.fonts);
            self.notice = Some(Notice::new(context, TEXT, &BUTTONS, fonts, room));
            self.usage_note = Some(Instant::now());
            self.window.request_redraw();
        }
    }

    /// Returns when the note goes.
    pub(super) fn tick_usage_note(&mut self) -> Option<Instant> {
        let end = self.usage_note? + SHOWN_FOR;
        if end > Instant::now() {
            return Some(end);
        }
        self.close_usage_note();
        self.window.request_redraw();
        None
    }

    /// None if the note was closed without a choice.
    pub(super) fn answer_usage_note(&mut self, button: Option<usize>) {
        match button.map(|button| BUTTONS[button]) {
            Some("Turn off") => self.count_usage(false),
            Some("What is sent") => {
                // The note stays, for the answer.
                let url = Url::parse(EXPLANATION).expect("the address is right");
                self.tabs.open(Some(url), true);
                return;
            }
            _ => {}
        }
        self.close_usage_note();
    }

    fn close_usage_note(&mut self) {
        self.usage_note = None;
        self.notice = None;
        if let Some(usage) = &self.shared.usage {
            usage.told();
        }
    }
}
