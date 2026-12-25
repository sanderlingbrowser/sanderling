//! What an empty tab of a private window says.

use std::rc::Rc;

use servo::WindowRenderingContext;
use vello_cpu::kurbo::Rect;
use winit::window::Theme;

use crate::canvas::Canvas;
use crate::overlay::Room;
use crate::strip;
use crate::text::Fonts;

const HEADING: &str = "Private window";
const LINES: [&str; 4] = [
    "Sanderling forgets the history, cookies and site data of private windows",
    "when you close the last one. Extensions are off here.",
    "Files you download and bookmarks you add stay.",
    "Sites, your employer or school and your provider can still see your visits.",
];
const HEADING_SIZE: f64 = 24.0;
const TEXT_SIZE: f64 = 14.0;
const LINE_HEIGHT: f64 = 24.0;
const HEIGHT: f64 = 160.0;

pub struct PrivateNote {
    canvas: Canvas,
    /// What it was drawn for: the width and the scale.
    drawn: Option<(f64, f64)>,
}

impl PrivateNote {
    pub fn new(window: Rc<WindowRenderingContext>) -> Self {
        Self {
            canvas: Canvas::new(window),
            drawn: None,
        }
    }

    pub fn draw(&mut self, fonts: &mut Fonts, theme: Theme, room: Room) {
        let scale = room.scale;
        let width = room.width - room.left;
        if self.drawn != Some((width, scale)) {
            self.drawn = Some((width, scale));
            let colors = strip::colors(theme);
            let canvas = &mut self.canvas;
            let height = (HEIGHT * scale).round();
            canvas.begin(width as u32, height as u32);
            canvas.fill(&Rect::new(0.0, 0.0, width, height), colors.front);
            let heading = [(HEADING, HEADING_SIZE, HEADING_SIZE, colors.text)];
            let lines = LINES.iter().enumerate().map(|(index, line)| {
                let baseline = HEADING_SIZE + 38.0 + index as f64 * LINE_HEIGHT;
                (*line, TEXT_SIZE, baseline, colors.faint)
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
        self.canvas.show(room.left as i32, top.round() as i32);
    }
}
