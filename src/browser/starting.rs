//! What an empty tab shows and does, see `start_page`.

use std::time::{Duration, Instant};

use servo::RenderingContext;
use url::Url;
use vello_cpu::kurbo::Rect;
use winit::event::{KeyEvent, MouseButton};
use winit::keyboard::{Key, NamedKey};
use winit::window::Theme;

use super::bookmark_bar::Choice;
use super::keyboard::{Panel, Spot};
use super::{Browser, edit};
use crate::history;
use crate::keys;
use crate::menu::Row;
use crate::mood;
use crate::picture;
use crate::private;
use crate::start_page::{self, ANSWER, Dropped, Item, Shore, Site, StartPage};
use crate::text_field::TextField;
use crate::todo;

/// Longer ones would fill the page.
const LONGEST_NAME: usize = 40;

/// What the user wants to be called, as it can be shown. None if nothing is left of it.
pub(super) fn name_from(text: &str) -> Option<String> {
    // Such as those that turn the direction of everything after them around.
    let is_hidden = |letter: &char| matches!(letter, '\u{200b}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
    let clean: String = text
        .chars()
        .map(|letter| if letter.is_control() { ' ' } else { letter })
        .filter(|letter| !is_hidden(letter))
        .collect();
    let words: Vec<&str> = clean.split_whitespace().collect();
    let name: String = words.join(" ").chars().take(LONGEST_NAME).collect();
    let name = name.trim_end();
    (!name.is_empty()).then(|| name.to_owned())
}

impl Browser {
    /// Brings the page of an empty tab up to date, or takes it away with its pictures.
    pub(super) fn update_start_page(&mut self) {
        let is_wanted =
            self.tabs.page().is_none() && self.tabs.url().is_none() && !private::is_private();
        if !is_wanted {
            if self.start_page.take().is_some() {
                // The card belongs to the page that comes now.
                start_page::film::rest();
            }
            return;
        }
        if let Some(data) = &self.data {
            todo::open(data);
        }
        let asks = self.asks_for_mood();
        let name = self.settings.name.clone();
        let is_first = |(tab, _): &&(_, String)| self.tabs.id_at(self.tabs.active_index()) == Some(*tab);
        let arrival = self.arrival.as_ref().filter(is_first).map(|(_, line)| line.clone());
        let (context, theme) = (self.context.clone(), self.theme);
        let page = self
            .start_page
            .get_or_insert_with(|| StartPage::new(context, theme, asks));
        if page.follow(theme, asks, name.as_deref(), arrival.as_deref()) {
            self.window.request_redraw();
        }
        let Some(history) = &self.history else { return };
        let history = history.borrow();
        if page.revision == Some(history.revision) {
            return;
        }
        page.revision = Some(history.revision);
        let favorites = history.favorites(start_page::MOST_SITES).into_iter();
        let sites: Vec<_> = favorites
            .filter_map(|favorite| {
                let host = history::host(&favorite.url)?.to_owned();
                Some(Site::new(favorite.url, &favorite.title, host))
            })
            .collect();
        let unknown = page.show(sites);
        if !unknown.is_empty() {
            history.find_icons(unknown);
        }
        self.window.request_redraw();
    }

    /// Takes in the icon of a site, as the history keeps it.
    pub(super) fn found_start_icon(&mut self, host: &str, icon: &str) {
        let size = (start_page::ICON * self.window.scale_factor()).round() as u32;
        if let Some(page) = &mut self.start_page
            && page.wants_icon(host)
            && let Some(icon) = picture::from_text(icon, size)
        {
            page.set_icon(host, icon);
            self.window.request_redraw();
        }
    }

    /// Draws a scene once that nobody sees, as the card takes its time for the first one.
    pub(super) fn get_shore_ready(&mut self, size: (f64, f64), scene: Option<&mood::Scene>) {
        if self.context.make_current().is_err() {
            return;
        }
        let context = self.context.clone();
        let shore = self.shore.get_or_insert_with(|| Shore::new(context));
        if let Some(scene) = scene {
            shore.get_ready(size, scene);
        }
    }

    pub(super) fn draw_start_page(&mut self) {
        let room = self.room();
        if let Some(page) = &mut self.start_page {
            // Getting the card ready takes seconds on some computers. The words come first.
            if self.shore.is_none() && page.draw_words(&mut self.fonts, room) {
                self.window.request_redraw();
                return;
            }
            let context = self.context.clone();
            let shore = self.shore.get_or_insert_with(|| Shore::new(context));
            page.draw(shore, &mut self.fonts, self.theme, room);
        }
    }

    /// Has the shore go on. Returns when that is due again.
    pub(super) fn tick_start_page(&mut self) -> Option<Instant> {
        let page = self.start_page.as_ref()?;
        if page.has_film(self.shore.as_ref()) {
            self.window.request_redraw();
        }
        let next = page.next_picture(self.shore.as_ref())?;
        let now = Instant::now();
        if next > now {
            return Some(next);
        }
        self.window.request_redraw();
        // Drawing says when the next one is. This is for a window that the system does not draw,
        // as nobody can see it.
        Some(now + Duration::from_millis(250))
    }

    /// Whether the question is there. After "Not now" it waits until the next day.
    fn asks_for_mood(&self) -> bool {
        self.settings.mood.unwrap_or(true) && self.settings.mood_asked_on != Some(mood::day())
    }

    /// Whether typing goes to the answer.
    pub(super) fn is_answering(&self) -> bool {
        self.start_page.is_some() && self.focus == Some(Spot::Part(Panel::Start, ANSWER))
    }

    /// Brings the text box in line with where the keys go.
    pub(super) fn update_answering(&mut self) {
        let is_answering = self.is_answering();
        if let Some(page) = &mut self.start_page
            && page.is_typing() != is_answering
        {
            page.typed(is_answering);
            self.window.request_redraw();
        }
    }

    /// The shore rests while the window is not in front.
    pub(super) fn watch_start_page(&mut self, is_watched: bool) {
        if let Some(page) = &mut self.start_page {
            page.is_watched = is_watched;
            if !is_watched {
                page.let_go();
                start_page::film::rest();
            }
            page.used();
            self.window.request_redraw();
        }
    }

    pub(super) fn answer_key(&mut self, event: &KeyEvent) {
        match &event.logical_key {
            Key::Named(NamedKey::Enter) if self.is_listing() => return self.add_task(),
            Key::Named(NamedKey::Enter) => return self.say_mood(),
            Key::Named(NamedKey::Escape) if self.is_listing() => return self.show_list(false),
            Key::Named(NamedKey::Escape) if self.asks_place() => return self.ask_place(false),
            Key::Named(NamedKey::Escape) => return self.focus_address(true),
            _ => {}
        }
        if let Some(page) = &mut self.start_page {
            edit(&mut page.field, event, self.modifiers);
            page.typed(true);
            self.window.request_redraw();
        }
    }

    pub(super) fn answer_text(&mut self, text: &str) {
        if let Some(page) = &mut self.start_page {
            page.field.insert(text);
            page.typed(true);
            self.window.request_redraw();
        }
    }

    fn is_listing(&self) -> bool {
        self.start_page.as_ref().is_some_and(StartPage::is_listing)
    }

    fn asks_place(&self) -> bool {
        self.start_page.as_ref().is_some_and(StartPage::asks_place)
    }

    /// Asks where they would like to be, with the keys in the text box, or no longer.
    fn ask_place(&mut self, asks: bool) {
        let Some(page) = &mut self.start_page else { return };
        page.ask_place(asks);
        if asks {
            self.focus_on(Spot::Part(Panel::Start, ANSWER));
        } else {
            self.focus_address(true);
        }
        self.window.request_redraw();
    }

    /// Whether the first tab after the welcome is in front, and still empty.
    pub(super) fn has_arrived(&self) -> bool {
        let tab = self.tabs.id_at(self.tabs.active_index());
        self.arrival.as_ref().is_some_and(|(first, _)| Some(*first) == tab) && self.tabs.page().is_none() && self.tabs.url().is_none()
    }

    /// Shows the to-do list with the keys in its text box, or takes it away.
    fn show_list(&mut self, is_listing: bool) {
        let Some(page) = &mut self.start_page else { return };
        page.show_list(is_listing);
        if is_listing {
            self.focus_on(Spot::Part(Panel::Start, ANSWER));
        } else {
            self.focus_address(true);
        }
        self.window.request_redraw();
    }

    /// The text box stays ready for the next one.
    fn add_task(&mut self) {
        let Some(page) = &mut self.start_page else { return };
        if todo::add(page.field.text()) {
            page.field = TextField::default();
            page.typed(true);
            self.update_start_page();
        }
    }

    /// Takes the answer, and forgets the words.
    fn say_mood(&mut self) {
        let Some(page) = &mut self.start_page else { return };
        let (text, is_dark) = (page.field.text(), self.theme == Theme::Dark);
        let is_heard = if page.asks_place() { mood::go_to(text, is_dark) } else { mood::answer(text, is_dark) };
        if !is_heard {
            return;
        }
        page.ask_place(false);
        self.arrival = None;
        page.field = TextField::default();
        self.focus_address(true);
        self.follow_mood();
    }

    /// Shows the colours of the scene in this window. The others see it with their next update.
    pub(super) fn follow_mood(&mut self) {
        let number = mood::number();
        if number != self.mood {
            self.mood = number;
            self.apply_appearance();
            self.redraw_strip();
        }
        self.update_start_page();
    }

    pub(super) fn point_at_start_page(&mut self, is_on_page: bool) {
        let cursor = is_on_page.then_some(self.cursor);
        if is_on_page && let Some(page) = &mut self.start_page {
            let was_resting = page.next_picture(self.shore.as_ref()).is_none();
            page.used();
            if was_resting {
                self.window.request_redraw();
            }
        }
        if let Some(page) = &mut self.start_page
            && page.mouse_moved(cursor)
        {
            self.window.request_redraw();
        }
    }

    pub(super) fn click_start_page(&mut self, button: MouseButton) {
        // The mouse may not have moved since a menu was closed over it.
        self.point_at_start_page(true);
        let Some(item) = self.start_page.as_ref().and_then(StartPage::hovered) else {
            return;
        };
        match (item, button) {
            (Item::Site(url), MouseButton::Left | MouseButton::Middle) => {
                let Ok(url) = Url::parse(&url) else { return };
                let in_new_tab = button == MouseButton::Middle || keys::has_command(self.modifiers);
                self.go(url, in_new_tab, !in_new_tab);
            }
            (Item::Site(url), MouseButton::Right) => {
                let new_tab = Url::parse(&url).ok().map(Choice::OpenPage);
                let rows = vec![
                    Row::new("Open in new tab", new_tab),
                    Row::separator(),
                    Row::new("Remove from history", Choice::Forget(url)),
                ];
                let (x, y) = (f64::from(self.cursor.x), f64::from(self.cursor.y));
                self.open_menu(rows, Rect::new(x, y, x, y), false);
            }
            (Item::Answer, MouseButton::Left) => {
                let (cursor, select) = (self.cursor, self.modifiers.shift_key());
                if let Some(page) = &mut self.start_page {
                    page.press_field(cursor, select, &mut self.fonts);
                }
                self.focus_on(Spot::Part(Panel::Start, ANSWER));
            }
            (Item::List, MouseButton::Left) => self.show_list(!self.is_listing()),
            (Item::Task(id), MouseButton::Left) => {
                if let Some(page) = &mut self.start_page {
                    page.hold(id, self.cursor);
                }
            }
            (Item::Remove(id), MouseButton::Left) => {
                todo::remove(id);
                self.update_start_page();
            }
            (Item::Say, MouseButton::Left) => self.say_mood(),
            (Item::Place, MouseButton::Left) => self.ask_place(true),
            (Item::NotNow, MouseButton::Left) if self.asks_place() => self.ask_place(false),
            (Item::NotNow, MouseButton::Left) => {
                self.settings.mood_asked_on = Some(mood::day());
                self.save_settings();
                self.focus_address(true);
                self.update_start_page();
            }
            (Item::Another, MouseButton::Left) => {
                mood::another(self.theme == Theme::Dark);
                self.follow_mood();
            }
            (Item::Again, MouseButton::Left) => {
                self.arrival = None;
                mood::forget();
                self.settings.mood_asked_on = None;
                self.follow_mood();
                self.focus_on(Spot::Part(Panel::Start, ANSWER));
            }
            (Item::Help, MouseButton::Left | MouseButton::Middle) => {
                if let Ok(url) = Url::parse(&format!("https://{}/", history::HELPLINE)) {
                    self.go(url, true, true);
                }
            }
            _ => {}
        }
    }

    /// A line of the to-do list is done, or goes to another place, when the mouse lets go of it.
    pub(super) fn release_start_page(&mut self) {
        let Some(page) = &mut self.start_page else { return };
        match page.release() {
            Some(Dropped::Click(id)) => {
                todo::turn(id);
                if todo::left() == 0 {
                    page.celebrate(id);
                }
            }
            Some(Dropped::Moved(id, before)) => todo::place(id, before),
            None => return,
        }
        self.update_start_page();
        self.window.request_redraw();
    }

    /// Moves the line of the to-do list that has the keys. Returns whether there is one.
    pub(super) fn step_task(&mut self, part: usize, is_up: bool) -> bool {
        let Some(page) = &self.start_page else { return false };
        let id = match page.part_task(part) {
            Some(id) => id,
            None => return false,
        };
        if let Some((moved, before)) = page.step(part, is_up) {
            todo::place(moved, before);
            self.update_start_page();
            if let Some(part) = StartPage::part_of(id) {
                self.focus_on(Spot::Part(Panel::Start, part));
            }
        }
        true
    }

    pub(super) fn forget_page(&mut self, url: &str) {
        if let Some(history) = &self.history {
            history.borrow_mut().forget(url);
            self.forget_reading(url);
            // The icon went too if this was the last page of its site.
            self.kept_icons.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_can_be_shown() {
        assert_eq!(name_from("  Ada   Lovelace\n"), Some("Ada Lovelace".into()));
        assert_eq!(name_from("Zo\u{eb} \u{1f426}"), Some("Zo\u{eb} \u{1f426}".into()));
        assert_eq!(name_from("\u{202e}Ada\u{0}"), Some("Ada".into()));
        assert_eq!(name_from(" \u{200b}\t "), None);
        assert_eq!(name_from(&"a".repeat(200)).unwrap().len(), LONGEST_NAME);
    }
}
