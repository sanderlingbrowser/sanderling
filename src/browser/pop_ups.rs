//! What the user sees of windows that pages may not open, and can do about it.

use std::time::{Duration, Instant};

use sanderling::ad_block::site;
use url::Url;
use winit::event::MouseButton;

use super::Browser;
use super::bookmark_bar::Choice;
use crate::address;
use crate::menu::Row;
use crate::notice::{Notice, Wish};
use crate::settings::Settings;
use crate::tabs::Tabs;

/// How long the notice shows.
const SHOWN_FOR: Duration = Duration::from_secs(12);
/// A click right after it has appeared was meant for the page. So are those that follow it fast.
const CALM: Duration = Duration::from_millis(500);
/// How much of an address fits.
const LONGEST: usize = 48;

/// The notice about them, or about protected films, while it shows. It goes by itself.
pub(super) struct Shown {
    /// Whether it is about films.
    is_on_films: bool,
    /// When it goes.
    until: Instant,
    /// Since when it has been on the screen without a click that was not meant for it. None while a
    /// page fills the screen.
    calm_since: Option<Instant>,
    /// What its buttons do.
    choices: Vec<Choice>,
}

impl Shown {
    pub(super) fn drawn(&mut self) {
        self.calm_since.get_or_insert_with(Instant::now);
    }

    pub(super) fn hidden(&mut self) {
        self.calm_since = None;
    }
}

pub(super) fn choose(tabs: &Tabs, settings: &Settings) {
    tabs.blocks_pop_ups
        .set(settings.pop_up_blocking.unwrap_or(true));
    *tabs.pop_ups_allowed_on.borrow_mut() = settings.pop_ups_allowed_on.clone();
}

impl Browser {
    /// Shows a notice if the page has just been kept from opening something that the user may
    /// want.
    pub(super) fn update_pop_ups(&mut self, is_switched: bool) {
        // The page can be another one, or the site have been allowed elsewhere.
        let is_shown = self
            .pop_up_notice
            .as_ref()
            .is_some_and(|shown| !shown.is_on_films);
        if is_shown
            && (is_switched || self.tabs.blocked_pop_ups().count == 0 || self.allows_pop_ups())
        {
            self.close_pop_up_notice();
        }
        // The other notice stays until it has an answer. The menu of the shield has these too.
        if self.notice.is_some() && !is_shown || !self.tabs.take_pop_up_news() {
            return;
        }
        let blocked = self.tabs.blocked_pop_ups();
        let (text, mut buttons) = match &blocked.urls[..] {
            [url] if blocked.count == 1 => (
                format!("Pop-up blocked: {}", url.host_str().unwrap_or_default()),
                vec![("Open", Choice::OpenBlocked(url.clone()))],
            ),
            _ if blocked.count == 1 => ("Pop-up blocked".to_owned(), Vec::new()),
            _ => (format!("{} pop-ups blocked", blocked.count), Vec::new()),
        };
        if let Some(site) = self.tabs.url().as_ref().and_then(site) {
            buttons.push(("Always allow here", Choice::AllowPopUpsOn(site)));
        }
        if buttons.is_empty() {
            return;
        }
        let (labels, choices) = buttons.into_iter().unzip();
        self.show_for(SHOWN_FOR, false, &text, labels, choices);
    }

    /// Shows a notice that goes by itself. A button without a choice only closes it.
    pub(super) fn show_for(
        &mut self,
        time: Duration,
        is_on_films: bool,
        text: &str,
        labels: Vec<&str>,
        choices: Vec<Choice>,
    ) {
        let room = self.room();
        let (context, fonts) = (self.context.clone(), &mut self.fonts);
        self.notice = Some(Notice::new(context, text, &labels, fonts, room));
        self.pop_up_notice = Some(Shown {
            is_on_films,
            until: Instant::now() + time,
            calm_since: None,
            choices,
        });
        self.window.request_redraw();
    }

    /// Whether the notice about protected films shows.
    pub(super) fn shows_film_note(&self) -> bool {
        (self.pop_up_notice.as_ref()).is_some_and(|shown| shown.is_on_films)
    }

    /// Returns when the notice goes.
    pub(super) fn tick_pop_ups(&mut self) -> Option<Instant> {
        let end = self.pop_up_notice.as_ref()?.until;
        if end > Instant::now() {
            return Some(end);
        }
        self.close_pop_up_notice();
        None
    }

    pub(super) fn close_pop_up_notice(&mut self) {
        if self.pop_up_notice.take().is_some() {
            self.notice = None;
            self.window.request_redraw();
        }
    }

    /// The mouse was pressed. Returns whether it was on a notice, about pop-ups or something else.
    pub(super) fn press_on_notice(&mut self, button: MouseButton) -> bool {
        let Some(notice) = &self.notice else {
            return false;
        };
        if self.tabs.is_fullscreen.get() || !notice.contains(self.cursor) {
            return false;
        }
        let wish = notice.click(self.cursor);
        if let Some(shown) = &mut self.pop_up_notice
            && shown.calm_since.is_none_or(|since| since.elapsed() < CALM)
        {
            shown.calm_since = Some(Instant::now());
            return true;
        }
        if button != MouseButton::Left {
            return true;
        }
        match (&self.pop_up_notice, wish) {
            (_, Wish::Nothing) => {}
            (Some(shown), Wish::Button(index)) => {
                let choice = shown.choices.get(index).cloned();
                self.close_pop_up_notice();
                if let Some(choice) = choice {
                    self.choose(choice, false);
                }
            }
            (None, wish) if self.usage_note.is_some() => {
                self.answer_usage_note(match wish {
                    Wish::Button(index) => Some(index),
                    _ => None,
                });
            }
            (None, wish) if let Some(crash) = self.crash_notice => {
                self.answer_crash_notice(crash, match wish {
                    Wish::Button(index) => Some(index),
                    _ => None,
                });
            }
            (None, wish) if self.store.is_offering() => {
                self.answer_store_offer(wish == Wish::Button(0));
            }
            (None, Wish::Button(_)) if self.is_note_on_key => {
                self.is_note_on_key = false;
                self.notice = None;
            }
            (None, Wish::Button(0)) => self.reopen_session(false),
            // It stays, for the tabs.
            (None, Wish::Button(_)) => self.report_browser_crash(),
            (_, Wish::Close) => {
                self.pop_up_notice = None;
                self.is_note_on_key = false;
                self.notice = None;
            }
        }
        self.window.request_redraw();
        true
    }

    /// For the menu of the shield.
    pub(super) fn pop_up_rows(&self) -> Vec<Row<Choice>> {
        let mut rows = Vec::new();
        let is_on = self.tabs.blocks_pop_ups.get();
        let blocked = self.tabs.blocked_pop_ups();
        if blocked.count > 0 {
            let status = match blocked.count {
                1 => "1 pop-up blocked on this page".to_owned(),
                count => format!("{count} pop-ups blocked on this page"),
            };
            rows.push(Row::new(&status, None));
            for url in blocked.urls {
                rows.push(Row::new(
                    &format!("Open {}", shortened(&url)),
                    Choice::OpenBlocked(url),
                ));
            }
        }
        if is_on && let Some(site) = self.tabs.url().as_ref().and_then(site) {
            let is_allowed = self.settings.pop_ups_allowed_on.contains(&site);
            let label = format!("Allow pop-ups on {site}");
            rows.push(Row::new(&label, Choice::TogglePopUpsOn(site)).with_check(is_allowed));
        }
        rows.push(Row::new("Block pop-ups", Choice::TogglePopUpBlocking).with_check(is_on));
        rows
    }

    pub(super) fn toggle_pop_up_blocking(&mut self) {
        self.settings.pop_up_blocking = self.tabs.blocks_pop_ups.get().then_some(false);
        self.pop_up_choices_changed();
    }

    pub(super) fn toggle_pop_ups_on(&mut self, site: String) {
        let sites = &mut self.settings.pop_ups_allowed_on;
        match sites.iter().position(|other| *other == site) {
            Some(index) => _ = sites.remove(index),
            None => sites.push(site),
        }
        self.pop_up_choices_changed();
    }

    pub(super) fn allow_pop_ups_on(&mut self, site: String) {
        if !self.settings.pop_ups_allowed_on.contains(&site) {
            self.toggle_pop_ups_on(site);
        }
    }

    /// Whether the user lets the active page open whatever it wants.
    fn allows_pop_ups(&self) -> bool {
        let site = self.tabs.url().as_ref().and_then(site);
        !self.tabs.blocks_pop_ups.get()
            || site.is_some_and(|site| self.settings.pop_ups_allowed_on.contains(&site))
    }

    /// The page stays as it is, because the user may have filled something in.
    pub(super) fn pop_up_choices_changed(&mut self) {
        self.save_settings();
        choose(&self.tabs, &self.settings);
        self.redraw_strip();
    }
}

fn shortened(url: &Url) -> String {
    let text = address::for_copying(url);
    let mut start: String = text.chars().take(LONGEST).collect();
    if start.len() < text.len() {
        start.push('\u{2026}');
    }
    start
}
