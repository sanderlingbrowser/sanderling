//! The window for importing from another browser: first what to import, then the steps for the
//! sign-ins, and in the end what has come over.

use std::rc::Rc;

use servo::{DevicePoint, WindowRenderingContext};
use vello_cpu::kurbo::Rect;
use winit::window::Theme;

use crate::canvas::Canvas;
use crate::import::{self, Found, Source, sign_ins::Handover};
use crate::overlay::{Room, centered, wrap};
use crate::parts::{Kind, Part};
use crate::strip::{self, draw_lines, rounded};
use crate::text::{Fonts, Line};

const WIDTH: f64 = 460.0;
const PADDING: f64 = 20.0;
const ROW: f64 = 28.0;
const LINE: f64 = 19.0;
const GAP: f64 = 10.0;
const BOX: f64 = 16.0;
const BUTTON: f64 = 30.0;
const TITLE_SIZE: f64 = 16.0;
/// More profiles than this do not fit.
const MOST_SOURCES: usize = 6;
const LONGEST_NAME: usize = 40;

const CHECK: &[&[(f64, f64)]] = &[&[(-3.5, 0.0), (-1.0, 2.7), (3.8, -2.7)]];

/// What the user wants to bring over.
#[derive(Clone, Copy)]
pub struct Wanted {
    pub bookmarks: bool,
    pub settings: bool,
    pub history: bool,
    pub sign_ins: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Target {
    Source(usize),
    Bookmarks,
    Settings,
    History,
    SignIns,
    /// Its place among the buttons.
    Button(usize),
}

impl Target {
    /// Its number for the keyboard.
    fn id(self) -> usize {
        match self {
            Self::Bookmarks => 0,
            Self::Settings => 1,
            Self::History => 2,
            Self::SignIns => 3,
            Self::Button(index) => 10 + index,
            Self::Source(index) => 20 + index,
        }
    }
}

/// What a click asks for.
#[derive(Clone, Copy, PartialEq)]
pub enum Wish {
    Nothing,
    Close,
    Import,
    OpenBrowser,
    CopyFolder,
}

enum Stage {
    Choose,
    /// The other browser is to hand over its cookies.
    SignIns(Handover),
    Done,
}

/// A piece of the picture, with its place in pixels of a screen without scaling.
enum Piece {
    Text {
        line: Line,
        size: f64,
        is_faint: bool,
        /// Where its baseline starts.
        start: (f64, f64),
    },
    Choice {
        target: Target,
        is_on: bool,
        is_round: bool,
        place: Rect,
    },
    Button {
        index: usize,
        wish: Wish,
        label: Line,
        place: Rect,
    },
}

pub struct ImportDialog {
    canvas: Canvas,
    sources: Vec<Source>,
    chosen: usize,
    found: Found,
    wanted: Wanted,
    stage: Stage,
    /// What has come over, or has not.
    results: Vec<String>,
    pieces: Vec<Piece>,
    room: Room,
    /// On the window, in pixels of the screen.
    place: Rect,
    hovered: Option<Target>,
    is_drawn: bool,
}

impl ImportDialog {
    pub fn open(window: Rc<WindowRenderingContext>, fonts: &mut Fonts, room: Room) -> Self {
        let mut sources = import::find();
        sources.truncate(MOST_SOURCES);
        let found = sources.first().map(import::read).unwrap_or_default();
        let (stage, results) = if sources.is_empty() {
            let result = "There is no Brave or Chrome on this computer to import from.";
            (Stage::Done, vec![result.to_owned()])
        } else {
            (Stage::Choose, Vec::new())
        };
        let mut dialog = Self {
            canvas: Canvas::new(window),
            sources,
            chosen: 0,
            found,
            wanted: Wanted {
                bookmarks: true,
                settings: true,
                history: true,
                // Those need more care, so they are for the user to choose.
                sign_ins: false,
            },
            stage,
            results,
            pieces: Vec::new(),
            room,
            place: Rect::ZERO,
            hovered: None,
            is_drawn: false,
        };
        dialog.arrange(fonts, room);
        dialog
    }

    /// Only for a dialog that has not finished, as there can be none otherwise.
    pub fn source(&self) -> &Source {
        &self.sources[self.chosen]
    }

    pub fn wanted(&self) -> Wanted {
        self.wanted
    }

    pub fn take_found(&mut self) -> Found {
        std::mem::take(&mut self.found)
    }

    pub fn handover(&self) -> Option<&Handover> {
        match &self.stage {
            Stage::SignIns(handover) => Some(handover),
            _ => None,
        }
    }

    pub fn wait_for_sign_ins(&mut self, handover: Handover, fonts: &mut Fonts) {
        self.stage = Stage::SignIns(handover);
        self.arrange(fonts, self.room);
    }

    /// Ends the wait for sign-ins too, if there is one.
    pub fn finish(&mut self, fonts: &mut Fonts) {
        self.stage = Stage::Done;
        self.arrange(fonts, self.room);
    }

    /// Shows a result that has come after the others.
    pub fn arrange_results(&mut self, fonts: &mut Fonts) {
        if matches!(self.stage, Stage::Done) {
            self.arrange(fonts, self.room);
        }
    }

    pub fn add_result(&mut self, result: String) {
        self.results.push(result);
    }

    /// Decides what is where. Call this when the window has another size.
    pub fn arrange(&mut self, fonts: &mut Fonts, room: Room) {
        self.room = room;
        let mut layout = Layout {
            fonts,
            scale: room.scale,
            width: WIDTH.min(room.width / room.scale),
            y: PADDING,
            pieces: Vec::new(),
        };
        match &self.stage {
            Stage::Choose => self.arrange_choices(&mut layout),
            Stage::SignIns(handover) => self.arrange_steps(&mut layout, handover),
            Stage::Done => {
                layout.title("Import");
                for result in &self.results {
                    layout.text(result, false);
                    layout.y += GAP / 2.0;
                }
                layout.buttons(&[("Done", Wish::Close)]);
            }
        }
        let (width, height) = (layout.width, layout.y);
        self.pieces = layout.pieces;
        let side = |length: f64| (length * room.scale).round();
        self.place = centered(side(width), side(height), room);
        self.hovered = None;
        self.is_drawn = false;
    }

    fn arrange_choices(&self, layout: &mut Layout) {
        let browser = self.source().browser.name;
        layout.title(&format!("Import from {browser}"));
        if self.sources.len() > 1 {
            for (index, source) in self.sources.iter().enumerate() {
                let name: String = source.name.chars().take(LONGEST_NAME).collect();
                let label = format!("{}: {name}", source.browser.name);
                let is_chosen = index == self.chosen;
                layout.choice(Target::Source(index), &label, is_chosen, true);
            }
            layout.y += GAP;
        }
        let bookmarks = match self.found.bookmarks.count {
            0 => "Bookmarks (none found)".to_owned(),
            count => format!("Bookmarks ({count})"),
        };
        layout.choice(Target::Bookmarks, &bookmarks, self.wanted.bookmarks, false);
        layout.choice(
            Target::Settings,
            "Settings (search engine, start pages, downloads, zoom)",
            self.wanted.settings,
            false,
        );
        layout.choice(
            Target::History,
            "History, to find pages again from the address bar",
            self.wanted.history,
            false,
        );
        layout.choice(
            Target::SignIns,
            "Stay signed in to sites",
            self.wanted.sign_ins,
            false,
        );
        if self.wanted.sign_ins {
            layout.text(
                &format!(
                    "This takes a few clicks in {browser}. This is a preview, so a harmful page \
                     that breaks out of it could use your sign-ins. Google and YouTube need a \
                     new sign-in, as they tie it to the browser."
                ),
                true,
            );
        }
        layout.buttons(&[("Import", Wish::Import), ("Not now", Wish::Close)]);
    }

    fn arrange_steps(&self, layout: &mut Layout, handover: &Handover) {
        let browser = self.source().browser;
        let name = browser.name;
        layout.title(&format!("Stay signed in: three steps in {name}"));
        layout.text(
            &format!(
                "Only {name} can read its sign-ins. A small extension hands them to Sanderling \
                 on this computer, and then removes itself."
            ),
            true,
        );
        layout.y += GAP;
        for step in [
            format!(
                "1. Open {name} and go to {}. The first button opens it and copies that address.",
                browser.extensions
            ),
            "2. Switch on “Developer mode” there.".to_owned(),
            "3. Click “Load unpacked” and choose the folder below. The second button copies it."
                .to_owned(),
        ] {
            layout.text(&step, false);
            layout.y += GAP / 2.0;
        }
        layout.text(&handover.folder.display().to_string(), true);
        layout.y += GAP;
        layout.text(&format!("Waiting for {name}…"), false);
        layout.buttons(&[
            (&format!("Open {name}"), Wish::OpenBrowser),
            ("Copy folder", Wish::CopyFolder),
            ("Cancel", Wish::Close),
        ]);
    }

    pub fn area(&self) -> Rect {
        self.place
    }

    /// The buttons start at 10, the browsers to choose from at 20, and the texts at 100.
    pub fn parts(&self) -> Vec<Part> {
        let (corner, scale) = (self.place.origin(), self.room.scale);
        let mut parts: Vec<Part> = Vec::new();
        // What can be chosen has its name after it.
        let mut is_name = false;
        for (index, piece) in self.pieces.iter().enumerate() {
            match piece {
                Piece::Text { line, .. } if is_name => {
                    is_name = false;
                    if let Some(part) = parts.last_mut() {
                        part.name = line.text.clone();
                    }
                }
                Piece::Text { line, start, .. } => {
                    let place = Rect::new(start.0, start.1 - LINE * 0.7, WIDTH - PADDING, start.1 + LINE * 0.3);
                    parts.push(Part::new(100 + index, Kind::Text, &line.text, place, corner, scale));
                }
                Piece::Choice { target, is_on, is_round, place } => {
                    is_name = true;
                    let kind = if *is_round { Kind::Radio(*is_on) } else { Kind::Check(*is_on) };
                    parts.push(Part::new(target.id(), kind, "", *place, corner, scale));
                }
                Piece::Button { index, label, place, .. } => {
                    let id = Target::Button(*index).id();
                    parts.push(Part::new(id, Kind::Button, &label.text, *place, corner, scale));
                }
            }
        }
        parts
    }

    fn at(&self, point: DevicePoint) -> Option<Target> {
        let inside = (
            (f64::from(point.x) - self.place.x0) / self.room.scale,
            (f64::from(point.y) - self.place.y0) / self.room.scale,
        );
        self.pieces.iter().find_map(|piece| match piece {
            Piece::Choice { target, place, .. } => place.contains(inside).then_some(*target),
            Piece::Button { index, place, .. } => {
                place.contains(inside).then_some(Target::Button(*index))
            }
            Piece::Text { .. } => None,
        })
    }

    /// Returns whether it looks different now.
    pub fn mouse_moved(&mut self, point: DevicePoint) -> bool {
        let hovered = self.at(point);
        let is_changed = hovered != self.hovered;
        self.hovered = hovered;
        self.is_drawn &= !is_changed;
        is_changed
    }

    pub fn click(&mut self, point: DevicePoint, fonts: &mut Fonts) -> Wish {
        let Some(target) = self.at(point) else {
            return Wish::Nothing;
        };
        match target {
            Target::Source(index) if index != self.chosen => {
                self.chosen = index;
                self.found = import::read(self.source());
            }
            Target::Source(_) => {}
            Target::Bookmarks => self.wanted.bookmarks ^= true,
            Target::Settings => self.wanted.settings ^= true,
            Target::History => self.wanted.history ^= true,
            Target::SignIns => self.wanted.sign_ins ^= true,
            Target::Button(index) => return self.wish(index),
        }
        self.arrange(fonts, self.room);
        self.mouse_moved(point);
        Wish::Nothing
    }

    /// What the button that Enter presses asks for.
    pub fn accept(&self) -> Wish {
        self.wish(0)
    }

    fn wish(&self, button: usize) -> Wish {
        let wish = self.pieces.iter().find_map(|piece| match piece {
            Piece::Button { index, wish, .. } if *index == button => Some(*wish),
            _ => None,
        });
        wish.unwrap_or(Wish::Nothing)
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
        let scale = self.room.scale;
        let canvas = &mut self.canvas;
        canvas.begin(self.place.width() as u32, self.place.height() as u32);
        let whole = Rect::new(0.0, 0.0, self.place.width(), self.place.height());
        canvas.fill(&whole, colors.faint);
        canvas.fill(&whole.inset(-scale.round().max(1.0)), colors.front);
        for piece in &self.pieces {
            match piece {
                Piece::Text {
                    line,
                    size,
                    is_faint,
                    start,
                } => {
                    let color = if *is_faint { colors.faint } else { colors.text };
                    let start = (start.0 * scale, start.1 * scale);
                    canvas.text(line, (size * scale) as f32, start, color);
                }
                Piece::Choice {
                    target,
                    is_on,
                    is_round,
                    place,
                } => {
                    if self.hovered == Some(*target) {
                        canvas.fill(&rounded(*place, 6.0, scale), colors.hover);
                    }
                    let center = (place.x0 + 6.0 + BOX / 2.0, place.center().y);
                    let mark = Rect::from_center_size(center, (BOX, BOX));
                    let radius = if *is_round { BOX / 2.0 } else { 4.0 };
                    let back = if *is_on { colors.accent } else { colors.faint };
                    canvas.fill(&rounded(mark, radius, scale), back);
                    if !is_on {
                        let inner = rounded(mark.inset(-1.5), radius - 1.5, scale);
                        canvas.fill(&inner, colors.front);
                    } else if *is_round {
                        let dot = Rect::from_center_size(center, (6.0, 6.0));
                        canvas.fill(&rounded(dot, 3.0, scale), colors.front);
                    } else {
                        draw_lines(canvas, mark.center(), CHECK, scale, colors.front);
                    }
                }
                Piece::Button {
                    index,
                    label,
                    place,
                    ..
                } => {
                    let (back, text) = match index {
                        0 => (colors.accent, colors.front),
                        _ => (colors.field, colors.text),
                    };
                    canvas.fill(&rounded(*place, 6.0, scale), back);
                    if self.hovered == Some(Target::Button(*index)) {
                        canvas.fill(&rounded(*place, 6.0, scale), colors.hover);
                    }
                    let x = place.center().x * scale - f64::from(label.width) / 2.0;
                    let y = (place.center().y + strip::TEXT_SIZE * 0.36) * scale;
                    canvas.text(label, (strip::TEXT_SIZE * scale) as f32, (x, y), text);
                }
            }
        }
        canvas.finish();
    }
}

/// Puts pieces under each other.
struct Layout<'a> {
    fonts: &'a mut Fonts,
    scale: f64,
    width: f64,
    y: f64,
    pieces: Vec<Piece>,
}

impl Layout<'_> {
    fn title(&mut self, text: &str) {
        self.line(text, TITLE_SIZE, false);
        self.y += GAP;
    }

    fn text(&mut self, text: &str, is_faint: bool) {
        let size = (strip::TEXT_SIZE * self.scale) as f32;
        let room = ((self.width - 2.0 * PADDING) * self.scale) as f32;
        for line in wrap(text, |line| self.fonts.line(line, size).width <= room) {
            self.line(&line, strip::TEXT_SIZE, is_faint);
        }
    }

    fn line(&mut self, text: &str, size: f64, is_faint: bool) {
        let line = self.fonts.line(text, (size * self.scale) as f32);
        self.pieces.push(Piece::Text {
            line,
            size,
            is_faint,
            start: (PADDING, self.y + LINE * 0.7),
        });
        self.y += LINE;
    }

    fn choice(&mut self, target: Target, label: &str, is_on: bool, is_round: bool) {
        let place = Rect::new(
            PADDING - 6.0,
            self.y,
            self.width - PADDING + 6.0,
            self.y + ROW,
        );
        self.pieces.push(Piece::Choice {
            target,
            is_on,
            is_round,
            place,
        });
        let size = strip::TEXT_SIZE;
        self.pieces.push(Piece::Text {
            line: self.fonts.line(label, (size * self.scale) as f32),
            size,
            is_faint: false,
            start: (PADDING + BOX + 8.0, place.center().y + size * 0.36),
        });
        self.y += ROW;
    }

    /// The first is the main one, furthest to the right.
    fn buttons(&mut self, buttons: &[(&str, Wish)]) {
        self.y += PADDING;
        let mut right = self.width - PADDING;
        for (index, (label, wish)) in buttons.iter().enumerate() {
            let label = self
                .fonts
                .line(label, (strip::TEXT_SIZE * self.scale) as f32);
            let width = (f64::from(label.width) / self.scale + 28.0).max(84.0);
            self.pieces.push(Piece::Button {
                index,
                wish: *wish,
                label,
                place: Rect::new(right - width, self.y, right, self.y + BUTTON),
            });
            right -= width + 8.0;
        }
        self.y += BUTTON + PADDING;
    }
}
