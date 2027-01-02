//! The window in which the user chooses the tab, the window or the screen that an extension may
//! record.

use std::rc::Rc;

use sanderling::extensions::CaptureChoice;
use sanderling_media::capture::Surface;
use servo::{DevicePoint, WindowRenderingContext};
use vello_cpu::kurbo::Rect;
use winit::window::Theme;

use crate::canvas::Canvas;
use crate::overlay::{Room, centered, wrap};
use crate::strip::{self, rounded, scaled};
use crate::text::Fonts;

const WIDTH: f64 = 480.0;
const PADDING: f64 = 20.0;
const ROW: f64 = 30.0;
const LINE: f64 = 19.0;
const GAP: f64 = 10.0;
const DOT: f64 = 16.0;
const BUTTON: f64 = 30.0;
const BUTTON_WIDTH: f64 = 96.0;
const TITLE_SIZE: f64 = 16.0;
/// More are scrolled. The half one shows that there are more.
const MOST_ROWS: f64 = 9.5;
const LEAST_ROWS: f64 = 2.5;
const LONGEST_NAME: usize = 200;

#[derive(Clone, Copy, PartialEq)]
enum Target {
    Row(usize),
    Share,
    Cancel,
}

pub enum Wish {
    Nothing,
    Cancel,
    Share(CaptureChoice),
}

enum Row {
    Heading(&'static str),
    /// Its place among the choices.
    Choice(usize),
}

pub struct CaptureDialog {
    /// The number of the question.
    pub id: u64,
    canvas: Canvas,
    text: String,
    choices: Vec<CaptureChoice>,
    rows: Vec<Row>,
    chosen: Option<usize>,
    /// How far the list is scrolled.
    offset: f64,
    lines: Vec<String>,
    /// Where the list is, without scaling.
    list: Rect,
    room: Room,
    /// On the window, in pixels of the screen.
    place: Rect,
    hovered: Option<Target>,
    is_drawn: bool,
}

impl CaptureDialog {
    pub fn new(
        id: u64,
        extension: &str,
        choices: Vec<CaptureChoice>,
        window: Rc<WindowRenderingContext>,
        fonts: &mut Fonts,
        room: Room,
    ) -> Self {
        let mut rows = Vec::new();
        for (surface, heading) in [
            (Surface::Tab, "Tabs"),
            (Surface::Screen, "Screens"),
            (Surface::Window, "Windows"),
        ] {
            let of_kind = (0..choices.len()).filter(|index| choices[*index].surface() == surface);
            let of_kind: Vec<_> = of_kind.map(Row::Choice).collect();
            if !of_kind.is_empty() {
                rows.push(Row::Heading(heading));
                rows.extend(of_kind);
            }
        }
        let text = if rows.is_empty() {
            format!("“{extension}” wants to record something, but there is nothing here for it.")
        } else {
            format!("“{extension}” will see what you choose until you stop it.")
        };
        let mut dialog = Self {
            id,
            canvas: Canvas::new(window),
            text,
            choices,
            rows,
            chosen: None,
            offset: 0.0,
            lines: Vec::new(),
            list: Rect::ZERO,
            room,
            place: Rect::ZERO,
            hovered: None,
            is_drawn: false,
        };
        dialog.arrange(fonts, room);
        dialog
    }

    /// Decides what is where. Call this when the window has another size.
    pub fn arrange(&mut self, fonts: &mut Fonts, room: Room) {
        self.room = room;
        let scale = room.scale;
        let width = WIDTH.min(room.width / scale);
        let size = (strip::TEXT_SIZE * scale) as f32;
        let space = ((width - 2.0 * PADDING) * scale) as f32;
        self.lines = wrap(&self.text, |line| fonts.line(line, size).width <= space);
        let top = PADDING + LINE + GAP + self.lines.len() as f64 * LINE + GAP;
        let below = GAP + BUTTON + PADDING;
        let left = (room.height - room.top) / scale - top - below - 2.0 * GAP;
        let most = (MOST_ROWS * ROW).min(left.max(LEAST_ROWS * ROW));
        let height = (self.rows.len() as f64 * ROW).min(most);
        self.list = Rect::new(PADDING - 8.0, top, width - PADDING + 8.0, top + height);
        let side = |length: f64| (length * scale).round();
        self.place = centered(side(width), side(self.list.y1 + below), room);
        self.scroll_by(0.0);
        self.hovered = None;
        self.is_drawn = false;
    }

    fn scroll_by(&mut self, distance: f64) {
        let most = self.rows.len() as f64 * ROW - self.list.height();
        self.offset = (self.offset + distance).clamp(0.0, most.max(0.0));
        self.is_drawn = false;
    }

    /// By so many pixels of the screen, as wheels tell it.
    pub fn scroll(&mut self, y: f64) {
        self.scroll_by(-y / self.room.scale);
    }

    fn row(&self, index: usize) -> Rect {
        let top = self.list.y0 + index as f64 * ROW - self.offset;
        Rect::new(self.list.x0, top, self.list.x1, top + ROW)
    }

    fn button(&self, index: usize) -> Rect {
        let right = self.list.x1 - 8.0 - index as f64 * (BUTTON_WIDTH + 8.0);
        let top = self.list.y1 + GAP;
        Rect::new(right - BUTTON_WIDTH, top, right, top + BUTTON)
    }

    fn at(&self, point: DevicePoint) -> Option<Target> {
        let inside = (
            (f64::from(point.x) - self.place.x0) / self.room.scale,
            (f64::from(point.y) - self.place.y0) / self.room.scale,
        );
        if self.list.contains(inside) {
            let index = (0..self.rows.len()).find(|index| self.row(*index).contains(inside))?;
            return match self.rows[index] {
                Row::Choice(choice) => Some(Target::Row(choice)),
                Row::Heading(_) => None,
            };
        }
        if self.button(0).contains(inside) {
            return Some(Target::Share);
        }
        self.button(1).contains(inside).then_some(Target::Cancel)
    }

    /// Returns whether it looks different now.
    pub fn mouse_moved(&mut self, point: DevicePoint) -> bool {
        let hovered = self.at(point);
        let is_changed = hovered != self.hovered;
        self.hovered = hovered;
        self.is_drawn &= !is_changed;
        is_changed
    }

    pub fn click(&mut self, point: DevicePoint) -> Wish {
        match self.at(point) {
            Some(Target::Row(index)) => {
                self.chosen = Some(index);
                self.is_drawn = false;
                Wish::Nothing
            }
            Some(Target::Share) => self.share(),
            Some(Target::Cancel) => Wish::Cancel,
            None => Wish::Nothing,
        }
    }

    /// Does nothing before something is chosen. This is only asked for once.
    pub fn share(&mut self) -> Wish {
        match self.chosen.take() {
            Some(index) => Wish::Share(self.choices.swap_remove(index)),
            None => Wish::Nothing,
        }
    }

    /// Chooses the next or the one before.
    pub fn step(&mut self, is_down: bool) {
        let order = self.rows.iter().enumerate().filter_map(|(row, it)| match it {
            Row::Choice(choice) => Some((row, *choice)),
            Row::Heading(_) => None,
        });
        let order: Vec<_> = order.collect();
        let now = order.iter().position(|(_, choice)| Some(*choice) == self.chosen);
        let next = match now {
            None => 0,
            Some(now) if is_down => now + 1,
            Some(now) => now.saturating_sub(1),
        };
        if let Some((row, choice)) = order.get(next) {
            self.chosen = Some(*choice);
            let place = self.row(*row);
            let above = (place.y0 - self.list.y0).min(0.0);
            let below = (place.y1 - self.list.y1).max(0.0);
            self.scroll_by(above + below);
        }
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
        let scale = self.room.scale;
        let size = (strip::TEXT_SIZE * scale) as f32;
        let rows: Vec<_> = (0..self.rows.len()).map(|index| self.row(index)).collect();
        let buttons = [self.button(0), self.button(1)];
        let canvas = &mut self.canvas;
        canvas.begin(self.place.width() as u32, self.place.height() as u32);
        let whole = Rect::new(0.0, 0.0, self.place.width(), self.place.height());
        canvas.fill(&whole, colors.faint);
        canvas.fill(&whole.inset(-scale.round().max(1.0)), colors.front);

        let title_size = (TITLE_SIZE * scale) as f32;
        let title = fonts.line("Choose what to share", title_size);
        let left = PADDING * scale;
        canvas.text(&title, title_size, (left, (PADDING + LINE * 0.7) * scale), colors.text);
        let middle = strip::TEXT_SIZE * 0.36;
        for (index, line) in self.lines.iter().enumerate() {
            let baseline = PADDING + LINE + GAP + (index as f64 + 0.7) * LINE;
            canvas.text(&fonts.line(line, size), size, (left, baseline * scale), colors.text);
        }

        canvas.clip(scaled(self.list, scale));
        for (row, place) in self.rows.iter().zip(rows) {
            if place.y1 < self.list.y0 || place.y0 > self.list.y1 {
                continue;
            }
            let baseline = (place.center().y + middle) * scale;
            match row {
                Row::Heading(text) => {
                    let line = fonts.line(text, size);
                    canvas.text(&line, size, (left, baseline), colors.faint);
                }
                Row::Choice(index) => {
                    if self.hovered == Some(Target::Row(*index)) {
                        canvas.fill(&rounded(place, 6.0, scale), colors.hover);
                    }
                    let is_on = self.chosen == Some(*index);
                    let center = (PADDING + DOT / 2.0, place.center().y);
                    let mark = Rect::from_center_size(center, (DOT, DOT));
                    let back = if is_on { colors.accent } else { colors.faint };
                    canvas.fill(&rounded(mark, DOT / 2.0, scale), back);
                    let hole = if is_on { 6.0 } else { DOT - 3.0 };
                    let hole = Rect::from_center_size(center, (hole, hole));
                    canvas.fill(&rounded(hole, DOT / 2.0, scale), colors.front);
                    let name: String =
                        self.choices[*index].name.chars().take(LONGEST_NAME).collect();
                    let text = Rect::new(PADDING + DOT + 8.0, place.y0, place.x1 - 8.0, place.y1);
                    // Not through the edges of the list.
                    canvas.clip(scaled(text.intersect(self.list), scale));
                    let line = fonts.line(&name, size);
                    canvas.text(&line, size, (text.x0 * scale, baseline), colors.text);
                    canvas.unclip();
                }
            }
        }
        canvas.unclip();

        for (index, (label, place)) in ["Share", "Cancel"].iter().zip(buttons).enumerate() {
            let is_main = index == 0 && self.chosen.is_some();
            let (back, text) = match (index, is_main) {
                (0, true) => (colors.accent, colors.front),
                (0, false) => (colors.field, colors.faint),
                _ => (colors.field, colors.text),
            };
            canvas.fill(&rounded(place, 6.0, scale), back);
            let target = if index == 0 { Target::Share } else { Target::Cancel };
            if self.hovered == Some(target) && (index == 1 || is_main) {
                canvas.fill(&rounded(place, 6.0, scale), colors.hover);
            }
            let line = fonts.line(label, size);
            let x = place.center().x * scale - f64::from(line.width) / 2.0;
            canvas.text(&line, size, (x, (place.center().y + middle) * scale), text);
        }
        canvas.finish();
    }
}
