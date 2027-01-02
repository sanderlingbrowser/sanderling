//! What an `<input type=color>` opens: a field with the shades of one colour, a bar with all
//! colours, and a text box for the code of one.

use std::sync::Arc;

use servo::RgbColor;
use vello_cpu::Pixmap;
use vello_cpu::color::PremulRgba8;
use vello_cpu::kurbo::{Point, Rect};

use crate::canvas::{Canvas, Color};
use crate::parts::{Kind, Part as Piece};
use crate::strip::{Colors, TEXT_SIZE, draw_field, rounded, scaled};
use crate::text::Fonts;
use crate::text_field::TextField;

pub const WIDTH: f64 = 244.0;
pub const HEIGHT: f64 = 232.0;
const SHADES: Rect = Rect::new(14.0, 14.0, 230.0, 144.0);
const HUES: Rect = Rect::new(14.0, 154.0, 230.0, 168.0);
const SAMPLE: Rect = Rect::new(14.0, 184.0, 46.0, 216.0);
const FIELD: Rect = Rect::new(54.0, 184.0, 152.0, 216.0);
const BUTTON: Rect = Rect::new(162.0, 184.0, 230.0, 216.0);

/// The number of the text box.
pub const FIELD_ID: usize = 2;

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Shades,
    Hues,
}

pub struct ColorPicker {
    /// From 0 to 6, where 0 and 6 are red, 2 is green and 4 is blue.
    hue: f64,
    /// Both from 0 to 1.
    saturation: f64,
    value: f64,
    pub field: TextField,
    /// What the mouse is pressed on.
    held: Option<Part>,
    /// The shades of the hue that it was drawn for.
    shades: Option<(f64, Arc<Pixmap>)>,
    hues: Option<Arc<Pixmap>>,
}

impl ColorPicker {
    pub fn new(color: Option<RgbColor>) -> Self {
        let mut picker = Self {
            hue: 0.0,
            saturation: 0.0,
            value: 0.0,
            field: TextField::default(),
            held: None,
            shades: None,
            hues: None,
        };
        if let Some(color) = color {
            picker.set([color.red, color.green, color.blue]);
        }
        picker.write();
        picker
    }

    pub fn color(&self) -> RgbColor {
        let [red, green, blue] = to_rgb(self.hue, self.saturation, self.value);
        RgbColor { red, green, blue }
    }

    fn set(&mut self, color: [u8; 3]) {
        let (hue, saturation, value) = from_rgb(color);
        // Greys have no hue, and black no saturation, so those stay for going back.
        if saturation > 0.0 {
            self.hue = hue;
        }
        if value > 0.0 {
            self.saturation = saturation;
        }
        self.value = value;
    }

    fn write(&mut self) {
        let RgbColor { red, green, blue } = self.color();
        self.field.set(&format!("#{red:02x}{green:02x}{blue:02x}"));
        self.field.select_all();
    }

    /// Takes over what was typed, once that is a colour.
    pub fn typed(&mut self) {
        if let Some(color) = parse(self.field.text()) {
            self.set(color);
        }
    }

    /// The mouse was pressed. Returns whether that was on the button.
    pub fn click(&mut self, point: (f64, f64)) -> bool {
        // The bar is thin, so close to it is enough.
        self.held = if SHADES.contains(point) {
            Some(Part::Shades)
        } else if HUES.inset(5.0).contains(point) {
            Some(Part::Hues)
        } else {
            None
        };
        self.drag(point);
        BUTTON.contains(point)
    }

    /// The shades are 0 and the hues 1, then come the text box and the button.
    pub fn pieces(&self, corner: Point, scale: f64) -> Vec<Piece> {
        let shade = format!(
            "{:.0}% strong, {:.0}% bright",
            self.saturation * 100.0,
            self.value * 100.0
        );
        vec![
            Piece::new(0, Kind::Slider(self.saturation), "Shade", SHADES, corner, scale).with_value(&shade),
            Piece::new(1, Kind::Slider(self.hue / 6.0), "Colour", HUES, corner, scale),
            Piece::field(FIELD_ID, "Code of the colour", &self.field, FIELD, corner, scale),
            Piece::new(3, Kind::Button, "OK", BUTTON, corner, scale),
        ]
    }

    /// Moves the sign on the shades or on the hues by some steps to the right and up.
    pub fn nudge(&mut self, id: usize, right: f64, up: f64) {
        const STEP: f64 = 0.02;
        if id == 0 {
            self.saturation = (self.saturation + right * STEP).clamp(0.0, 1.0);
            self.value = (self.value + up * STEP).clamp(0.0, 1.0);
        } else {
            self.hue = (self.hue + (right + up) * STEP * 6.0).clamp(0.0, 6.0);
        }
        self.write();
    }

    pub fn release(&mut self) {
        self.held = None;
    }

    /// The mouse was moved. Returns whether it looks different now.
    pub fn drag(&mut self, (x, y): (f64, f64)) -> bool {
        let part = |place: f64, start: f64, length: f64| ((place - start) / length).clamp(0.0, 1.0);
        match self.held {
            Some(Part::Shades) => {
                self.saturation = part(x, SHADES.x0, SHADES.width());
                self.value = 1.0 - part(y, SHADES.y0, SHADES.height());
            }
            Some(Part::Hues) => self.hue = 6.0 * part(x, HUES.x0, HUES.width()),
            None => return false,
        }
        self.write();
        true
    }

    pub fn draw(&mut self, canvas: &mut Canvas, fonts: &mut Fonts, colors: &Colors, scale: f64) {
        let hue = self.hue;
        if self.shades.as_ref().is_none_or(|(drawn, _)| *drawn != hue) {
            let picture = picture(SHADES, scale, |x, y| to_rgb(hue, x, 1.0 - y));
            self.shades = picture.map(|picture| (hue, picture));
        }
        if self.hues.is_none() {
            self.hues = picture(HUES, scale, |x, _| to_rgb(6.0 * x, 1.0, 1.0));
        }
        let corner = |area: Rect| ((area.x0 * scale).round(), (area.y0 * scale).round());
        if let Some((_, shades)) = &self.shades {
            canvas.image(shades, corner(SHADES));
        }
        if let Some(hues) = &self.hues {
            canvas.image(hues, corner(HUES));
        }
        let [red, green, blue] = to_rgb(self.hue, self.saturation, self.value);
        let color = Color::from_rgb8(red, green, blue);
        let place = Point::new(
            SHADES.x0 + self.saturation * SHADES.width(),
            SHADES.y0 + (1.0 - self.value) * SHADES.height(),
        );
        mark(
            canvas,
            Rect::from_center_size(place, (14.0, 14.0)),
            color,
            scale,
        );
        let [red, green, blue] = to_rgb(self.hue, 1.0, 1.0);
        let place = Point::new(HUES.x0 + self.hue / 6.0 * HUES.width(), HUES.center().y);
        let hue = Color::from_rgb8(red, green, blue);
        mark(
            canvas,
            Rect::from_center_size(place, (8.0, 20.0)),
            hue,
            scale,
        );

        canvas.fill(&rounded(SAMPLE, 6.0, scale), colors.faint);
        canvas.fill(&rounded(SAMPLE.inset(-1.0), 5.0, scale), color);
        draw_field(canvas, fonts, &self.field, FIELD, true, scale, colors);
        canvas.fill(&rounded(BUTTON, 6.0, scale), colors.accent);
        let size = (TEXT_SIZE * scale) as f32;
        let line = fonts.line("OK", size);
        let x = BUTTON.center().x * scale - f64::from(line.width) / 2.0;
        let y = (BUTTON.center().y + TEXT_SIZE * 0.36) * scale;
        canvas.text(&line, size, (x, y), colors.front);
    }
}

/// A sign on a picture that shows on every colour.
fn mark(canvas: &mut Canvas, area: Rect, color: Color, scale: f64) {
    let radius = |area: Rect| area.width().min(area.height()) / 2.0;
    let white = Color::from_rgb8(0xff, 0xff, 0xff);
    for (inset, color) in [(0.0, Color::BLACK), (-1.0, white), (-3.0, color)] {
        let area = area.inset(inset);
        canvas.fill(&rounded(area, radius(area), scale), color);
    }
}

/// Fills an area with the colours for places from 0 to 1.
fn picture(area: Rect, scale: f64, color: impl Fn(f64, f64) -> [u8; 3]) -> Option<Arc<Pixmap>> {
    let area = scaled(area, scale);
    let (width, height) = (area.width().round() as u16, area.height().round() as u16);
    if width < 2 || height < 2 {
        return None;
    }
    let mut pixels = Vec::with_capacity(usize::from(width) * usize::from(height));
    for y in 0..height {
        for x in 0..width {
            let place = |place: u16, length: u16| f64::from(place) / f64::from(length - 1);
            let [r, g, b] = color(place(x, width), place(y, height));
            pixels.push(PremulRgba8 { r, g, b, a: 255 });
        }
    }
    Some(Arc::new(Pixmap::from_parts(pixels, width, height)))
}

fn to_rgb(hue: f64, saturation: f64, value: f64) -> [u8; 3] {
    [5.0, 3.0, 1.0].map(|offset| {
        let distance = (hue + offset) % 6.0;
        let part = distance.min(4.0 - distance).clamp(0.0, 1.0);
        ((value - value * saturation * part) * 255.0).round() as u8
    })
}

fn from_rgb(color: [u8; 3]) -> (f64, f64, f64) {
    let [red, green, blue] = color.map(|part| f64::from(part) / 255.0);
    let value = red.max(green).max(blue);
    let range = value - red.min(green).min(blue);
    if range == 0.0 {
        return (0.0, 0.0, value);
    }
    let hue = if value == red {
        ((green - blue) / range + 6.0) % 6.0
    } else if value == green {
        (blue - red) / range + 2.0
    } else {
        (red - green) / range + 4.0
    };
    (hue, range / value, value)
}

/// Reads `#fa0`, `#ffaa00` or the same without the sign.
fn parse(text: &str) -> Option<[u8; 3]> {
    let text = text.trim();
    let digits = text.strip_prefix('#').unwrap_or(text);
    if !digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    let number = u32::from_str_radix(digits, 16).ok()?;
    match digits.len() {
        3 => Some([8, 4, 0].map(|shift| (number >> shift & 0xf) as u8 * 0x11)),
        6 => Some([16, 8, 0].map(|shift| (number >> shift & 0xff) as u8)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_and_back() {
        for red in (0..=255).step_by(15) {
            for green in (0..=255).step_by(15) {
                for blue in (0..=255).step_by(15) {
                    let color = [red, green, blue];
                    let (hue, saturation, value) = from_rgb(color);
                    assert_eq!(to_rgb(hue, saturation, value), color);
                }
            }
        }
    }

    #[test]
    fn typing() {
        assert_eq!(parse("#fa0"), Some([0xff, 0xaa, 0]));
        assert_eq!(parse(" 12ABcd "), Some([0x12, 0xab, 0xcd]));
        assert_eq!(parse("#ffff"), None);
        assert_eq!(parse("red"), None);
        let mut picker = ColorPicker::new(None);
        assert_eq!(picker.field.text(), "#000000");
        picker.field.set("#00ff00");
        picker.typed();
        assert_eq!(picker.color().green, 255);
    }
}
