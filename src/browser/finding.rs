//! Finding words on the page, with Ctrl+F.

use servo::JSValue;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::KeyEvent;
use winit::keyboard::{Key, NamedKey};

use super::{Browser, edit};
use crate::find_bar::{FindBar, Wish};

/// Its first lines say what it takes and answers.
const FIND: &str = include_str!("find.js");

impl Browser {
    /// Opens the bar, or goes back to typing in it.
    pub(super) fn open_find_bar(&mut self) {
        let Some(page) = self.tabs.page() else { return };
        self.blur_dock();
        self.close_popup();
        self.close_lists();
        if self.is_address_focused || self.side_panel.is_focused() {
            self.focus_address(false);
        }
        self.focus = None;
        let room = self.room();
        match &mut self.find_bar {
            Some(bar) => {
                bar.field.select_all();
                bar.is_focused = true;
                bar.changed();
            }
            None => {
                self.find_bar = Some(FindBar::new(
                    page.id(),
                    self.context.clone(),
                    &self.last_words,
                    room,
                ));
                self.find("new");
            }
        }
        if let Some(bar) = &self.find_bar {
            page.set_focused(false);
            let area = bar.area();
            self.window.set_ime_cursor_area(
                PhysicalPosition::new(area.x0, area.y0),
                PhysicalSize::new(area.width(), area.height()),
            );
        }
        self.update_ime();
        self.window.request_redraw();
    }

    pub(super) fn close_find_bar(&mut self) {
        let Some(bar) = self.find_bar.take() else {
            return;
        };
        if let Some(page) = self.tabs.get(bar.page) {
            page.evaluate_javascript(format!("({FIND})('', 'close')"), |_| {});
        }
        if let Some(page) = self.tabs.page() {
            page.set_focused(!self.is_address_focused && self.focus.is_none());
        }
        self.last_words = bar.field.text().to_owned();
        self.update_ime();
        self.window.request_redraw();
    }

    /// Goes to the next or the previous place, also while the bar is closed.
    pub(super) fn find_next(&mut self, forward: bool) {
        if self.find_bar.is_some() {
            self.find(if forward { "next" } else { "previous" });
        } else {
            self.open_find_bar();
        }
    }

    fn find(&mut self, action: &str) {
        let (Some(bar), Some(page)) = (&self.find_bar, self.tabs.page()) else {
            return;
        };
        let words = serde_json::to_string(bar.field.text()).unwrap_or_default();
        let answer = bar.answer.clone();
        let window = self.window.clone();
        page.evaluate_javascript(format!("({FIND})({words}, '{action}')"), move |found| {
            let found = match found {
                Ok(JSValue::Array(found)) => found,
                _ => Vec::new(),
            };
            answer.set(match found[..] {
                [JSValue::Number(current), JSValue::Number(count)] => {
                    Some((current as usize, count as usize))
                }
                _ => None,
            });
            window.request_redraw();
        });
    }

    /// Whether typing goes to the bar.
    pub(super) fn is_finding(&self) -> bool {
        !self.is_address_focused && self.find_bar.as_ref().is_some_and(|bar| bar.is_focused)
    }

    pub(super) fn find_key(&mut self, event: &KeyEvent) {
        match &event.logical_key {
            Key::Named(NamedKey::Enter) => return self.find_next(!self.modifiers.shift_key()),
            Key::Named(NamedKey::Escape) => return self.close_find_bar(),
            // Those that are on the screen already do not need a step each.
            Key::Named(NamedKey::PageDown) => return self.find("next-hidden"),
            Key::Named(NamedKey::PageUp) => return self.find("previous-hidden"),
            _ => {}
        }
        let Some(bar) = &mut self.find_bar else {
            return;
        };
        let is_edited = edit(&mut bar.field, event, self.modifiers);
        bar.changed();
        if is_edited {
            self.find("new");
        }
        self.window.request_redraw();
    }

    pub(super) fn find_text(&mut self, text: &str) {
        if let Some(bar) = &mut self.find_bar {
            bar.field.insert(text);
            bar.changed();
            self.find("new");
            self.window.request_redraw();
        }
    }

    /// The mouse was pressed. Returns whether it was on the bar.
    pub(super) fn press_on_find_bar(&mut self) -> bool {
        let cursor = self.cursor;
        let select = self.modifiers.shift_key();
        let Some(bar) = &mut self.find_bar else {
            return false;
        };
        if !bar.contains(cursor) {
            if bar.is_focused {
                bar.is_focused = false;
                bar.changed();
                if let Some(page) = self.tabs.page() {
                    page.set_focused(!self.is_address_focused && self.focus.is_none());
                }
                self.update_ime();
                self.window.request_redraw();
            }
            return false;
        }
        let wish = bar.click(cursor, select, &mut self.fonts);
        if self.is_address_focused {
            self.focus_address(false);
        }
        if let Some(page) = self.tabs.page() {
            page.set_focused(false);
        }
        self.update_ime();
        match wish {
            Wish::Nothing => {}
            Wish::Previous => self.find_next(false),
            Wish::Next => self.find_next(true),
            Wish::Close => self.close_find_bar(),
        }
        self.window.request_redraw();
        true
    }
}
