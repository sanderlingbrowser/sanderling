//! A list to choose from that the browser itself opens, such as a folder of bookmarks.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use servo::{DevicePoint, WindowRenderingContext};
use vello_cpu::Pixmap;
use vello_cpu::kurbo::{Point, Rect};
use winit::window::Theme;

use crate::canvas::Canvas;
use crate::keys;
use crate::moving::Moving;
use crate::overlay::{Room, below};
use crate::parts::{Kind, Part, RowState};
use crate::profiles::About;
use crate::strip::{self, ICON, TEXT_SIZE, draw_avatar, draw_icon, draw_lines, rounded, scaled};
use crate::text::Fonts;

const ROW: f64 = 28.0;
const PROFILE_ROW: f64 = 46.0;
const AVATAR: f64 = 34.0;
const PADDING: f64 = 6.0;
const SIDE: f64 = 14.0;
const INDENT: f64 = 16.0;
const ARROW: f64 = 20.0;
const NARROWEST: f64 = 140.0;
const WIDEST: f64 = 340.0;
/// Between a label and its keys.
const KEYS_GAP: f64 = 28.0;
const LONGEST_LABEL: usize = 200;

pub enum Sign {
    None,
    Page(Option<Arc<Pixmap>>),
    Folder,
    /// A profile, which has a higher row.
    Profile(About, Option<Moving>),
}

pub struct Row<T> {
    label: String,
    /// The keys that do the same, at the right end.
    keys: String,
    sign: Sign,
    /// How many folders it is in.
    depth: usize,
    /// None for something that cannot be chosen.
    choice: Option<T>,
    is_separator: bool,
    /// Whether it opens another menu next to it.
    opens_menu: bool,
    is_checked: bool,
}

impl<T> Row<T> {
    pub fn new(label: &str, choice: impl Into<Option<T>>) -> Self {
        Self {
            label: label.trim().chars().take(LONGEST_LABEL).collect(),
            keys: String::new(),
            sign: Sign::None,
            depth: 0,
            choice: choice.into(),
            is_separator: false,
            opens_menu: false,
            is_checked: false,
        }
    }

    /// A row for one of the browser's own functions, with its keys in the label, as in
    /// "New tab (Ctrl+T)".
    pub fn with_keys(label: &str, choice: impl Into<Option<T>>) -> Self {
        let label = keys::label(label);
        let split = label.strip_suffix(')').and_then(|label| label.rsplit_once(" ("));
        let (label, keys) = split.unwrap_or((&label, ""));
        Self {
            keys: keys.to_owned(),
            ..Self::new(label, choice)
        }
    }

    /// What is set now, at the right end.
    pub fn with_value(self, value: &str) -> Self {
        Self { keys: value.to_owned(), ..self }
    }

    pub fn with_sign(self, sign: Sign) -> Self {
        Self { sign, ..self }
    }

    pub fn with_depth(self, depth: usize) -> Self {
        Self { depth, ..self }
    }

    pub fn with_arrow(self) -> Self {
        Self {
            opens_menu: true,
            ..self
        }
    }

    pub fn with_check(self, is_checked: bool) -> Self {
        Self { is_checked, ..self }
    }

    pub fn separator() -> Self {
        Self {
            is_separator: true,
            ..Self::new("", None)
        }
    }

    fn text_left(&self) -> f64 {
        let sign = match self.sign {
            Sign::None => 0.0,
            Sign::Profile(..) => AVATAR + 10.0,
            _ => ICON + 8.0,
        };
        SIDE + self.depth as f64 * INDENT + sign
    }

    fn height(&self) -> f64 {
        match self.sign {
            Sign::Profile(..) => PROFILE_ROW,
            _ => ROW,
        }
    }
}

pub struct Menu<T> {
    canvas: Canvas,
    rows: Vec<Row<T>>,
    /// On the window, in pixels of the screen.
    place: Rect,
    scale: f64,
    chosen: Option<usize>,
    /// The row whose own menu is open.
    pub opened: Option<usize>,
    /// How far it has scrolled.
    offset: f64,
    is_drawn: bool,
}

impl<T> Menu<T> {
    /// Opens under a part of the window, given in pixels of the screen, or next to it.
    pub fn new(
        window: Rc<WindowRenderingContext>,
        rows: Vec<Row<T>>,
        anchor: Rect,
        is_beside: bool,
        fonts: &mut Fonts,
        room: Room,
    ) -> Self {
        /// Measuring more takes too long, and the longest are rarely far down.
        const MEASURED: usize = 300;
        // Unlike what pages open, it can cover the strip.
        let room = Room { top: 0.0, ..room };
        let scale = room.scale;
        let size = (TEXT_SIZE * scale) as f32;
        let widest = rows
            .iter()
            .take(MEASURED)
            .map(|row| {
                let has_sign = row.opens_menu || row.is_checked;
                let arrow = if has_sign { ARROW } else { 0.0 };
                let text = f64::from(fonts.line(&row.label, size).width) / scale;
                let keys = match &*row.keys {
                    "" => 0.0,
                    keys => KEYS_GAP + f64::from(fonts.line(keys, size).width) / scale,
                };
                row.text_left() + text + keys + SIDE + arrow
            })
            .fold(NARROWEST, f64::max);
        let width = (widest.min(WIDEST) * scale).round().min(room.width);
        let all: f64 = rows.iter().map(Row::height).sum();
        let height = ((all + 2.0 * PADDING) * scale).round();
        let place = if is_beside {
            let left = if anchor.x1 + width <= room.width {
                anchor.x1
            } else {
                (anchor.x0 - width).max(0.0)
            };
            let height = height.min(room.height);
            let top = (anchor.y0 - PADDING * scale).min(room.height - height);
            let top = top.max(0.0);
            Rect::new(left, top, left + width, top + height)
        } else {
            below(anchor, (width, height), room)
        };
        Self {
            canvas: Canvas::new(window),
            rows,
            place,
            scale,
            chosen: None,
            opened: None,
            offset: 0.0,
            is_drawn: false,
        }
    }

    pub fn contains(&self, point: DevicePoint) -> bool {
        self.place
            .contains((f64::from(point.x), f64::from(point.y)))
    }

    fn row_at(&self, point: DevicePoint) -> Option<usize> {
        if !self.contains(point) {
            return None;
        }
        let y = (f64::from(point.y) - self.place.y0) / self.scale - PADDING + self.offset;
        let mut bottom = 0.0;
        let index = self.rows.iter().position(|row| {
            bottom += row.height();
            y < bottom
        });
        index.filter(|index| y >= 0.0 && self.rows[*index].choice.is_some())
    }

    /// Where a row starts below the first one.
    fn top(&self, index: usize) -> f64 {
        self.rows[..index].iter().map(Row::height).sum()
    }

    /// Returns whether another row is chosen now.
    pub fn mouse_moved(&mut self, point: DevicePoint) -> bool {
        let row = self.row_at(point);
        let is_changed = self.contains(point) && row != self.chosen;
        if is_changed {
            self.chosen = row;
            self.is_drawn = false;
        }
        is_changed
    }

    pub fn chosen(&self) -> Option<&T> {
        self.rows[self.chosen?].choice.as_ref()
    }

    pub fn chosen_index(&self) -> Option<usize> {
        self.chosen
    }

    /// Where the chosen row is on the window, as wide as the menu.
    pub fn chosen_area(&self) -> Option<Rect> {
        let chosen = self.chosen?;
        let top = self.top(chosen) + PADDING - self.offset;
        let top = self.place.y0 + top * self.scale;
        Some(Rect::new(
            self.place.x0,
            top,
            self.place.x1,
            top + self.rows[chosen].height() * self.scale,
        ))
    }

    /// Goes to the next or previous row that can be chosen, around the ends.
    pub fn step(&mut self, forward: bool) {
        let count = self.rows.len();
        let start = match (self.chosen, forward) {
            (Some(now), _) => now,
            (None, true) => count.saturating_sub(1),
            (None, false) => 0,
        };
        let next = (1..=count)
            .map(|step| {
                let step = if forward { step } else { count - step };
                (start + step) % count
            })
            .find(|index| self.rows[*index].choice.is_some());
        if let Some(next) = next {
            self.choose(next);
        }
    }

    /// Goes to the first or the last row that can be chosen.
    pub fn step_to_end(&mut self, last: bool) {
        self.chosen = None;
        self.step(!last);
    }

    /// Goes to the next row that starts with a letter, around the end.
    pub fn step_to(&mut self, letter: &str) {
        let letter = letter.to_lowercase();
        let count = self.rows.len();
        let first = self.chosen.map_or(0, |chosen| chosen + 1);
        let found = (first..first + count).map(|index| index % count).find(|index| {
            let row = &self.rows[*index];
            row.choice.is_some() && row.label.to_lowercase().starts_with(&letter)
        });
        if let Some(found) = found {
            self.choose(found);
        }
    }

    /// Goes to a row. Returns whether it can be chosen.
    pub fn choose(&mut self, index: usize) -> bool {
        let is_choice = self.rows.get(index).is_some_and(|row| row.choice.is_some());
        if is_choice {
            self.chosen = Some(index);
            let top = self.top(index);
            let bottom = top + self.rows[index].height();
            self.set_offset(self.offset.min(top).max(bottom - self.room()));
        }
        is_choice
    }

    pub fn area(&self) -> Rect {
        self.place
    }

    /// The rows by their numbers, without the lines between them.
    pub fn parts(&self) -> Vec<Part> {
        let width = self.place.width() / self.scale;
        let mut next = PADDING - self.offset;
        let rows = self.rows.iter().enumerate().map(|(index, row)| {
            let top = next;
            next += row.height();
            (index, row, top)
        });
        let rows = rows.filter(|(_, row, _)| !row.is_separator);
        rows.map(|(index, row, top)| {
            let state = RowState {
                is_chosen: self.chosen == Some(index),
                is_checked: row.is_checked.then_some(true),
                is_open: row.opens_menu.then_some(self.opened == Some(index)),
            };
            let place = Rect::new(4.0, top, width - 4.0, top + row.height());
            Part::new(index, Kind::Row(state), &row.label, place, self.place.origin(), self.scale)
                .with_value(&row.keys)
                .enabled(row.choice.is_some())
        })
        .collect()
    }

    pub fn scroll(&mut self, pixels: f64) {
        self.set_offset(self.offset - pixels / self.scale);
    }

    /// The height that there is for rows.
    fn room(&self) -> f64 {
        self.place.height() / self.scale - 2.0 * PADDING
    }

    fn set_offset(&mut self, offset: f64) {
        let most = (self.top(self.rows.len()) - self.room()).max(0.0);
        self.offset = offset.clamp(0.0, most);
        self.is_drawn = false;
    }

    /// Draws it again in the new colours.
    pub fn theme_changed(&mut self) {
        self.is_drawn = false;
    }

    /// Moves the avatar in the chosen row. Returns when to come again.
    /// Afterwards `needs_drawing` says whether it looks different.
    pub fn tick(&mut self, is_calm: bool) -> Option<Instant> {
        let mut next = None;
        for (index, row) in self.rows.iter_mut().enumerate() {
            let Sign::Profile(_, Some(moving)) = &mut row.sign else {
                continue;
            };
            let is_changed = if self.chosen == Some(index) && !is_calm {
                let is_changed = moving.go((AVATAR * self.scale).round() as u32);
                next = Some(moving.next());
                is_changed
            } else {
                moving.rest()
            };
            self.is_drawn &= !is_changed;
        }
        next
    }

    pub fn needs_drawing(&self) -> bool {
        !self.is_drawn
    }

    pub fn draw(&mut self, fonts: &mut Fonts, theme: Theme) {
        if !self.is_drawn {
            self.is_drawn = true;
            self.draw_picture(fonts, theme);
        }
        self.canvas
            .show(self.place.x0.round() as i32, self.place.y0.round() as i32);
    }

    fn draw_picture(&mut self, fonts: &mut Fonts, theme: Theme) {
        let colors = strip::colors(theme);
        let scale = self.scale;
        let canvas = &mut self.canvas;
        let (width, height) = (self.place.width() / scale, self.place.height() / scale);
        canvas.begin(
            self.place.width().round() as u32,
            self.place.height().round() as u32,
        );
        let whole = scaled(Rect::new(0.0, 0.0, width, height), scale);
        canvas.fill(&whole, colors.faint);
        canvas.fill(&whole.inset(-scale.round().max(1.0)), colors.front);
        canvas.clip(whole.inset(-(PADDING - 2.0) * scale));
        let size = (TEXT_SIZE * scale) as f32;
        let mut next = PADDING - self.offset;
        for (index, row) in self.rows.iter().enumerate() {
            let (top, row_height) = (next, row.height());
            next += row_height;
            if next < 0.0 || top > height {
                continue;
            }
            let middle = top + row_height / 2.0;
            if row.is_separator {
                let line = Rect::new(10.0, middle, width - 10.0, middle + 1.0);
                canvas.fill(&scaled(line, scale), colors.hover);
                continue;
            }
            let is_marked = self.chosen == Some(index) || self.opened == Some(index);
            // Fainter ones would be hard to read on that.
            let faint = if is_marked { colors.text } else { colors.faint };
            if is_marked {
                let place = Rect::new(4.0, top, width - 4.0, next);
                canvas.fill(&rounded(place, 4.0, scale), colors.selection);
            }
            let icon = match &row.sign {
                Sign::None | Sign::Profile(..) => None,
                Sign::Page(icon) => Some((icon.as_ref(), false)),
                Sign::Folder => Some((None, true)),
            };
            let left = row.text_left();
            if let Some((icon, is_folder)) = icon {
                let center = Point::new(left - 8.0 - ICON / 2.0, middle);
                draw_icon(canvas, center, icon, is_folder, scale, colors);
            }
            if let Sign::Profile(about, moving) = &row.sign {
                let center = Point::new(left - 10.0 - AVATAR / 2.0, middle);
                let picture = moving.as_ref().and_then(Moving::picture);
                draw_avatar(canvas, fonts, about, picture, center, AVATAR, scale);
            }
            let mut right = width - SIDE;
            if row.opens_menu || row.is_checked {
                right -= ARROW;
                let center = Point::new(width - SIDE - 2.0, middle);
                let lines = if row.is_checked { CHECK } else { ARROW_RIGHT };
                draw_lines(canvas, center, lines, scale, faint);
            }
            let color = if row.choice.is_some() {
                colors.text
            } else {
                colors.faint
            };
            let line = fonts.line(&row.label, size);
            canvas.clip(scaled(Rect::new(left, top, right, next), scale));
            let baseline = (middle + TEXT_SIZE * 0.36) * scale;
            canvas.text(&line, size, (left * scale, baseline), color);
            if !row.keys.is_empty() {
                let keys = fonts.line(&row.keys, size);
                let left = right * scale - f64::from(keys.width);
                canvas.text(&keys, size, (left, baseline), faint);
            }
            canvas.unclip();
        }
        canvas.unclip();
        self.canvas.finish();
    }
}

pub const CHECK: &[&[(f64, f64)]] = &[&[(-4.0, 0.0), (-1.0, 3.0), (4.0, -3.0)]];
pub const ARROW_RIGHT: &[&[(f64, f64)]] = &[&[(-2.0, -4.0), (2.0, 0.0), (-2.0, 4.0)]];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_stand_apart() {
        let row = Row::with_keys("Full screen (F11)", ());
        assert_eq!((&*row.label, &*row.keys), ("Full screen", "F11"));
        let row = Row::with_keys("Reload", ());
        assert_eq!((&*row.label, &*row.keys), ("Reload", ""));
        // The title of a page can look like it.
        assert_eq!(Row::new("Cars (F1)", ()).label, "Cars (F1)");
    }
}
