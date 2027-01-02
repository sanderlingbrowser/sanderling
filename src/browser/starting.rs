//! What an empty tab shows and does, see `start_page`.

use url::Url;
use vello_cpu::kurbo::Rect;
use winit::event::MouseButton;

use super::Browser;
use super::bookmark_bar::Choice;
use crate::history;
use crate::keys;
use crate::menu::Row;
use crate::picture;
use crate::private;
use crate::start_page::{self, Item, Site, StartPage};

impl Browser {
    /// Brings the page of an empty tab up to date, or takes it away with its pictures.
    pub(super) fn update_start_page(&mut self) {
        let is_wanted =
            self.tabs.page().is_none() && self.tabs.url().is_none() && !private::is_private();
        if !is_wanted {
            self.start_page = None;
            return;
        }
        let context = self.context.clone();
        let page = self
            .start_page
            .get_or_insert_with(|| StartPage::new(context));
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

    pub(super) fn draw_start_page(&mut self) {
        let room = self.room();
        if let Some(page) = &mut self.start_page {
            page.draw(&mut self.fonts, self.theme, room);
        }
    }

    pub(super) fn point_at_start_page(&mut self, is_on_page: bool) {
        let cursor = is_on_page.then_some(self.cursor);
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
            (Item::Import, MouseButton::Left) => self.show_import(),
            (Item::Shield, MouseButton::Left) => self.open_shield_menu(),
            (Item::SideTabs, MouseButton::Left) => self.toggle_vertical_tabs(),
            _ => {}
        }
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
