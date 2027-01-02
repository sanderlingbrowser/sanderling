//! The window with the questions about a passkey, where the system has none: which device, a PIN, a
//! code for the phone. `sanderling_authenticator` decides what comes when.

#![cfg_attr(windows, allow(dead_code))]

use std::rc::Rc;
use std::time::{Duration, Instant};

use sanderling_authenticator::{Icon, Reply, Step};
use servo::{DevicePoint, WindowRenderingContext};
use vello_cpu::kurbo::{BezPath, Circle, Point, Rect, Shape as _};
use vello_cpu::peniko::Color;
use winit::window::Theme;

use crate::canvas::Canvas;
use crate::overlay::{Room, centered, draw_button, wrap};
use crate::parts::{Kind, Part, RowState};
use crate::strip::{self, TEXT_SIZE, draw_field, field_position, rounded, scaled};
use crate::text::{Fonts, Line};
use crate::text_field::TextField;

const WIDTH: f64 = 420.0;
const PADDING: f64 = 20.0;
const LINE: f64 = 20.0;
const FIELD: f64 = 32.0;
const ROW: f64 = 40.0;
const ICON: f64 = 18.0;
const BUTTON: (f64, f64) = (84.0, 30.0);
const CODE: f64 = 232.0;
/// How much white has to be around a code, in its squares.
const CODE_BORDER: i32 = 4;
/// Rows that fit without covering everything. The others come with the arrow keys or the wheel.
const MOST_ROWS: usize = 6;

/// A click or a key this soon after the window has come was meant for the page.
const CALM: Duration = Duration::from_millis(500);

/// The numbers of the parts.
pub const FIELD_PART: usize = 0;
const CONFIRM: usize = 1;
const BACK: usize = 2;
const CANCEL: usize = 3;
const CODE_PART: usize = 4;
const LINES: usize = 10;
const ROWS: usize = 1000;

/// What a click or a key asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Wish {
    Nothing,
    Reply(Reply),
    Cancel,
}

pub struct PasskeyWindow {
    step: Step,
    title: Vec<Line>,
    text: Vec<Line>,
    rows: Vec<Line>,
    /// The row that Enter takes.
    chosen: usize,
    first_row: usize,
    field: TextField,
    /// Which squares are black, and how many there are on a side.
    code: Option<(Vec<bool>, i32)>,
    opened_at: Instant,
    canvas: Canvas,
    /// On the window, in pixels of the screen.
    place: Rect,
    scale: f64,
    is_drawn: bool,
}

impl PasskeyWindow {
    pub fn new(window: Rc<WindowRenderingContext>) -> Self {
        Self {
            step: Step::default(),
            title: Vec::new(),
            text: Vec::new(),
            rows: Vec::new(),
            chosen: 0,
            first_row: 0,
            field: TextField::secret(),
            code: None,
            opened_at: Instant::now(),
            canvas: Canvas::new(window),
            place: Rect::ZERO,
            scale: 1.0,
            is_drawn: false,
        }
    }

    pub fn show(&mut self, step: Step, fonts: &mut Fonts, room: Room) {
        self.code = step.code.as_deref().and_then(squares);
        self.step = step;
        self.field = TextField::secret();
        (self.chosen, self.first_row) = (0, 0);
        self.arrange(fonts, room);
    }

    /// Puts it in the middle, also when the window has another size.
    pub fn arrange(&mut self, fonts: &mut Fonts, room: Room) {
        self.scale = room.scale;
        let size = (TEXT_SIZE * room.scale) as f32;
        let width = ((WIDTH - 2.0 * PADDING) * room.scale) as f32;
        let mut lines = |text: &str| -> Vec<Line> {
            let lines = wrap(text, |line| fonts.line(line, size).width <= width);
            lines
                .iter()
                .map(|line| fonts.line(line.trim_end(), size))
                .collect()
        };
        self.title = lines(&self.step.title);
        self.text = lines(&self.step.text);
        let rows = self.step.rows.iter();
        self.rows = rows.map(|(_, text)| fonts.line(text, size)).collect();
        let height = self.buttons_top() + BUTTON.1 + PADDING;
        let (width, height) = ((WIDTH * room.scale).round(), (height * room.scale).round());
        self.place = centered(width, height, room);
        self.is_drawn = false;
    }

    // Where everything is, from the top, before scaling

    fn text_top(&self) -> f64 {
        PADDING + self.title.len() as f64 * LINE + 8.0
    }

    /// Below the text.
    fn middle(&self) -> f64 {
        self.text_top() + self.text.len() as f64 * LINE + PADDING / 2.0
    }

    fn shown_rows(&self) -> std::ops::Range<usize> {
        self.first_row..self.rows.len().min(self.first_row + MOST_ROWS)
    }

    fn buttons_top(&self) -> f64 {
        let code = self.code.as_ref().map_or(0.0, |_| CODE + PADDING / 2.0);
        let field = if self.step.has_field {
            FIELD + PADDING / 2.0
        } else {
            0.0
        };
        let rows = self.shown_rows().len();
        let rows = if rows > 0 {
            rows as f64 * ROW + PADDING / 2.0
        } else {
            0.0
        };
        self.middle() + code + field + rows
    }

    fn row_area(&self, index: usize) -> Rect {
        let top = self.middle() + (index - self.first_row) as f64 * ROW;
        Rect::new(PADDING, top, WIDTH - PADDING, top + ROW - 4.0)
    }

    fn field_area(&self) -> Rect {
        let top = self.middle();
        Rect::new(PADDING, top, WIDTH - PADDING, top + FIELD)
    }

    fn code_area(&self) -> Rect {
        let left = (WIDTH - CODE) / 2.0;
        Rect::new(left, self.middle(), left + CODE, self.middle() + CODE)
    }

    /// Those that are there, from the right.
    fn buttons(&self) -> Vec<(usize, &'static str, Rect)> {
        let top = self.buttons_top();
        let mut right = WIDTH - PADDING;
        let confirm = self.step.confirm.map(|label| (CONFIRM, label));
        let cancel = (self.step.confirm != Some("Close")).then_some((CANCEL, "Cancel"));
        let back = self.step.can_go_back.then_some((BACK, "Back"));
        let all = [confirm, cancel, back].into_iter().flatten();
        all.map(|(id, label)| {
            let area = Rect::new(right - BUTTON.0, top, right, top + BUTTON.1);
            right -= BUTTON.0 + 8.0;
            (id, label, area)
        })
        .collect()
    }

    // For the keyboard and for screen readers

    pub fn area(&self) -> Rect {
        self.place
    }

    pub fn title(&self) -> &str {
        &self.step.title
    }

    pub fn parts(&self) -> Vec<Part> {
        let (corner, scale) = (self.place.origin(), self.scale);
        let mut parts = Vec::new();
        let tops = [PADDING, self.text_top()];
        let mut id = LINES;
        for (lines, top) in [&self.title, &self.text].into_iter().zip(tops) {
            for (index, line) in lines.iter().enumerate() {
                let top = top + index as f64 * LINE;
                let place = Rect::new(PADDING, top, WIDTH - PADDING, top + LINE);
                parts.push(Part::new(id, Kind::Text, &line.text, place, corner, scale));
                id += 1;
            }
        }
        if self.code.is_some() {
            let name = "QR code for your phone";
            parts.push(Part::new(
                CODE_PART,
                Kind::Text,
                name,
                self.code_area(),
                corner,
                scale,
            ));
        }
        for index in self.shown_rows() {
            // A button, so that the Tab key gets there too.
            let name = &self.step.rows[index].1;
            let kind = match self.chosen == index {
                true => Kind::Row(RowState {
                    is_chosen: true,
                    ..RowState::default()
                }),
                false => Kind::Row(RowState::default()),
            };
            parts.push(Part::new(
                ROWS + index,
                kind,
                name,
                self.row_area(index),
                corner,
                scale,
            ));
        }
        if self.step.has_field {
            let place = self.field_area();
            parts.push(Part::field(
                FIELD_PART,
                "PIN",
                &self.field,
                place,
                corner,
                scale,
            ));
        }
        for (id, name, place) in self.buttons() {
            parts.push(Part::new(id, Kind::Button, name, place, corner, scale));
        }
        parts
    }

    /// The part that the keys go to if none was chosen.
    pub fn part_with_keys(&self) -> Option<usize> {
        match () {
            () if !self.rows.is_empty() => Some(ROWS + self.chosen),
            () if self.step.has_field => Some(FIELD_PART),
            () => self.step.confirm.map(|_| CONFIRM),
        }
    }

    /// The text box, if there is one. Call this also after changing it, for drawing it again.
    pub fn field(&mut self) -> Option<&mut TextField> {
        self.is_drawn = false;
        self.step.has_field.then_some(&mut self.field)
    }

    pub fn has_field(&self) -> bool {
        self.step.has_field
    }

    // What the person does

    fn is_calm(&self) -> bool {
        self.opened_at.elapsed() >= CALM
    }

    pub fn enter(&mut self) -> Wish {
        if !self.is_calm() {
            Wish::Nothing
        } else if !self.rows.is_empty() {
            Wish::Reply(Reply::Row(self.chosen))
        } else if self.step.has_field {
            match self.field.text() {
                "" => Wish::Nothing,
                pin => Wish::Reply(Reply::Typed(pin.to_owned())),
            }
        } else if self.step.confirm.is_some() {
            Wish::Reply(Reply::Confirm)
        } else {
            Wish::Nothing
        }
    }

    /// Goes to the next row, and brings it into sight.
    pub fn step_row(&mut self, forward: bool, fonts: &mut Fonts, room: Room) {
        if self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() - 1;
        self.chosen = match forward {
            true => (self.chosen + 1).min(last),
            false => self.chosen.saturating_sub(1),
        };
        let first = (self.chosen + 1).saturating_sub(MOST_ROWS);
        self.first_row = self.first_row.clamp(first, self.chosen);
        self.arrange(fonts, room);
    }

    fn inside(&self, point: DevicePoint) -> Point {
        Point::new(
            (f64::from(point.x) - self.place.x0) / self.scale,
            (f64::from(point.y) - self.place.y0) / self.scale,
        )
    }

    /// Whether the mouse is on the text box.
    pub fn is_on_text(&self, point: DevicePoint) -> bool {
        self.step.has_field && self.field_area().contains(self.inside(point))
    }

    /// Returns whether something looks different now.
    pub fn mouse_moved(&mut self, point: DevicePoint) -> bool {
        let point = self.inside(point);
        let mut rows = self.shown_rows();
        let Some(row) = rows.find(|index| self.row_area(*index).contains(point)) else {
            return false;
        };
        let is_other = self.chosen != row;
        self.chosen = row;
        self.is_drawn &= !is_other;
        is_other
    }

    pub fn click(&mut self, point: DevicePoint, select: bool, fonts: &mut Fonts) -> Wish {
        let point = self.inside(point);
        let button = self
            .buttons()
            .into_iter()
            .find(|(.., area)| area.contains(point));
        if let Some((CANCEL, ..)) = button {
            return Wish::Cancel;
        }
        if self.step.has_field && self.field_area().contains(point) {
            let area = self.field_area();
            let position = field_position(fonts, &self.field, area, true, self.scale, point.x);
            self.field.move_to(position, select);
            self.is_drawn = false;
            return Wish::Nothing;
        }
        if !self.is_calm() {
            return Wish::Nothing;
        }
        match button {
            Some((BACK, ..)) => return Wish::Reply(Reply::Back),
            Some(_) => return self.enter(),
            None => {}
        }
        let row = self
            .shown_rows()
            .find(|index| self.row_area(*index).contains(point));
        row.map_or(Wish::Nothing, |row| Wish::Reply(Reply::Row(row)))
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
        let size = (TEXT_SIZE * scale) as f32;
        let (width, height) = (self.place.width().round(), self.place.height().round());
        self.canvas.begin(width as u32, height as u32);
        let whole = Rect::new(0.0, 0.0, width, height);
        self.canvas.fill(&whole, colors.faint);
        self.canvas
            .fill(&whole.inset(-scale.round().max(1.0)), colors.front);
        let tops = [(PADDING, colors.text), (self.text_top(), colors.faint)];
        for (lines, (top, color)) in [&self.title, &self.text].into_iter().zip(tops) {
            for (index, line) in lines.iter().enumerate() {
                let y = (top + index as f64 * LINE + 14.0) * scale;
                self.canvas.text(line, size, (PADDING * scale, y), color);
            }
        }
        let code_area = scaled(self.code_area(), scale);
        if let Some((squares, side)) = &self.code {
            draw_code(&mut self.canvas, squares, *side, code_area);
        }
        for index in self.shown_rows() {
            let area = self.row_area(index);
            let back = match self.chosen == index {
                true => colors.selection,
                false => colors.field,
            };
            self.canvas.fill(&rounded(area, 6.0, scale), back);
            let icon = self.step.rows[index].0;
            let center = Point::new(area.x0 + 10.0 + ICON / 2.0, area.center().y);
            for (path, width) in picture(icon) {
                let mut path = path;
                path.apply_affine(
                    vello_cpu::kurbo::Affine::scale(scale)
                        * vello_cpu::kurbo::Affine::translate(center.to_vec2()),
                );
                self.canvas.stroke(&path, width * scale, colors.text);
            }
            let left = area.x0
                + if icon == Icon::None {
                    12.0
                } else {
                    20.0 + ICON
                };
            let y = (area.center().y + TEXT_SIZE * 0.36) * scale;
            self.canvas.clip(scaled(
                Rect::new(left, area.y0, area.x1 - 8.0, area.y1),
                scale,
            ));
            self.canvas
                .text(&self.rows[index], size, (left * scale, y), colors.text);
            self.canvas.unclip();
        }
        if self.step.has_field {
            let area = self.field_area();
            draw_field(
                &mut self.canvas,
                fonts,
                &self.field,
                area,
                true,
                scale,
                colors,
            );
        }
        for (id, label, area) in self.buttons() {
            let is_main = id == CONFIRM;
            draw_button(&mut self.canvas, fonts, colors, label, area, is_main, scale);
        }
        self.canvas.finish();
    }
}

fn squares(text: &str) -> Option<(Vec<bool>, i32)> {
    use qrcodegen::{QrCode, QrCodeEcc, QrSegment};

    // The digits need less room by themselves.
    let (start, digits) = text.split_at(text.find(|letter: char| letter.is_ascii_digit())?);
    let segments = [
        QrSegment::make_alphanumeric(start),
        QrSegment::make_numeric(digits),
    ];
    let code = QrCode::encode_segments(&segments, QrCodeEcc::Low).ok()?;
    let side = code.size();
    let squares = (0..side * side).map(|at| code.get_module(at % side, at / side));
    Some((squares.collect(), side))
}

/// Black on white whatever the colours are, as not all phones read others.
fn draw_code(canvas: &mut Canvas, squares: &[bool], side: i32, place: Rect) {
    canvas.fill(&place, Color::WHITE);
    let whole = f64::from(side + 2 * CODE_BORDER);
    // Whole pixels keep the edges sharp.
    let square = (place.width() / whole).floor().max(1.0);
    let edge = ((place.width() - square * f64::from(side)) / 2.0).floor();
    let (left, top) = (place.x0.round() + edge, place.y0.round() + edge);
    let mut path = BezPath::new();
    for (at, _) in squares
        .iter()
        .enumerate()
        .filter(|(_, is_black)| **is_black)
    {
        let at = at as i32;
        let (x, y) = (f64::from(at % side), f64::from(at / side));
        let corner = Point::new(left + x * square, top + y * square);
        let square = Rect::from_origin_size(corner, (square, square));
        path.extend(square.path_elements(0.1));
    }
    canvas.fill(&path, Color::BLACK);
}

/// Lines around the middle of an icon, and how wide they are.
fn picture(icon: Icon) -> Vec<(BezPath, f64)> {
    let line = |points: &[(f64, f64)]| {
        let mut path = BezPath::new();
        for (index, point) in points.iter().enumerate() {
            match index {
                0 => path.move_to(*point),
                _ => path.line_to(*point),
            }
        }
        path
    };
    let boxed = |x0, y0, x1, y1| Rect::new(x0, y0, x1, y1).to_rounded_rect(1.5).to_path(0.05);
    let circle = |x, y, radius| Circle::new((x, y), radius).to_path(0.05);
    let paths = match icon {
        Icon::Computer => vec![
            boxed(-7.0, -6.0, 7.0, 3.0),
            line(&[(-9.0, 6.5), (9.0, 6.5)]),
        ],
        Icon::Phone => vec![
            boxed(-4.5, -8.0, 4.5, 8.0),
            line(&[(-1.0, 5.5), (1.0, 5.5)]),
        ],
        Icon::Key => vec![
            circle(-4.5, 0.0, 3.5),
            line(&[(-1.0, 0.0), (8.0, 0.0), (8.0, 3.5)]),
            line(&[(4.5, 0.0), (4.5, 3.0)]),
        ],
        Icon::Person => {
            let mut shoulders = BezPath::new();
            shoulders.move_to((-6.5, 7.5));
            shoulders.curve_to((-6.5, 0.0), (6.5, 0.0), (6.5, 7.5));
            vec![circle(0.0, -4.0, 3.5), shoulders]
        }
        Icon::None => Vec::new(),
    };
    paths.into_iter().map(|path| (path, 1.5)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes() {
        let text = format!("FIDO:/{}", "1234567890".repeat(17));
        let (squares, side) = squares(&text).unwrap();
        assert_eq!(squares.len(), (side * side) as usize);
        // Small enough that the squares can be seen.
        assert!(side <= 41, "{side}");
        // The corner that phones look for.
        assert!(squares[0] && !squares[side as usize + 1]);
    }
}
