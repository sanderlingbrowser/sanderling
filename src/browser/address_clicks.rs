//! What the mouse does in the address bar, which is the same as in Chromium: the first click
//! selects everything, the second a word, the third everything again.

use std::time::Instant;

use servo::DevicePoint;

use super::{Browser, DOUBLE_CLICK};

/// How far the mouse can move between two clicks that belong together, or while it is pressed
/// before it selects something. In pixels of a screen without scaling.
const STEADY: f32 = 4.0;

/// The last click on the address bar.
pub struct AddressClick {
    at: Instant,
    cursor: DevicePoint,
    /// How many clicks in a row this is, from 1 to 3.
    count: u8,
    /// Whether it has given the bar the focus.
    is_first: bool,
    /// Whether the mouse has selected something since, so that the next click is not its second.
    is_dragged: bool,
    /// Where in the address it was. The address is longer once the bar has the focus.
    position: usize,
}

impl Browser {
    pub(super) fn click_address(&mut self) {
        let now = Instant::now();
        let before = self.address_click.take().filter(|click| {
            !click.is_dragged
                && now - click.at < DOUBLE_CLICK
                && self.is_near(click.cursor)
                && self.is_address_focused
        });
        let count = before.as_ref().map_or(1, |click| click.count % 3 + 1);
        let is_first = !self.is_address_focused;
        let mut position = self.address_position();
        if is_first {
            let short = self.address.text().to_owned();
            self.focus_address(true);
            // `focus_address` puts back what the short form leaves out at the start.
            position += self.address.text().find(&short).unwrap_or(0);
        } else {
            match count {
                1 => self.address.move_to(position, self.modifiers.shift_key()),
                2 => {
                    if let Some(first) = before.filter(|click| click.is_first) {
                        // The text has moved under the mouse in the meantime.
                        position = first.position;
                    }
                    self.address.select_word(position);
                }
                _ => self.address.select_all(),
            }
        }
        self.address_click = Some(AddressClick {
            at: now,
            cursor: self.cursor,
            count,
            is_first,
            is_dragged: false,
            position,
        });
        self.redraw_strip();
    }

    /// The mouse has moved after it was pressed on the address bar.
    pub(super) fn drag_address(&mut self) {
        let Some(click) = &self.address_click else {
            return;
        };
        let (count, start) = (click.count, click.cursor);
        if !click.is_dragged && self.is_near(start) {
            return;
        }
        if click.is_first && !click.is_dragged {
            // Not everything after all, but from where the mouse was pressed.
            let position = self.address_position_at(start);
            self.address.move_to(position, false);
        }
        if let Some(click) = &mut self.address_click {
            click.is_dragged = true;
        }
        let position = self.address_position();
        match count {
            1 => self.address.move_to(position, true),
            2 => self.address.select_words_to(position),
            _ => {}
        }
        self.redraw_strip();
    }

    fn is_near(&self, other: DevicePoint) -> bool {
        let moved = self.cursor - other;
        let steady = STEADY * self.window.scale_factor() as f32;
        moved.x.abs() <= steady && moved.y.abs() <= steady
    }

    pub(super) fn address_position(&self) -> usize {
        self.address_position_at(self.cursor)
    }

    fn address_position_at(&self, point: DevicePoint) -> usize {
        let x = f64::from(point.x) / self.window.scale_factor();
        self.with_view(|view, strip| strip.address_position(view, x))
    }
}
