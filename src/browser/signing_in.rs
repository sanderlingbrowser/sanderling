//! Names and passwords that servers ask for themselves (HTTP sign-in).

use winit::event::KeyEvent;
use winit::keyboard::{Key, NamedKey};

use super::{Browser, edit};
use crate::sign_in::{SignIn, Wish};

impl Browser {
    pub(super) fn update_password_windows(&mut self) {
        for (page, request) in self.tabs.sign_in_requests.take() {
            let room = self.room();
            let window = SignIn::new(page, request, self.context.clone(), &mut self.fonts, room);
            self.password_windows.push(window);
            if self.password_window().is_some() {
                // The user can start typing right away.
                self.focus_address(false);
            }
            self.window.request_redraw();
        }
        self.password_windows
            .retain(|window| self.tabs.has(window.page));
    }

    pub(super) fn shown_password_window(&self) -> Option<usize> {
        let page = self.tabs.page()?.id();
        self.password_windows
            .iter()
            .position(|window| window.page == page)
    }

    /// The one for the page on the screen.
    pub(super) fn password_window(&mut self) -> Option<&mut SignIn> {
        let index = self.shown_password_window()?;
        self.password_windows.get_mut(index)
    }

    /// The page goes elsewhere, so it needs no answer.
    pub(super) fn drop_password_window(&mut self) {
        if let Some(index) = self.shown_password_window() {
            self.password_windows.remove(index);
        }
    }

    pub(super) fn password_key(&mut self, event: &KeyEvent) {
        let modifiers = self.modifiers;
        let Some(window) = self.password_window() else {
            return;
        };
        let wish = match &event.logical_key {
            Key::Named(NamedKey::Enter) => window.enter(),
            Key::Named(NamedKey::Escape) => Wish::Cancel,
            Key::Named(NamedKey::Tab) => {
                window.next_field();
                Wish::Nothing
            }
            _ => {
                edit(window.field(), event, modifiers);
                Wish::Nothing
            }
        };
        self.use_password_window(wish);
    }

    /// The mouse was pressed over a page that waits for a password.
    pub(super) fn press_on_password_window(&mut self) {
        let Some(index) = self.shown_password_window() else {
            return;
        };
        if self.is_address_focused {
            self.focus_address(false);
        }
        let select = self.modifiers.shift_key();
        let wish = self.password_windows[index].click(self.cursor, select, &mut self.fonts);
        self.use_password_window(wish);
    }

    fn use_password_window(&mut self, wish: Wish) {
        if let Some(index) = self.shown_password_window() {
            match wish {
                Wish::Nothing => {}
                Wish::SignIn => self.password_windows.remove(index).sign_in(),
                Wish::Cancel => _ = self.password_windows.remove(index),
            }
        }
        self.update_ime();
        self.window.request_redraw();
    }
}
