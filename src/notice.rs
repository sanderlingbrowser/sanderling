//! A question in the corner that can be left alone, such as whether to reopen the tabs after a
//! crash.

use std::rc::Rc;

use servo::{DevicePoint, WindowRenderingContext};
use vello_cpu::kurbo::Rect;
use winit::window::Theme;

use crate::canvas::Canvas;
use crate::overlay::Room;
use crate::parts::{Kind, Part};
use crate::strip::{self, CROSS, TEXT_SIZE, draw_lines, rounded};
use crate::text::{Fonts, Line};

const PADDING: f64 = 16.0;
pub const HEIGHT: f64 = 52.0;
const BUTTON: f64 = 30.0;
const CLOSE: f64 = 28.0;
const MARGIN: f64 = 12.0;

#[derive(Clone, Copy, PartialEq)]
pub enum Wish {
    Nothing,
    /// By its number.
    Button(usize),
    Close,
}

pub struct Notice {
    text: Line,
    /// The first is what most want. With their widths in pixels of a screen without scaling, as
    /// that of the text.
    buttons: Vec<(Line, f64)>,
    width: f64,
    canvas: Canvas,
    /// On the window, in pixels of the screen.
    place: Rect,
    scale: f64,
    is_drawn: bool,
}

impl Notice {
    pub fn new(
        window: Rc<WindowRenderingContext>,
        text: &str,
        buttons: &[&str],
        fonts: &mut Fonts,
        room: Room,
    ) -> Self {
        let size = (TEXT_SIZE * room.scale) as f32;
        let width = |line: &Line| (f64::from(line.width) / room.scale).ceil();
        let text = fonts.line(text, size);
        let mut button = |label: &&str| {
            let line = fonts.line(label, size);
            let width = width(&line) + 28.0;
            (line, width)
        };
        let mut notice = Self {
            buttons: buttons.iter().map(&mut button).collect(),
            width: width(&text),
            text,
            canvas: Canvas::new(window),
            place: Rect::ZERO,
            scale: room.scale,
            is_drawn: false,
        };
        notice.arrange(room);
        notice
    }

    /// Call this when the window has another size.
    pub fn arrange(&mut self, room: Room) {
        let scale = room.scale;
        let (width, height) = ((self.width() * scale).round(), (HEIGHT * scale).round());
        let left = (room.width - width - MARGIN * scale).max(0.0).round();
        let top = (room.top + MARGIN * scale).round();
        self.place = Rect::new(left, top, left + width, top + height);
        self.is_drawn = false;
    }

    fn width(&self) -> f64 {
        self.close_area().x1 + 6.0
    }

    fn button_area(&self, index: usize) -> Rect {
        let before = self.buttons[..index].iter();
        let left = 2.0 * PADDING + self.width + before.map(|(_, width)| width + 8.0).sum::<f64>();
        let top = (HEIGHT - BUTTON) / 2.0;
        Rect::new(left, top, left + self.buttons[index].1, top + BUTTON)
    }

    fn close_area(&self) -> Rect {
        let left = self.button_area(self.buttons.len() - 1).x1 + 6.0;
        let top = (HEIGHT - CLOSE) / 2.0;
        Rect::new(left, top, left + CLOSE, top + CLOSE)
    }

    pub fn contains(&self, point: DevicePoint) -> bool {
        self.place
            .contains((f64::from(point.x), f64::from(point.y)))
    }

    pub fn area(&self) -> Rect {
        self.place
    }

    /// The text is 0 and the cross 1. After them come the buttons.
    pub fn parts(&self) -> Vec<Part> {
        let part = |id, kind, name: &str, place| {
            Part::new(id, kind, name, place, self.place.origin(), self.scale)
        };
        let text = Rect::new(PADDING, PADDING, PADDING + self.width, HEIGHT - PADDING);
        let mut parts = vec![part(0, Kind::Text, &self.text.text, text)];
        for (index, (label, _)) in self.buttons.iter().enumerate() {
            parts.push(part(index + 2, Kind::Button, &label.text, self.button_area(index)));
        }
        parts.push(part(1, Kind::Button, "Close", self.close_area()));
        parts
    }

    pub fn click(&self, point: DevicePoint) -> Wish {
        let point = (
            (f64::from(point.x) - self.place.x0) / self.scale,
            (f64::from(point.y) - self.place.y0) / self.scale,
        );
        let mut buttons = 0..self.buttons.len();
        if let Some(index) = buttons.find(|index| self.button_area(*index).contains(point)) {
            Wish::Button(index)
        } else if self.close_area().contains(point) {
            Wish::Close
        } else {
            Wish::Nothing
        }
    }

    /// Draws it again in the new colours.
    pub fn theme_changed(&mut self) {
        self.is_drawn = false;
    }

    pub fn draw(&mut self, theme: Theme) {
        if !self.is_drawn {
            self.is_drawn = true;
            self.draw_picture(theme);
        }
        self.canvas
            .show(self.place.x0.round() as i32, self.place.y0.round() as i32);
    }

    fn draw_picture(&mut self, theme: Theme) {
        let colors = strip::colors(theme);
        let scale = self.scale;
        let close = self.close_area();
        let areas: Vec<_> = (0..self.buttons.len())
            .map(|index| self.button_area(index))
            .collect();
        let canvas = &mut self.canvas;
        let (width, height) = (self.place.width(), self.place.height());
        canvas.begin(width as u32, height as u32);
        let whole = Rect::new(0.0, 0.0, width, height);
        canvas.fill(&whole, colors.faint);
        canvas.fill(&whole.inset(-scale.round().max(1.0)), colors.front);
        let size = (TEXT_SIZE * scale) as f32;
        let baseline = (HEIGHT / 2.0 + TEXT_SIZE * 0.36) * scale;
        canvas.text(&self.text, size, (PADDING * scale, baseline), colors.text);
        for (index, (area, (label, _))) in areas.into_iter().zip(&self.buttons).enumerate() {
            let (back, text) = match index {
                0 => (colors.accent, colors.front),
                _ => (colors.field, colors.text),
            };
            canvas.fill(&rounded(area, 6.0, scale), back);
            let x = area.center().x * scale - f64::from(label.width) / 2.0;
            canvas.text(label, size, (x, baseline), text);
        }
        draw_lines(canvas, close.center(), CROSS, scale, colors.text);
        self.canvas.finish();
    }
}
