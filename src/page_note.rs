//! What a tab without a page says: an empty one of a private window, and any while the sandbox does
//! not work.

use std::rc::Rc;

use servo::WindowRenderingContext;
use vello_cpu::kurbo::Rect;
use winit::window::Theme;

use crate::canvas::Canvas;
use crate::overlay::Room;
use crate::strip;
use crate::text::Fonts;

pub const PRIVATE: &str = "Private window";
pub const PRIVATE_LINES: [&str; 4] = [
    "Sanderling forgets the history, cookies and site data of private windows",
    "when you close the last one. Extensions are off here.",
    "Files you download and bookmarks you add stay.",
    "Sites, your employer or school and your provider can still see your visits.",
];
const HEADING_SIZE: f64 = 24.0;
const TEXT_SIZE: f64 = 14.0;
const LINE_HEIGHT: f64 = 24.0;
const HEIGHT: f64 = 160.0;

pub struct PageNote {
    heading: &'static str,
    lines: [String; 4],
    canvas: Canvas,
    /// What it was drawn for: the width, the scale and the colours.
    drawn: Option<(f64, f64, Theme)>,
    /// Where it is on the window, in pixels of the screen.
    place: Rect,
}

impl PageNote {
    pub fn new(
        window: Rc<WindowRenderingContext>,
        heading: &'static str,
        lines: [String; 4],
    ) -> Self {
        Self {
            heading,
            lines,
            canvas: Canvas::new(window),
            drawn: None,
            place: Rect::ZERO,
        }
    }

    pub fn area(&self) -> Rect {
        self.place
    }

    pub fn heading(&self) -> &'static str {
        self.heading
    }

    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    pub fn draw(&mut self, fonts: &mut Fonts, theme: Theme, room: Room) {
        let scale = room.scale;
        let width = room.width - room.left;
        if self.drawn != Some((width, scale, theme)) {
            self.drawn = Some((width, scale, theme));
            let colors = strip::colors(theme);
            let canvas = &mut self.canvas;
            let height = (HEIGHT * scale).round();
            canvas.begin(width as u32, height as u32);
            canvas.fill(&Rect::new(0.0, 0.0, width, height), colors.front);
            let heading = [(self.heading, HEADING_SIZE, HEADING_SIZE, colors.text)];
            let lines = self.lines.iter().enumerate().map(|(index, line)| {
                let baseline = HEADING_SIZE + 38.0 + index as f64 * LINE_HEIGHT;
                (line.as_str(), TEXT_SIZE, baseline, colors.faint)
            });
            for (text, size, baseline, color) in heading.into_iter().chain(lines) {
                let size = (size * scale) as f32;
                let line = fonts.line(text, size);
                let left = ((width - f64::from(line.width)) / 2.0).max(8.0 * scale);
                canvas.text(&line, size, (left, baseline * scale), color);
            }
            canvas.finish();
        }
        let free = room.height - room.top - HEIGHT * scale;
        let top = room.top + (free / 3.0).max(0.0);
        self.place = Rect::new(room.left, top, room.width, top + HEIGHT * scale);
        self.canvas.show(room.left as i32, top.round() as i32);
    }
}
