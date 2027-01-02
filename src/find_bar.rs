//! The small window for finding words on the page.

use std::cell::Cell;
use std::rc::Rc;

use servo::{DevicePoint, WebViewId, WindowRenderingContext};
use vello_cpu::kurbo::Rect;
use winit::window::Theme;

use crate::canvas::Canvas;
use crate::overlay::Room;
use crate::parts::{Kind, Part};
use crate::strip::{
    self, CROSS, TEXT_SIZE, draw_field, draw_lines, field_position, rounded, scaled,
};
use crate::text::Fonts;
use crate::text_field::TextField;

const WIDTH: f64 = 380.0;
const HEIGHT: f64 = 44.0;
const PADDING: f64 = 6.0;
const FIELD: f64 = 210.0;
const COUNT: f64 = 74.0;
const BUTTON: f64 = 28.0;
/// From the right side of the window, so that the scroll bar stays free.
const MARGIN: f64 = 24.0;

const UP: &[&[(f64, f64)]] = &[&[(-4.5, 2.5), (0.0, -2.5), (4.5, 2.5)]];
const DOWN: &[&[(f64, f64)]] = &[&[(-4.5, -2.5), (0.0, 2.5), (4.5, -2.5)]];

/// What a click asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Wish {
    Nothing,
    Previous,
    Next,
    Close,
}

const BUTTONS: [Wish; 3] = [Wish::Previous, Wish::Next, Wish::Close];

pub struct FindBar {
    /// The page that it looks at.
    pub page: WebViewId,
    pub field: TextField,
    /// Whether typing goes to it, and not to the page.
    pub is_focused: bool,
    /// What the page has answered: which of the places shows, from 1, and how many there are.
    pub answer: Rc<Cell<Option<(usize, usize)>>>,
    found: Option<(usize, usize)>,
    canvas: Canvas,
    /// On the window, in pixels of the screen.
    place: Rect,
    scale: f64,
    hovered: Option<Wish>,
    is_drawn: bool,
}

impl FindBar {
    pub fn new(
        page: WebViewId,
        window: Rc<WindowRenderingContext>,
        words: &str,
        room: Room,
    ) -> Self {
        let mut field = TextField::default();
        field.set(words);
        field.select_all();
        let mut bar = Self {
            page,
            field,
            is_focused: true,
            answer: Rc::default(),
            found: None,
            canvas: Canvas::new(window),
            place: Rect::ZERO,
            scale: room.scale,
            hovered: None,
            is_drawn: false,
        };
        bar.arrange(room);
        bar
    }

    /// Call this when the window has another size.
    pub fn arrange(&mut self, room: Room) {
        self.scale = room.scale;
        let (width, height) = ((WIDTH * room.scale).round(), (HEIGHT * room.scale).round());
        let left = (room.width - width - MARGIN * room.scale).max(0.0).round();
        self.place = Rect::new(left, room.top, left + width, room.top + height);
        self.is_drawn = false;
    }

    /// Call this after changing the field or the focus.
    pub fn changed(&mut self) {
        self.is_drawn = false;
    }

    pub fn area(&self) -> Rect {
        self.place
    }

    pub fn contains(&self, point: DevicePoint) -> bool {
        self.place
            .contains((f64::from(point.x), f64::from(point.y)))
    }

    /// The text box is 0, then come the buttons, and 4 says how many places there are.
    pub fn parts(&self) -> Vec<Part> {
        let (corner, scale) = (self.place.origin(), self.scale);
        let found = self.answer.get().filter(|_| !self.field.text().is_empty());
        let mut parts = vec![Part::field(0, "Find on page", &self.field, field_area(), corner, scale)];
        if let Some((current, count)) = found {
            let text = match count {
                0 => "Nothing found".to_owned(),
                count => format!("{current} of {count}"),
            };
            let place = Rect::new(PADDING + FIELD, PADDING, PADDING + FIELD + COUNT, HEIGHT - PADDING);
            parts.push(Part::new(4, Kind::Text, &text, place, corner, scale));
        }
        let can_step = found.is_some_and(|(_, count)| count > 0);
        for (index, name) in ["Previous", "Next", "Close"].into_iter().enumerate() {
            let button = Part::new(index + 1, Kind::Button, name, button_area(index), corner, scale);
            parts.push(button.enabled(can_step || BUTTONS[index] == Wish::Close));
        }
        parts
    }

    fn inside(&self, point: DevicePoint) -> (f64, f64) {
        (
            (f64::from(point.x) - self.place.x0) / self.scale,
            (f64::from(point.y) - self.place.y0) / self.scale,
        )
    }

    pub fn is_on_text(&self, point: DevicePoint) -> bool {
        field_area().contains(self.inside(point))
    }

    fn button_at(&self, point: DevicePoint) -> Option<Wish> {
        let point = self.inside(point);
        let index = (0..3).find(|index| button_area(*index).contains(point))?;
        Some(BUTTONS[index])
    }

    /// Returns whether it looks different now.
    pub fn mouse_moved(&mut self, point: DevicePoint) -> bool {
        let hovered = self.button_at(point);
        let is_changed = hovered != self.hovered;
        self.hovered = hovered;
        self.is_drawn &= !is_changed;
        is_changed
    }

    pub fn click(&mut self, point: DevicePoint, select: bool, fonts: &mut Fonts) -> Wish {
        let was_focused = std::mem::replace(&mut self.is_focused, true);
        self.is_drawn = false;
        if self.is_on_text(point) {
            let x = self.inside(point).0;
            let position =
                field_position(fonts, &self.field, field_area(), was_focused, self.scale, x);
            self.field.move_to(position, select && was_focused);
        }
        self.button_at(point).unwrap_or(Wish::Nothing)
    }

    /// Draws it again in the new colours.
    pub fn theme_changed(&mut self) {
        self.is_drawn = false;
    }

    pub fn draw(&mut self, fonts: &mut Fonts, theme: Theme) {
        let answer = self.answer.get();
        let found = answer.filter(|_| !self.field.text().is_empty());
        self.is_drawn &= found == self.found;
        self.found = found;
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
        let (width, height) = (self.place.width(), self.place.height());
        canvas.begin(width as u32, height as u32);
        let whole = Rect::new(0.0, 0.0, width, height);
        canvas.fill(&whole, colors.faint);
        canvas.fill(&whole.inset(-scale.round().max(1.0)), colors.front);
        let field = field_area();
        draw_field(
            canvas,
            fonts,
            &self.field,
            field,
            self.is_focused,
            scale,
            colors,
        );
        if let Some((current, count)) = self.found {
            let size = ((TEXT_SIZE - 1.0) * scale) as f32;
            let color = if count == 0 {
                colors.accent
            } else {
                colors.faint
            };
            let line = fonts.line(&format!("{current}/{count}"), size);
            let right = (field.x1 + COUNT - 6.0) * scale;
            let y = (HEIGHT / 2.0 + TEXT_SIZE * 0.34) * scale;
            canvas.text(&line, size, (right - f64::from(line.width), y), color);
        }
        let can_step = self.found.is_some_and(|(_, count)| count > 0);
        for (index, wish) in BUTTONS.into_iter().enumerate() {
            let area = button_area(index);
            let is_on = can_step || wish == Wish::Close;
            if self.hovered == Some(wish) && is_on {
                canvas.fill(&rounded(area, 6.0, scale), colors.hover);
            }
            let color = if is_on { colors.text } else { colors.hover };
            let lines = [UP, DOWN, CROSS][index];
            draw_lines(canvas, area.center(), lines, scale, color);
        }
        // What separates the count from the buttons.
        let left = field.x1 + COUNT;
        let line = Rect::new(left, 12.0, left + 1.0, HEIGHT - 12.0);
        canvas.fill(&scaled(line, scale), colors.hover);
        self.canvas.finish();
    }
}

fn field_area() -> Rect {
    Rect::new(PADDING, PADDING, PADDING + FIELD, HEIGHT - PADDING)
}

fn button_area(index: usize) -> Rect {
    let left = PADDING + FIELD + COUNT + 3.0 + index as f64 * BUTTON;
    let top = (HEIGHT - BUTTON) / 2.0;
    Rect::new(left, top, left + BUTTON - 2.0, top + BUTTON)
}
