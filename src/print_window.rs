//! The window for printing: a sheet as it will come out, and what can be chosen about it.

use std::rc::Rc;
use std::sync::Arc;

use servo::{DevicePoint, WindowRenderingContext};
use vello_cpu::Pixmap;
use vello_cpu::kurbo::Rect;
use winit::window::Theme;

use crate::canvas::{Canvas, Color};
use crate::menu::CHECK;
use crate::overlay::{Room, centered, wrap};
use crate::parts::{Kind, Part as Piece};
use crate::printing::Form;
use crate::strip::{
    self, Colors, TEXT_SIZE, draw_field, draw_lines, field_position, rounded, scaled,
};
use crate::text::Fonts;
use crate::text_field::TextField;

const WIDTH: f64 = 900.0;
const HEIGHT: f64 = 660.0;
const PADDING: f64 = 20.0;
/// The column on the right.
const COLUMN: f64 = 260.0;
const TITLE_SIZE: f64 = 17.0;
const LABEL: f64 = 72.0;
const ROW: f64 = 32.0;
const STEP: f64 = 40.0;
const BOX: f64 = 16.0;
const BUTTON: f64 = 32.0;
const ARROW: f64 = 28.0;

const WHITE: Color = Color::from_rgb8(0xff, 0xff, 0xff);
const LEFT: &[&[(f64, f64)]] = &[&[(2.5, -4.5), (-2.5, 0.0), (2.5, 4.5)]];
const RIGHT: &[&[(f64, f64)]] = &[&[(-2.5, -4.5), (2.5, 0.0), (-2.5, 4.5)]];
const DOWN: &[&[(f64, f64)]] = &[&[(-4.0, -2.0), (0.0, 2.0), (4.0, -2.0)]];

/// What can be clicked. The first four open a list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    Printer,
    Paper,
    Layout,
    Copies,
    Pages,
    Backgrounds,
    Previous,
    Next,
    Accept,
    Cancel,
}

/// In the order in which the Tab key goes through them.
const ALL: [Part; 10] = [
    Part::Printer,
    Part::Paper,
    Part::Layout,
    Part::Pages,
    Part::Copies,
    Part::Backgrounds,
    Part::Accept,
    Part::Cancel,
    Part::Previous,
    Part::Next,
];
/// The number of the text box.
pub const PAGES: usize = 3;

const LISTS: [(Part, &str); 4] = [
    (Part::Printer, "Print to"),
    (Part::Paper, "Paper"),
    (Part::Layout, "Layout"),
    (Part::Copies, "Copies"),
];

/// Everything that the window says.
#[derive(Clone, PartialEq)]
pub struct Content {
    pub form: Form,
    /// None saves a PDF.
    pub printer: Option<String>,
    pub copies: u16,
    /// The sheet that shows, from 0, and how many there are. None until that is known.
    pub sheet: Option<(usize, usize)>,
    /// What is going on, or has gone wrong.
    pub message: String,
    pub is_wrong: bool,
    /// Whether it is printing, when nothing but stopping is possible.
    pub is_busy: bool,
}

pub struct PrintWindow {
    /// None only while it is being drawn on.
    canvas: Option<Canvas>,
    content: Content,
    /// Which sheets to print, as typed.
    pub pages: TextField,
    pub is_typing: bool,
    picture: Option<Arc<Pixmap>>,
    /// On the window, in pixels of the screen.
    place: Rect,
    scale: f64,
    hovered: Option<Part>,
    is_drawn: bool,
}

impl PrintWindow {
    pub fn new(window: Rc<WindowRenderingContext>, content: Content, room: Room) -> Self {
        let mut this = Self {
            canvas: Some(Canvas::new(window)),
            content,
            pages: TextField::default(),
            is_typing: false,
            picture: None,
            place: Rect::ZERO,
            scale: room.scale,
            hovered: None,
            is_drawn: false,
        };
        this.arrange(room);
        this
    }

    /// Call this when the window has another size.
    pub fn arrange(&mut self, room: Room) {
        let side = |length: f64, room_length: f64| {
            (length * room.scale)
                .min(room_length - 16.0 * room.scale)
                .max(1.0)
                .round()
        };
        let (width, height) = (
            side(WIDTH, room.width - room.left),
            side(HEIGHT, room.height - room.top),
        );
        self.scale = room.scale;
        self.place = centered(width, height, room);
        self.is_drawn = false;
    }

    /// The window's own size, in pixels of a screen without scaling.
    fn size(&self) -> (f64, f64) {
        (
            self.place.width() / self.scale,
            self.place.height() / self.scale,
        )
    }

    pub fn content(&self) -> &Content {
        &self.content
    }

    pub fn set(&mut self, content: Content) {
        if content != self.content {
            self.content = content;
            self.is_drawn = false;
        }
    }

    /// The sheet that shows, without its margins, and as large as `picture_size` says.
    pub fn show(&mut self, picture: Option<Arc<Pixmap>>) {
        self.picture = picture;
        self.is_drawn = false;
    }

    /// Call this after changing the text box or whether it has the focus.
    pub fn changed(&mut self) {
        self.is_drawn = false;
    }

    /// Where the sheet is drawn.
    fn sheet_area(&self) -> Rect {
        let (width, height) = self.size();
        let room = Rect::new(
            PADDING,
            PADDING,
            width - COLUMN - 2.0 * PADDING,
            height - 58.0,
        );
        let (sheet_width, sheet_height) = self.content.form.size();
        let factor = (room.width() / sheet_width)
            .min(room.height() / sheet_height)
            .max(1.0);
        Rect::from_center_size(room.center(), (sheet_width * factor, sheet_height * factor))
    }

    /// The size of the picture of a sheet, in pixels of the screen.
    pub fn picture_size(&self, (width, height): (u32, u32)) -> (u32, u32) {
        let inches = self.content.form.size().0;
        let factor = self.sheet_area().width() / inches * self.scale / crate::printing::RESOLUTION;
        let side = |length: u32| ((f64::from(length) * factor).round() as u32).max(1);
        (side(width), side(height))
    }

    fn area(&self, part: Part) -> Rect {
        let (width, height) = self.size();
        let left = width - PADDING - COLUMN;
        let right = width - PADDING;
        let row = |index: f64| {
            let top = PADDING + 40.0 + index * STEP;
            Rect::new(left + LABEL, top, right, top + ROW)
        };
        let sheet = Rect::new(PADDING, PADDING, left - PADDING, height - 58.0);
        let arrow = |x: f64| Rect::from_center_size((x, height - 33.0), (ARROW, ARROW));
        let bottom = height - PADDING;
        let button = (COLUMN - 8.0) / 2.0;
        match part {
            Part::Printer => row(0.0),
            Part::Paper => row(1.0),
            Part::Layout => row(2.0),
            Part::Pages => row(3.0),
            Part::Copies => row(4.0),
            Part::Backgrounds => Rect {
                x0: left - 6.0,
                ..row(if self.has(Part::Copies) { 5.0 } else { 4.0 })
            },
            Part::Previous => arrow(sheet.center().x - 60.0),
            Part::Next => arrow(sheet.center().x + 60.0),
            Part::Cancel => Rect::new(left, bottom - BUTTON, left + button, bottom),
            Part::Accept => Rect::new(right - button, bottom - BUTTON, right, bottom),
        }
    }

    /// The same on the whole window, for a list to open under.
    pub fn area_on_window(&self, part: Part) -> Rect {
        scaled(self.area(part), self.scale) + self.place.origin().to_vec2()
    }

    fn has(&self, part: Part) -> bool {
        part != Part::Copies || self.content.printer.is_some()
    }

    fn can_use(&self, part: Part) -> bool {
        let content = &self.content;
        match part {
            Part::Cancel => true,
            _ if content.is_busy => false,
            Part::Previous => content.sheet.is_some_and(|(index, _)| index > 0),
            Part::Next => content
                .sheet
                .is_some_and(|(index, count)| index + 1 < count),
            Part::Accept => content.sheet.is_some(),
            _ => self.has(part),
        }
    }

    fn inside(&self, point: DevicePoint) -> (f64, f64) {
        (
            (f64::from(point.x) - self.place.x0) / self.scale,
            (f64::from(point.y) - self.place.y0) / self.scale,
        )
    }

    pub fn whole_area(&self) -> Rect {
        self.place
    }

    /// By their places in `ALL`. After those come the number of the sheet and the message.
    pub fn pieces(&self) -> Vec<Piece> {
        let (corner, scale) = (self.place.origin(), self.scale);
        let content = &self.content;
        let mut pieces = Vec::new();
        for (id, part) in ALL.into_iter().enumerate() {
            let place = self.area(part);
            let button = |name| Piece::new(id, Kind::Button, name, place, corner, scale);
            let is_shown = match part {
                Part::Previous | Part::Next => content.sheet.is_some(),
                part => self.has(part),
            };
            if !is_shown {
                continue;
            }
            let piece = match part {
                Part::Printer | Part::Paper | Part::Layout | Part::Copies => {
                    let label = LISTS.iter().find(|(list, _)| *list == part);
                    let name = label.map_or("", |(_, label)| label);
                    Piece::new(id, Kind::List, name, place, corner, scale).with_value(&self.value(part))
                }
                Part::Pages => {
                    Piece::field(id, "Pages, such as 1-3, 5", &self.pages, place, corner, scale)
                }
                Part::Backgrounds => {
                    let kind = Kind::Check(content.form.has_backgrounds);
                    Piece::new(id, kind, "Backgrounds", place, corner, scale)
                }
                Part::Previous => button("Previous sheet"),
                Part::Next => button("Next sheet"),
                Part::Accept if content.printer.is_some() => button("Print"),
                Part::Accept => button("Save"),
                Part::Cancel => button("Cancel"),
            };
            pieces.push(piece.enabled(self.can_use(part)));
        }
        if let Some((index, count)) = content.sheet {
            let (left, right) = (self.area(Part::Previous), self.area(Part::Next));
            let place = Rect::new(left.x1, left.y0, right.x0, left.y1);
            let text = format!("Sheet {} of {count}", index + 1);
            pieces.push(Piece::new(ALL.len(), Kind::Text, &text, place, corner, scale));
        }
        if !content.message.is_empty() {
            let above = self.area(Part::Backgrounds);
            let place = Rect::new(above.x0, above.y1 + 10.0, above.x1, above.y1 + 40.0);
            let id = ALL.len() + 1;
            pieces.push(Piece::new(id, Kind::Text, &content.message, place, corner, scale));
        }
        pieces
    }

    fn at(&self, point: DevicePoint) -> Option<Part> {
        let point = self.inside(point);
        ALL.into_iter()
            .find(|part| self.can_use(*part) && self.area(*part).contains(point))
    }

    /// Returns whether it looks different now.
    pub fn mouse_moved(&mut self, point: DevicePoint) -> bool {
        let hovered = self.at(point);
        let is_changed = hovered != self.hovered;
        self.hovered = hovered;
        self.is_drawn &= !is_changed;
        is_changed
    }

    pub fn click(&mut self, point: DevicePoint, select: bool, fonts: &mut Fonts) -> Option<Part> {
        let part = self.at(point);
        let was_typing = std::mem::replace(&mut self.is_typing, part == Some(Part::Pages));
        if self.is_typing {
            let (x, area) = (self.inside(point).0, self.area(Part::Pages));
            let position = field_position(fonts, &self.pages, area, was_typing, self.scale, x);
            self.pages.move_to(position, select && was_typing);
        }
        self.is_drawn = false;
        part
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
        if let Some(canvas) = &self.canvas {
            canvas.show(self.place.x0.round() as i32, self.place.y0.round() as i32);
        }
    }

    fn value(&self, part: Part) -> String {
        let content = &self.content;
        match part {
            Part::Printer => content.printer.as_deref().unwrap_or("PDF file").to_owned(),
            Part::Paper => content.form.paper.name().to_owned(),
            Part::Layout if content.form.is_landscape => "Landscape".to_owned(),
            Part::Layout => "Portrait".to_owned(),
            Part::Copies => content.copies.to_string(),
            _ => String::new(),
        }
    }

    fn draw_picture(&mut self, fonts: &mut Fonts, theme: Theme) {
        let colors = strip::colors(theme);
        let scale = self.scale;
        // Taken out, so that the rest can still be looked at.
        let Some(mut canvas) = self.canvas.take() else {
            return;
        };
        canvas.begin(self.place.width() as u32, self.place.height() as u32);
        let whole = Rect::new(0.0, 0.0, self.place.width(), self.place.height());
        canvas.fill(&whole, colors.faint);
        canvas.fill(&whole.inset(-scale.round().max(1.0)), colors.front);
        let mut pen = Pen {
            canvas: &mut canvas,
            fonts,
            colors,
            scale,
        };
        self.draw_sheet(&mut pen);
        self.draw_column(&mut pen);
        canvas.finish();
        self.canvas = Some(canvas);
    }

    fn draw_sheet(&self, pen: &mut Pen) {
        let (width, height) = self.size();
        let scale = self.scale;
        let back = Rect::new(1.0, 1.0, width - COLUMN - 1.5 * PADDING, height - 1.0);
        pen.canvas.fill(&scaled(back, scale), pen.colors.back);
        let sheet = self.sheet_area();
        pen.canvas
            .fill(&scaled(sheet.inset(1.0), scale), pen.colors.faint);
        pen.canvas.fill(&scaled(sheet, scale), WHITE);
        if let Some(picture) = &self.picture {
            let margin = crate::printing::MARGIN * sheet.width() / self.content.form.size().0;
            let corner = ((sheet.x0 + margin) * scale, (sheet.y0 + margin) * scale);
            pen.canvas.image(picture, corner);
        }
        let Some((index, count)) = self.content.sheet else {
            return;
        };
        for (part, lines) in [(Part::Previous, LEFT), (Part::Next, RIGHT)] {
            let area = self.area(part);
            if self.hovered == Some(part) {
                pen.canvas
                    .fill(&rounded(area, 6.0, scale), pen.colors.hover);
            }
            let color = pen.color_if(self.can_use(part));
            draw_lines(pen.canvas, area.center(), lines, scale, color);
        }
        let center =
            (self.area(Part::Previous).center().x + self.area(Part::Next).center().x) / 2.0;
        let label = format!("{} of {count}", index + 1);
        pen.centered(
            &label,
            center,
            self.area(Part::Next).center().y,
            pen.colors.text,
        );
    }

    fn draw_column(&self, pen: &mut Pen) {
        let (width, _) = self.size();
        let left = width - PADDING - COLUMN;
        let colors = pen.colors;
        pen.text(
            "Print",
            left,
            PADDING + 18.0,
            TITLE_SIZE,
            COLUMN,
            colors.text,
        );
        for (part, label) in LISTS {
            if !self.has(part) {
                continue;
            }
            let area = self.area(part);
            pen.label(label, left, area);
            pen.button(area, self.hovered == Some(part), false);
            let value = self.value(part);
            let color = pen.color_if(!self.content.is_busy);
            let baseline = area.center().y + TEXT_SIZE * 0.36;
            pen.text(
                &value,
                area.x0 + 10.0,
                baseline,
                TEXT_SIZE,
                area.width() - 34.0,
                color,
            );
            draw_lines(
                pen.canvas,
                (area.x1 - 14.0, area.center().y).into(),
                DOWN,
                self.scale,
                color,
            );
        }
        let area = self.area(Part::Pages);
        pen.label("Pages", left, area);
        draw_field(
            pen.canvas,
            pen.fonts,
            &self.pages,
            area,
            self.is_typing,
            self.scale,
            colors,
        );
        if self.pages.text().is_empty() && !self.is_typing {
            let baseline = area.center().y + TEXT_SIZE * 0.36;
            pen.text(
                "All, or 1-3, 5",
                area.x0 + 10.0,
                baseline,
                TEXT_SIZE,
                200.0,
                colors.faint,
            );
        }
        let area = self.area(Part::Backgrounds);
        if self.hovered == Some(Part::Backgrounds) {
            pen.canvas
                .fill(&rounded(area, 6.0, self.scale), colors.hover);
        }
        let mark = Rect::from_center_size((area.x0 + 6.0 + BOX / 2.0, area.center().y), (BOX, BOX));
        let is_on = self.content.form.has_backgrounds;
        let back = if is_on { colors.accent } else { colors.faint };
        pen.canvas.fill(&rounded(mark, 4.0, self.scale), back);
        if is_on {
            draw_lines(pen.canvas, mark.center(), CHECK, self.scale, colors.front);
        } else {
            let inner = rounded(mark.inset(-1.5), 2.5, self.scale);
            pen.canvas.fill(&inner, colors.front);
        }
        let baseline = area.center().y + TEXT_SIZE * 0.36;
        let start = mark.x1 + 8.0;
        pen.text(
            "Backgrounds",
            start,
            baseline,
            TEXT_SIZE,
            200.0,
            colors.text,
        );

        let message = &self.content.message;
        let color = if self.content.is_wrong {
            colors.accent
        } else {
            colors.faint
        };
        let size = (TEXT_SIZE * self.scale) as f32;
        let room = (COLUMN * self.scale) as f32;
        let lines = wrap(message, |line| pen.fonts.line(line, size).width <= room);
        for (index, line) in lines.iter().take(6).enumerate() {
            let y = area.y1 + 26.0 + index as f64 * 20.0;
            pen.text(line, left, y, TEXT_SIZE, COLUMN, color);
        }

        for part in [Part::Accept, Part::Cancel] {
            let area = self.area(part);
            let is_main = part == Part::Accept && self.can_use(part);
            pen.button(area, self.hovered == Some(part), is_main);
            let label = match (part, &self.content.printer) {
                (Part::Cancel, _) => "Cancel",
                (_, Some(_)) => "Print",
                (_, None) => "Save",
            };
            let color = if is_main {
                colors.front
            } else {
                pen.color_if(self.can_use(part))
            };
            pen.centered(label, area.center().x, area.center().y, color);
        }
    }
}

/// Draws with the measures of a screen without scaling.
struct Pen<'a> {
    canvas: &'a mut Canvas,
    fonts: &'a mut Fonts,
    colors: &'static Colors,
    scale: f64,
}

impl Pen<'_> {
    fn color_if(&self, is_usable: bool) -> Color {
        if is_usable {
            self.colors.text
        } else {
            self.colors.faint
        }
    }

    fn button(&mut self, area: Rect, is_hovered: bool, is_main: bool) {
        let shape = rounded(area, 6.0, self.scale);
        let back = if is_main {
            self.colors.accent
        } else {
            self.colors.field
        };
        self.canvas.fill(&shape, back);
        if is_hovered {
            self.canvas.fill(&shape, self.colors.hover);
        }
    }

    fn label(&mut self, text: &str, left: f64, area: Rect) {
        let baseline = area.center().y + TEXT_SIZE * 0.36;
        self.text(text, left, baseline, TEXT_SIZE, LABEL, self.colors.text);
    }

    /// Cuts off what does not fit.
    fn text(&mut self, text: &str, x: f64, baseline: f64, size: f64, room: f64, color: Color) {
        let line = self.fonts.line(text, (size * self.scale) as f32);
        let start = (x * self.scale, baseline * self.scale);
        let area = Rect::new(x, baseline - 2.0 * size, x + room, baseline + size);
        self.canvas.clip(scaled(area, self.scale));
        self.canvas
            .text(&line, (size * self.scale) as f32, start, color);
        self.canvas.unclip();
    }

    fn centered(&mut self, text: &str, x: f64, y: f64, color: Color) {
        let size = (TEXT_SIZE * self.scale) as f32;
        let line = self.fonts.line(text, size);
        let left = x * self.scale - f64::from(line.width) / 2.0;
        let baseline = (y + TEXT_SIZE * 0.36) * self.scale;
        self.canvas.text(&line, size, (left, baseline), color);
    }
}
