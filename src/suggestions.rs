//! The list under the address bar with where the typed text can lead.

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use servo::{DevicePoint, WindowRenderingContext};
use vello_cpu::Pixmap;
use vello_cpu::kurbo::{Point, Rect};
use winit::window::Theme;

use crate::canvas::{Canvas, Color};
use crate::history::{Query, matches};
use crate::overlay::Room;
use crate::parts::{Kind as PartKind, Part, RowState};
use crate::strip::{self, ICON, TEXT_SIZE, draw_icon, draw_lines, rounded, scaled};
use crate::text::{Fonts, Line};

const ROW: f64 = 32.0;
const PADDING: f64 = 6.0;
const SIDE: f64 = 14.0;
const GAP: f64 = 10.0;
const STAR: f64 = 20.0;
const NARROWEST: f64 = 320.0;
/// The part of a row that a title can take when there is an address after it.
const TITLE_PART: f64 = 0.62;
/// More never fits, and drawing takes longer with every letter.
const LONGEST: usize = 200;

const MAGNIFIER: &[&[(f64, f64)]] = &[
    &[
        (2.7, -1.5),
        (2.1, 0.6),
        (0.6, 2.1),
        (-1.5, 2.7),
        (-3.6, 2.1),
        (-5.1, 0.6),
        (-5.7, -1.5),
        (-5.1, -3.6),
        (-3.6, -5.1),
        (-1.5, -5.7),
        (0.6, -5.1),
        (2.1, -3.6),
        (2.7, -1.5),
    ],
    &[(1.6, 1.6), (6.0, 6.0)],
];

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Search,
    /// An address as it was typed or completed.
    Address,
    /// A page that is known, and whether it is a bookmark.
    Page(bool),
}

pub struct Row {
    pub kind: Kind,
    /// What opens.
    pub url: String,
    pub title: String,
    /// What is after the title, less visible.
    pub detail: String,
    pub icon: Option<Arc<Pixmap>>,
}

pub struct Suggestions {
    canvas: Canvas,
    rows: Vec<Row>,
    /// What was typed for these.
    query: Query,
    /// What Enter opens.
    chosen: Option<usize>,
    /// Whether the user has chosen it. The first one is chosen by itself.
    is_stepped: bool,
    hovered: Option<usize>,
    /// On the window, in pixels of the screen.
    place: Rect,
    scale: f64,
    is_drawn: bool,
}

impl Suggestions {
    pub fn new(window: Rc<WindowRenderingContext>) -> Self {
        Self {
            canvas: Canvas::new(window),
            rows: Vec::new(),
            query: Query::new(""),
            chosen: None,
            is_stepped: false,
            hovered: None,
            place: Rect::ZERO,
            scale: 1.0,
            is_drawn: false,
        }
    }

    /// Shows other rows, under the address bar, whose place is in pixels of a screen without
    /// scaling.
    pub fn show(
        &mut self,
        rows: Vec<Row>,
        typed: &str,
        chosen: Option<usize>,
        bar: Rect,
        room: Room,
    ) {
        let scale = room.scale;
        let width = (bar.width().max(NARROWEST) * scale).min(room.width).round();
        let left = (bar.x0 * scale).min(room.width - width).max(0.0).round();
        let top = ((bar.y1 + 4.0) * scale).round();
        let height = ((rows.len() as f64 * ROW + 2.0 * PADDING) * scale).round();
        let height = height.min(room.height - top).max(1.0);
        self.place = Rect::new(left, top, left + width, top + height);
        self.scale = scale;
        self.rows = rows;
        self.query = Query::new(typed);
        self.chosen = chosen;
        self.is_stepped = false;
        self.hovered = None;
        self.is_drawn = false;
    }

    pub fn chosen(&self) -> Option<(usize, &Row)> {
        let chosen = self.chosen?;
        Some((chosen, self.rows.get(chosen)?))
    }

    pub fn area(&self) -> Rect {
        self.place
    }

    /// The rows by their numbers.
    pub fn parts(&self) -> Vec<Part> {
        let width = self.place.width() / self.scale;
        let rows = self.rows.iter().enumerate();
        rows.map(|(index, row)| {
            let top = PADDING + index as f64 * ROW;
            let state = RowState {
                is_chosen: self.chosen == Some(index),
                ..RowState::default()
            };
            let place = Rect::new(4.0, top, width - 4.0, top + ROW);
            let detail = match row.kind {
                Kind::Page(true) => format!("{}, bookmark", clean(&row.detail)),
                _ => clean(&row.detail),
            };
            let (corner, title) = (self.place.origin(), clean(&row.title));
            Part::new(index, PartKind::Row(state), &title, place, corner, self.scale)
                .with_value(&detail)
        })
        .collect()
    }

    pub fn is_stepped(&self) -> bool {
        self.is_stepped
    }

    pub fn row(&self, index: usize) -> Option<&Row> {
        self.rows.get(index)
    }

    /// Goes to the next or previous row, around the ends.
    pub fn step(&mut self, forward: bool) {
        let count = self.rows.len();
        self.is_stepped = true;
        self.chosen = match (self.chosen, forward) {
            _ if count == 0 => None,
            (Some(now), true) => Some((now + 1) % count),
            (Some(now), false) => Some((now + count - 1) % count),
            (None, true) => Some(0),
            (None, false) => Some(count - 1),
        };
        self.is_drawn = false;
    }

    /// Gives rows the icon that has been found for them. Returns whether there were any.
    pub fn set_icon(&mut self, icon: &Arc<Pixmap>, is_for: impl Fn(&str) -> bool) -> bool {
        let mut is_changed = false;
        for row in &mut self.rows {
            if row.kind != Kind::Search && row.icon.is_none() && is_for(&row.url) {
                row.icon = Some(icon.clone());
                is_changed = true;
            }
        }
        self.is_drawn &= !is_changed;
        is_changed
    }

    pub fn contains(&self, point: DevicePoint) -> bool {
        self.place
            .contains((f64::from(point.x), f64::from(point.y)))
    }

    pub fn row_at(&self, point: DevicePoint) -> Option<usize> {
        if !self.contains(point) {
            return None;
        }
        let row = ((f64::from(point.y) - self.place.y0) / self.scale - PADDING) / ROW;
        (row >= 0.0 && (row as usize) < self.rows.len()).then_some(row as usize)
    }

    /// Returns whether it looks different now.
    pub fn mouse_moved(&mut self, point: DevicePoint) -> bool {
        let hovered = self.row_at(point);
        let is_changed = hovered != self.hovered;
        self.hovered = hovered;
        self.is_drawn &= !is_changed;
        is_changed
    }

    /// Draws it again in the new colours.
    pub fn theme_changed(&mut self) {
        self.is_drawn = false;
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
        canvas.begin(self.place.width() as u32, self.place.height() as u32);
        let whole = scaled(Rect::new(0.0, 0.0, width, height), scale);
        canvas.fill(&whole, colors.faint);
        canvas.fill(&whole.inset(-scale.round().max(1.0)), colors.front);
        for (index, row) in self.rows.iter().enumerate() {
            let top = PADDING + index as f64 * ROW;
            if top > height {
                break;
            }
            let middle = top + ROW / 2.0;
            let place = Rect::new(4.0, top, width - 4.0, top + ROW);
            if self.chosen == Some(index) {
                canvas.fill(&rounded(place, 6.0, scale), colors.field);
                let mark = Rect::new(4.0, top + 8.0, 7.0, top + ROW - 8.0);
                canvas.fill(&rounded(mark, 1.5, scale), colors.accent);
            } else if self.hovered == Some(index) {
                canvas.fill(&rounded(place, 6.0, scale), colors.hover);
            }
            let center = Point::new(SIDE + ICON / 2.0, middle);
            match row.kind {
                Kind::Search => draw_lines(canvas, center, MAGNIFIER, scale, colors.faint),
                _ => draw_icon(canvas, center, row.icon.as_ref(), false, scale, colors),
            }

            let mut right = width - SIDE;
            if row.kind == Kind::Page(true) {
                right -= STAR;
                // Smaller than the one in the address bar, whose size goes with the scale.
                const SIZE: f64 = 0.85;
                let center = Point::new((width - SIDE - 6.0) / SIZE, middle / SIZE);
                let star = strip::star(center, scale * SIZE);
                canvas.fill(&star, colors.accent);
            }
            let left = SIDE + ICON + GAP;
            let room = right - left;
            let (title, detail) = (clean(&row.title), clean(&row.detail));
            let most = if detail.is_empty() { 1.0 } else { TITLE_PART };
            let mut write = |text: &str, left: f64, room: f64, color: Color| {
                let line = fonts.line(text, (TEXT_SIZE * scale) as f32);
                let used = (f64::from(line.width) / scale).min(room);
                let area = Rect::new(left, top, left + used, top + ROW);
                let found = matches(text, &self.query);
                write(canvas, &line, area, scale, color, &found, colors.accent);
                used
            };
            let used = write(&title, left, room * most, colors.text);
            if !detail.is_empty() {
                let left = left + used + GAP;
                write(&detail, left, right - left, colors.faint);
            }
        }
        self.canvas.finish();
    }
}

/// Writes a line with some of its letters in another colour.
fn write(
    canvas: &mut Canvas,
    line: &Line,
    area: Rect,
    scale: f64,
    color: Color,
    found: &[Range<usize>],
    accent: Color,
) {
    if area.width() <= 0.0 {
        return;
    }
    let size = (TEXT_SIZE * scale) as f32;
    let start = (
        area.x0 * scale,
        (area.center().y + TEXT_SIZE * 0.36) * scale,
    );
    let area = scaled(area, scale);
    canvas.clip(area);
    canvas.text(line, size, start, color);
    canvas.unclip();
    for range in found {
        let (from, to) = (line.x(range.start), line.x(range.end));
        let (from, to) = (f64::from(from.min(to)), f64::from(from.max(to)));
        let part = Rect::new(
            area.x0 + from,
            area.y0,
            (area.x0 + to).min(area.x1),
            area.y1,
        );
        if part.width() > 0.0 {
            canvas.clip(part);
            canvas.text(line, size, start, accent);
            canvas.unclip();
        }
    }
}

fn clean(text: &str) -> String {
    let letters = text.trim().chars().take(LONGEST);
    letters
        .map(|letter| if letter.is_control() { ' ' } else { letter })
        .collect()
}
