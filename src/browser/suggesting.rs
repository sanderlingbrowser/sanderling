//! What the address bar offers while the user types, and the history behind it.

use std::sync::Arc;
use std::time::Duration;

use servo::{WebView, preconnect};
use url::Url;
use vello_cpu::Pixmap;
use winit::event::MouseButton;

use super::Browser;
use super::bookmark_bar::Choice;
use crate::address;
use crate::history::{self, News};
use crate::keys;
use crate::menu::Row as MenuRow;
use crate::picture;
use crate::private;
use crate::settings_page;
use crate::strip;
use crate::suggestions::{Kind, Row, Suggestions};
use crate::tabs::Seen;

/// How many pages are offered.
const MOST: usize = 8;

impl Browser {
    /// Brings the list up to date with what is in the address bar. It can complete the address
    /// only right after a letter was typed, or nothing could ever be deleted.
    pub(super) fn suggest(&mut self, can_complete: bool) {
        self.typed = self.address.typed().to_owned();
        let is_wanted = self.is_address_focused
            && self.is_address_edited
            && self.address.composing().is_empty()
            && !self.typed.trim().is_empty();
        if !is_wanted {
            self.suggestions = None;
            return self.redraw_strip();
        }
        self.index_bookmarks();
        let Some(history) = self.history.clone() else {
            return;
        };
        let history = history.borrow();
        let is_at_end = self.address.cursor() == self.typed.len();
        let completion = (can_complete && is_at_end)
            .then(|| history.complete(&self.typed))
            .flatten();
        let search = address::search_for(&self.typed).map(|search| Row {
            kind: Kind::Search,
            url: search.into(),
            title: self.typed.trim().to_owned(),
            detail: "Search".into(),
            icon: None,
        });
        // With a completed address, a search is what comes next.
        let first = if let Some(completion) = &completion {
            self.address.complete(&completion.rest);
            let known = history.title(&completion.url);
            let site = Row {
                kind: Kind::Address,
                title: history::without_prefix(&completion.url)
                    .trim_end_matches('/')
                    .to_owned(),
                url: completion.url.clone(),
                detail: known.unwrap_or_else(|| "Go to this site".into()),
                icon: None,
            };
            [site].into_iter().chain(search).collect()
        } else if let Some(search) = search {
            vec![search]
        } else if let Some(url) = address::parse(&self.typed) {
            vec![Row {
                kind: Kind::Address,
                title: address::short(&url),
                url: url.into(),
                detail: "Go to this address".into(),
                icon: None,
            }]
        } else {
            return;
        };
        // By the time the rest is typed, the connection is there. An address that is new can still
        // be half of another one: `github.co` belongs to somebody else than `github.com`.
        let is_known = completion.is_some() || first[0].kind == Kind::Search;
        if let Ok(url) = Url::parse(&first[0].url)
            && is_known
        {
            preconnect(&url);
        }
        self.show_suggestions(first);
    }

    /// Shows the pages that are used most, for an empty address bar.
    pub(super) fn suggest_favorites(&mut self) {
        self.typed.clear();
        self.index_bookmarks();
        self.show_suggestions(Vec::new());
    }

    /// Shows some rows and then pages. Enter takes the first of those rows unless another one is
    /// chosen.
    fn show_suggestions(&mut self, first: Vec<Row>) {
        let Some(history) = self.history.clone() else {
            return;
        };
        if self.tabs.is_fullscreen.get() {
            return;
        }
        let pages = history.borrow().search(&self.typed, MOST);
        let chosen = (!first.is_empty()).then_some(0);
        let mut rows = first;
        for page in pages {
            if rows.first().is_some_and(|first| first.url == page.url) {
                continue;
            }
            let address = Url::parse(&page.url).map(|url| address::readable(&url));
            let address = address.unwrap_or_else(|_| page.url.clone());
            let (title, detail) = if page.title.is_empty() {
                (address, String::new())
            } else {
                (page.title, address)
            };
            rows.push(Row {
                kind: Kind::Page(page.is_bookmark),
                url: page.url,
                title,
                detail,
                icon: None,
            });
        }
        self.add_icons(&mut rows);
        if rows.is_empty() {
            self.suggestions = None;
            return self.redraw_strip();
        }
        let bar = self.with_view(|view, _| view.address_area());
        let room = self.window_room();
        let context = self.context.clone();
        self.suggestions
            .get_or_insert_with(|| Suggestions::new(context))
            .show(rows, &self.typed, chosen, bar, room);
        self.redraw_strip();
    }

    fn add_icons(&mut self, rows: &mut [Row]) {
        let mut unknown = Vec::new();
        for row in rows.iter_mut().filter(|row| row.kind != Kind::Search) {
            let Some(host) = history::host(&row.url) else {
                continue;
            };
            match self.page_icons.get(host) {
                Some(icon) => row.icon = icon.clone(),
                None => {
                    self.page_icons.insert(host.to_owned(), None);
                    unknown.push(host.to_owned());
                }
            }
            if row.icon.is_none() && row.kind == Kind::Page(true) {
                row.icon = self.icon_of_bookmark(&row.url);
            }
        }
        if let Some(history) = self.history.as_ref().filter(|_| !unknown.is_empty()) {
            history.borrow().find_icons(unknown);
        }
    }

    /// Pinned tabs show nothing but an icon, also before their pages have loaded.
    pub(super) fn find_pinned_icons(&self) {
        let mut hosts = self.tabs.pinned_without_icon();
        hosts.sort();
        hosts.dedup();
        hosts.retain(|host| match self.page_icons.get(host) {
            Some(Some(icon)) => {
                self.tabs.set_pinned_icon(host, icon);
                false
            }
            _ => true,
        });
        if let Some(history) = self.history.as_ref().filter(|_| !hosts.is_empty()) {
            history.borrow().find_icons(hosts);
        }
    }

    /// Takes the list away, and what it has put into the address bar. Returns whether there was
    /// one.
    pub(super) fn close_suggestions(&mut self) -> bool {
        let Some(suggestions) = self.suggestions.take() else {
            return false;
        };
        let is_first = suggestions.chosen().is_none_or(|(index, _)| index == 0);
        if self.is_address_focused {
            if !is_first {
                self.address.set(&self.typed);
            }
            self.address.drop_completion();
        }
        self.redraw_strip();
        true
    }

    /// Goes to another row, and shows its address in the bar.
    pub(super) fn step_suggestion(&mut self, forward: bool) {
        let Some(suggestions) = &mut self.suggestions else {
            if self.address.text().is_empty() {
                self.suggest_favorites();
            }
            return;
        };
        suggestions.step(forward);
        let Some((index, row)) = suggestions.chosen() else {
            return;
        };
        let is_typed = row.kind == Kind::Search || index == 0 && !self.typed.is_empty();
        let text = if is_typed { &self.typed } else { &row.url };
        self.address.set(text);
        self.is_address_edited = true;
        if let Ok(url) = Url::parse(&row.url) {
            preconnect(&url);
        }
        self.redraw_strip();
    }

    /// Opens what a row stands for. Returns whether there was one.
    pub(super) fn open_suggestion(&mut self, index: usize, in_new_tab: bool, show: bool) -> bool {
        let row = self
            .suggestions
            .as_ref()
            .and_then(|suggestions| suggestions.row(index));
        let Some((kind, url)) = row.map(|row| (row.kind, row.url.clone())) else {
            return false;
        };
        let Ok(address) = Url::parse(&url) else {
            return false;
        };
        if matches!(kind, Kind::Page(_))
            && self.keeps_history()
            && let Some(history) = &self.history
        {
            history.borrow_mut().choose(&self.typed, &url);
        }
        self.go(address, in_new_tab, show);
        true
    }

    /// Opens an address that the user has typed or chosen.
    pub(super) fn go(&mut self, url: Url, in_new_tab: bool, show: bool) {
        // Those of private windows are the same.
        if settings_page::is_own(&url) && private::is_private() {
            return self.open_window(Some(url), false);
        }
        if in_new_tab {
            self.tabs.open(Some(url), show);
            self.tabs.note_choice(!show);
        } else {
            self.load(url);
            self.tabs.note_choice(false);
            self.focus_address(false);
        }
    }

    /// Deletes the chosen page from the history. Returns whether one was chosen.
    pub(super) fn forget_suggestion(&mut self) -> bool {
        let chosen = self
            .suggestions
            .as_ref()
            .and_then(Suggestions::chosen)
            .filter(|(_, row)| matches!(row.kind, Kind::Page(_)))
            .map(|(_, row)| row.url.clone());
        let (Some(url), Some(history)) = (chosen, &self.history) else {
            return false;
        };
        history.borrow_mut().forget(&url);
        self.forget_reading(&url);
        self.address.set(&self.typed);
        if self.typed.is_empty() {
            self.suggest_favorites();
        } else {
            self.suggest(false);
        }
        true
    }

    /// The mouse was pressed while the list may be open. Returns whether it was on it.
    pub(super) fn press_on_suggestions(&mut self, button: MouseButton) -> bool {
        let Some(suggestions) = &self.suggestions else {
            return false;
        };
        if !suggestions.contains(self.cursor) {
            self.close_suggestions();
            return false;
        }
        if let Some(row) = suggestions.row_at(self.cursor) {
            match button {
                MouseButton::Left if !keys::has_command(self.modifiers) => {
                    self.open_suggestion(row, false, true);
                }
                MouseButton::Left | MouseButton::Middle => {
                    self.open_suggestion(row, true, false);
                }
                _ => {}
            }
        }
        true
    }

    // The history

    pub(super) fn keeps_history(&self) -> bool {
        self.history.is_some()
            && !private::is_private()
            && self.settings.keep_history != Some(false)
    }

    /// Takes in where the tabs have been, and what the thread of the history has done.
    pub(super) fn update_history(&mut self, news: &[News]) {
        let seen = self.tabs.seen.take();
        let keeps_history = self.keeps_history();
        let Some(history) = self.history.clone() else {
            return;
        };
        let mut history = history.borrow_mut();
        for seen in seen.into_iter().filter(|_| keeps_history) {
            match seen {
                Seen::Visit {
                    url,
                    title,
                    about,
                    is_typed,
                } => {
                    history.visit(&url, &title, &about, is_typed);
                    self.extensions.visited(&url, &title);
                }
                Seen::Describe { url, title, about } => history.describe(&url, &title, &about),
            }
        }
        drop(history);
        for news in news {
            match news {
                News::Imported(result) => self.history_imported(result),
                News::Icons(icons) => {
                    for (host, icon) in icons {
                        self.found_icon(host, icon.as_deref());
                    }
                }
            }
        }
    }

    fn found_icon(&mut self, host: &str, icon: Option<&str>) {
        if let Some(icon) = icon {
            self.found_start_icon(host, icon);
        }
        let icon = icon.and_then(|icon| picture::from_text(icon, self.icon_size()));
        if let Some(icon) = icon.map(Arc::new) {
            self.show_page_icon(host.to_owned(), icon);
        }
    }

    fn show_page_icon(&mut self, host: String, icon: Arc<Pixmap>) {
        if let Some(suggestions) = &mut self.suggestions
            && suggestions.set_icon(&icon, |url| history::host(url) == Some(&*host))
        {
            self.window.request_redraw();
        }
        self.tabs.set_pinned_icon(&host, &icon);
        self.page_icons.insert(host, Some(icon));
    }

    /// Keeps the icon of a page that has been opened, once for each host, or again if a larger one
    /// comes. What was kept before may be smaller than what is kept now.
    pub(super) fn keep_page_icon(&mut self, url: &Url, page: &WebView) {
        let Some(host) = history::host(url.as_str()) else {
            return;
        };
        if !self.keeps_history() {
            return;
        }
        let Some(icon) = page.favicon() else { return };
        let size = picture::kept_size(&icon, picture::LARGE);
        if self.kept_icons.get(host).is_some_and(|kept| *kept >= size) {
            return;
        }
        if let Some(history) = &self.history
            && let Some(text) = picture::to_text(&icon, picture::LARGE)
        {
            history.borrow().keep_icon(host.to_owned(), text);
            self.kept_icons.insert(host.to_owned(), size);
        }
        if let Some(small) = picture::favicon(&icon, self.icon_size()) {
            self.show_page_icon(host.to_owned(), Arc::new(small));
        }
    }

    fn icon_size(&self) -> u32 {
        (strip::ICON * self.window.scale_factor()).round() as u32
    }

    /// Makes the bookmarks searchable, if they have changed.
    pub(super) fn index_bookmarks(&mut self) {
        if let (Some(history), Some(bookmarks)) = (&self.history, &self.bookmarks)
            && !std::mem::replace(&mut self.are_bookmarks_indexed, true)
        {
            history.borrow_mut().set_bookmarks(bookmarks.pages().into_iter());
        }
    }

    /// What can be done with the history, for a menu.
    pub(super) fn history_rows(&self) -> Vec<MenuRow<Choice>> {
        const HOUR: Duration = Duration::from_secs(3600);
        let clear = |name, last| MenuRow::new(name, Choice::ClearHistory(last));
        let toggle = if self.keeps_history() {
            "Stop keeping history"
        } else {
            "Keep history again"
        };
        let mut rows = vec![
            clear("Clear the last hour", Some(HOUR)),
            clear("Clear the last 24 hours", Some(24 * HOUR)),
            clear("Clear all history", None),
        ];
        rows.push(MenuRow::separator());
        let label = "Cookies and other site data…";
        rows.push(MenuRow::new(label, Choice::OpenSettings("privacy")));
        // Private windows keep none anyway.
        if !private::is_private() {
            rows.push(MenuRow::new(toggle, Choice::ToggleHistory));
        }
        rows
    }

    /// Opens the menu for the history under the address bar.
    pub(super) fn open_history_menu(&mut self) {
        if self.history.is_none() || self.tabs.is_fullscreen.get() {
            return;
        }
        self.close_popup();
        let scale = self.window.scale_factor();
        let anchor = self.with_view(|view, _| strip::scaled(view.address_area(), scale));
        self.open_menu(self.history_rows(), anchor, false);
    }

    pub(super) fn clear_history(&mut self, last: Option<Duration>) {
        self.shared.focus.forget_pages();
        if let Some(history) = &self.history {
            history.borrow_mut().clear(last);
            self.shared.reading.borrow_mut().forget(last);
            self.page_icons.clear();
            self.kept_icons.clear();
            self.servo.site_data_manager().forget_machine_code();
        }
    }

    pub(super) fn toggle_history(&mut self) {
        self.settings.keep_history = self.keeps_history().then_some(false);
        self.save_settings();
    }
}
