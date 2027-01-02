//! The small window for a bookmark's name, address and folder, or for a new folder.

use std::rc::Rc;

use servo::{DevicePoint, WindowRenderingContext};
use vello_cpu::kurbo::{Point, Rect};
use winit::window::Theme;

use crate::bookmarks::Place;
use crate::canvas::Canvas;
use crate::overlay::Room;
use crate::parts::{Kind, Part as Piece};
use crate::strip::{self, TEXT_SIZE, draw_field, draw_lines, field_position, rounded, scaled};
use crate::text::Fonts;
use crate::text_field::TextField;

const WIDTH: f64 = 340.0;
const PADDING: f64 = 16.0;
const HEADING: f64 = 40.0;
const ROW: f64 = 40.0;
const FIELD: f64 = 32.0;
const LABEL: f64 = 64.0;
const BUTTON: (f64, f64) = (84.0, 30.0);

#[derive(Clone)]
pub enum Purpose {
    Edit(Place),
    /// Goes in a folder, in front of what is at an index there.
    NewFolder(Place, usize),
}

/// What a click asks for.
pub enum Wish {
    Nothing,
    /// A menu with the folders, under a part of the window.
    Folders(Rect),
    /// The button on the left: `Remove`, or `Cancel` for a new folder.
    Remove,
    Done,
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Name,
    Address,
    Folder,
    Remove,
    Done,
}

pub struct Editor {
    pub purpose: Purpose,
    pub name: TextField,
    /// None for a folder.
    pub address: Option<TextField>,
    /// Where a bookmark is going to be, and what that is called.
    pub folder: Option<(Place, String)>,
    heading: &'static str,
    is_address_focused: bool,
    canvas: Canvas,
    /// On the window, in pixels of the screen.
    place: Rect,
    scale: f64,
    hovered: Option<Part>,
    is_drawn: bool,
}

impl Editor {
    /// `right` is where it ends, in pixels of the screen.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        window: Rc<WindowRenderingContext>,
        heading: &'static str,
        purpose: Purpose,
        name: &str,
        address: Option<&str>,
        folder: Option<(Place, String)>,
        right: f64,
        room: Room,
    ) -> Self {
        let field = |text: &str| {
            let mut field = TextField::default();
            field.set(text);
            field.select_all();
            field
        };
        let mut editor = Self {
            purpose,
            name: field(name),
            address: address.map(field),
            folder,
            heading,
            is_address_focused: false,
            canvas: Canvas::new(window),
            place: Rect::ZERO,
            scale: room.scale,
            hovered: None,
            is_drawn: false,
        };
        let (width, height) = (
            (WIDTH * room.scale).round(),
            (editor.height() * room.scale).round(),
        );
        let left = (right - width).min(room.width - width).max(0.0).round();
        editor.place = Rect::new(left, room.top, left + width, room.top + height);
        editor
    }

    fn rows(&self) -> impl Iterator<Item = (Part, &'static str)> {
        let address = self.address.is_some().then_some((Part::Address, "Address"));
        let folder = self.folder.is_some().then_some((Part::Folder, "Folder"));
        [(Part::Name, "Name")]
            .into_iter()
            .chain(address)
            .chain(folder)
    }

    fn height(&self) -> f64 {
        HEADING + self.rows().count() as f64 * ROW + BUTTON.1 + 1.5 * PADDING
    }

    /// Everything that can be clicked.
    fn parts(&self) -> Vec<(Part, Rect)> {
        let mut top = HEADING;
        let mut parts = Vec::new();
        for (part, _) in self.rows() {
            let left = PADDING + LABEL;
            parts.push((part, Rect::new(left, top, WIDTH - PADDING, top + FIELD)));
            top += ROW;
        }
        top += PADDING / 2.0;
        let right = WIDTH - PADDING;
        for part in [Part::Done, Part::Remove] {
            let right = if part == Part::Done {
                right
            } else {
                right - BUTTON.0 - 8.0
            };
            parts.push((
                part,
                Rect::new(right - BUTTON.0, top, right, top + BUTTON.1),
            ));
        }
        parts
    }

    /// The text box that typing goes to.
    pub fn field(&mut self) -> &mut TextField {
        self.is_drawn = false;
        match &mut self.address {
            Some(address) if self.is_address_focused => address,
            _ => &mut self.name,
        }
    }

    /// Which of the text boxes is typed in, by its number.
    pub fn focused(&self) -> usize {
        usize::from(self.is_address_focused && self.address.is_some())
    }

    /// Goes to one of the text boxes.
    pub fn focus(&mut self, field: usize) {
        self.is_address_focused = field == 1 && self.address.is_some();
        self.field().select_all();
    }

    /// The text boxes are 0 and 1.
    pub fn pieces(&self) -> Vec<Piece> {
        let (corner, scale) = (self.place.origin(), self.scale);
        let mut pieces = Vec::new();
        for (part, place) in self.parts() {
            let button = |id, name| Piece::new(id, Kind::Button, name, place, corner, scale);
            pieces.extend(match (part, &self.address, &self.folder) {
                (Part::Name, ..) => {
                    Some(Piece::field(0, "Name", &self.name, place, corner, scale))
                }
                (Part::Address, Some(address), _) => {
                    Some(Piece::field(1, "Address", address, place, corner, scale))
                }
                (Part::Folder, _, Some((_, name))) => {
                    let list = Piece::new(2, Kind::List, "Folder", place, corner, scale);
                    Some(list.with_value(name))
                }
                (Part::Done, ..) => Some(button(3, "Done")),
                (Part::Remove, ..) => Some(button(4, self.other_button())),
                _ => None,
            });
        }
        pieces
    }

    /// What the button on the left says.
    fn other_button(&self) -> &'static str {
        match self.purpose {
            Purpose::Edit(_) => "Remove",
            Purpose::NewFolder(..) => "Cancel",
        }
    }

    pub fn heading(&self) -> &'static str {
        self.heading
    }

    pub fn set_folder(&mut self, folder: Place, name: String) {
        self.folder = Some((folder, name));
        self.is_drawn = false;
    }

    pub fn area(&self) -> Rect {
        self.place
    }

    pub fn contains(&self, point: DevicePoint) -> bool {
        self.place
            .contains((f64::from(point.x), f64::from(point.y)))
    }

    fn at(&self, point: DevicePoint) -> Option<(Part, Rect, f64)> {
        let x = (f64::from(point.x) - self.place.x0) / self.scale;
        let y = (f64::from(point.y) - self.place.y0) / self.scale;
        let mut parts = self.parts().into_iter();
        let (part, place) = parts.find(|(_, place)| place.contains((x, y)))?;
        Some((part, place, x))
    }

    pub fn is_on_text(&self, point: DevicePoint) -> bool {
        matches!(self.at(point), Some((Part::Name | Part::Address, ..)))
    }

    /// Returns whether it looks different now.
    pub fn mouse_moved(&mut self, point: DevicePoint) -> bool {
        let hovered = self.at(point).map(|(part, ..)| part);
        let is_changed = hovered != self.hovered;
        self.hovered = hovered;
        self.is_drawn &= !is_changed;
        is_changed
    }

    pub fn click(&mut self, point: DevicePoint, fonts: &mut Fonts) -> Wish {
        let Some((part, place, x)) = self.at(point) else {
            return Wish::Nothing;
        };
        match part {
            Part::Name | Part::Address => {
                let is_address = part == Part::Address;
                let was_focused = self.is_address_focused == is_address;
                self.is_address_focused = is_address;
                let scale = self.scale;
                let field = self.field();
                let position = field_position(fonts, field, place, was_focused, scale, x);
                field.move_to(position, false);
                Wish::Nothing
            }
            Part::Folder => {
                let corner = self.place.origin().to_vec2();
                Wish::Folders(scaled(place, self.scale) + corner)
            }
            Part::Remove => Wish::Remove,
            Part::Done => Wish::Done,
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
            .show(self.place.x0 as i32, self.place.y0.round() as i32);
    }

    fn draw_picture(&mut self, fonts: &mut Fonts, theme: Theme) {
        let colors = strip::colors(theme);
        let scale = self.scale;
        let parts = self.parts();
        let labels: Vec<_> = self.rows().collect();
        let other_button = self.other_button();
        let canvas = &mut self.canvas;
        canvas.begin(self.place.width() as u32, self.place.height() as u32);
        let whole = Rect::new(0.0, 0.0, self.place.width(), self.place.height());
        canvas.fill(&whole, colors.faint);
        canvas.fill(&whole.inset(-scale.round().max(1.0)), colors.front);
        let size = (TEXT_SIZE * scale) as f32;
        let lower = TEXT_SIZE * 0.36;

        let heading = fonts.line(self.heading, size);
        let place = (PADDING * scale, (HEADING / 2.0 + lower) * scale);
        canvas.text(&heading, size, place, colors.text);
        for (part, place) in parts {
            let middle = place.center().y;
            if let Some((_, label)) = labels.iter().find(|(labelled, _)| *labelled == part) {
                let label = fonts.line(label, size);
                let start = (PADDING * scale, (middle + lower) * scale);
                canvas.text(&label, size, start, colors.faint);
            }
            let is_address = part == Part::Address;
            let field = if is_address {
                self.address.as_ref()
            } else {
                Some(&self.name)
            };
            match (part, field, &self.folder) {
                (Part::Name | Part::Address, Some(field), _) => {
                    let is_focused = self.is_address_focused == is_address;
                    draw_field(canvas, fonts, field, place, is_focused, scale, colors);
                }
                (Part::Folder, _, Some((_, name))) => {
                    canvas.fill(&rounded(place, 6.0, scale), colors.field);
                    let line = fonts.line(name, size);
                    let area = Rect::new(place.x0 + 8.0, place.y0, place.x1 - 26.0, place.y1);
                    canvas.clip(scaled(area, scale));
                    let start = (area.x0 * scale, (middle + lower) * scale);
                    canvas.text(&line, size, start, colors.text);
                    canvas.unclip();
                    let center = Point::new(place.x1 - 14.0, middle);
                    draw_lines(canvas, center, ARROW_DOWN, scale, colors.text);
                }
                (Part::Done | Part::Remove, ..) => {
                    let (label, back, text) = match part {
                        Part::Done => ("Done", colors.accent, colors.front),
                        _ => (other_button, colors.field, colors.text),
                    };
                    canvas.fill(&rounded(place, 6.0, scale), back);
                    let line = fonts.line(label, size);
                    let x = place.center().x * scale - f64::from(line.width) / 2.0;
                    canvas.text(&line, size, (x, (middle + lower) * scale), text);
                }
                _ => {}
            }
            if self.hovered == Some(part) && !matches!(part, Part::Name | Part::Address) {
                canvas.fill(&rounded(place, 6.0, scale), colors.hover);
            }
        }
        self.canvas.finish();
    }
}

const ARROW_DOWN: &[&[(f64, f64)]] = &[&[(-4.0, -2.0), (0.0, 2.0), (4.0, -2.0)]];
