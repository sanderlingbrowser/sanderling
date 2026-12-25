//! The menu of a right click on the address bar.

use vello_cpu::kurbo::Rect;

use super::bookmark_bar::Choice;
use super::{Browser, TextAction, pasted};
use crate::address;
use crate::menu::Row;
use crate::strip;

impl Browser {
    pub(super) fn right_click_address(&mut self) {
        if self.is_address_focused {
            // What is selected stays so, if the click was on it.
            let position = self.address_position();
            let selection = self.address.selection();
            if !(selection.start..=selection.end).contains(&position) {
                self.address.move_to(position, false);
            }
            self.redraw_strip();
        } else {
            // Selects everything, for copying the whole address right away.
            self.focus_address(true);
        }
        let (x, y) = (f64::from(self.cursor.x), f64::from(self.cursor.y));
        self.open_address_menu(Some(Rect::new(x, y, x, y)));
    }

    /// Opens the menu at a place on the window, or under the address bar.
    pub(super) fn open_address_menu(&mut self, anchor: Option<Rect>) {
        self.close_popup();
        let scale = self.window.scale_factor();
        let anchor = anchor
            .unwrap_or_else(|| self.with_view(|view, _| strip::scaled(view.address_area(), scale)));
        let clipboard = pasted();
        let is_selected = !self.address.selected().is_empty();
        let go = if address::search_for(&clipboard).is_some() {
            "Paste and search"
        } else {
            "Paste and go"
        };
        let action = |label, action, is_possible: bool| {
            Row::new(label, is_possible.then_some(Choice::Address(action)))
        };
        let rows = vec![
            action("Undo", TextAction::Undo, self.address.can_undo()),
            Row::separator(),
            action("Cut", TextAction::Cut, is_selected),
            action("Copy", TextAction::Copy, is_selected),
            action("Paste", TextAction::Paste, !clipboard.is_empty()),
            Row::new(go, address::parse(&clipboard).map(|_| Choice::PasteAndGo)),
            action("Delete", TextAction::Delete, is_selected),
            Row::separator(),
            action(
                "Select all",
                TextAction::SelectAll,
                !self.address.text().is_empty(),
            ),
            Row::separator(),
            Row::new("History", self.history.as_ref().map(|_| Choice::History)).with_arrow(),
            Row::new("Updates", Choice::Updates).with_arrow(),
            Row::new("Report a problem", Choice::Report).with_arrow(),
        ];
        self.open_menu(rows, anchor, false);
    }

    pub(super) fn edit_address(&mut self, action: TextAction) {
        if action.apply(&mut self.address) {
            self.is_address_edited = true;
            self.suggest(false);
        }
        self.redraw_strip();
    }

    pub(super) fn paste_and_go(&mut self) {
        self.address.select_all();
        self.edit_address(TextAction::Paste);
        self.open_typed(false);
    }
}
