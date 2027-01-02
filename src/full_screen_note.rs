//! Says for a few seconds that a page fills the screen, and how to leave. Without that, a page
//! could draw a whole computer with a sign-in on it, and nobody would notice.

use std::rc::Rc;
use std::time::Duration;

use servo::WindowRenderingContext;
use vello_cpu::kurbo::Rect;
use winit::window::Theme;

use crate::canvas::Canvas;
use crate::overlay::Room;
use crate::strip;
use crate::text::Fonts;

/// How long it stays.
pub const SHOWN_FOR: Duration = Duration::from_secs(5);

const TEXT_SIZE: f64 = 16.0;
const HEIGHT: f64 = 52.0;
const PADDING: f64 = 22.0;
const MARGIN: f64 = 28.0;
/// Hosts can be long. What matters is at their end.
const LONGEST_SITE: usize = 48;

pub struct FullScreenNote {
    canvas: Canvas,
    /// The site and the scale that it was drawn for.
    drawn: Option<(String, f64)>,
    width: f64,
}

impl FullScreenNote {
    pub fn new(window: Rc<WindowRenderingContext>) -> Self {
        Self {
            canvas: Canvas::new(window),
            drawn: None,
            width: 0.0,
        }
    }

    pub fn draw(&mut self, site: &str, fonts: &mut Fonts, theme: Theme, room: Room) {
        let scale = room.scale;
        let is_drawn = (self.drawn.as_ref())
            .is_some_and(|(drawn, drawn_scale)| drawn == site && *drawn_scale == scale);
        if !is_drawn {
            self.drawn = Some((site.to_owned(), scale));
            let size = (TEXT_SIZE * scale) as f32;
            let line = fonts.line(&text(site), size);
            self.width = (f64::from(line.width) + 2.0 * PADDING * scale).round();
            let height = (HEIGHT * scale).round();
            let colors = strip::colors(theme);
            let canvas = &mut self.canvas;
            canvas.begin(self.width as u32, height as u32);
            let whole = Rect::new(0.0, 0.0, self.width, height);
            // A frame, because the page can have the same colour.
            canvas.fill(&whole, colors.accent);
            canvas.fill(&whole.inset(-(2.0 * scale).round()), colors.front);
            let baseline = (HEIGHT / 2.0 + TEXT_SIZE * 0.36) * scale;
            canvas.text(&line, size, (PADDING * scale, baseline), colors.text);
            canvas.finish();
        }
        let left = ((room.width - self.width) / 2.0).max(0.0);
        self.canvas
            .show(left.round() as i32, (MARGIN * scale).round() as i32);
    }
}

pub fn text(site: &str) -> String {
    let length = site.chars().count();
    let site = if length > LONGEST_SITE {
        let end: String = site.chars().skip(length - LONGEST_SITE).collect();
        format!("…{end}")
    } else if site.is_empty() {
        "This page".into()
    } else {
        site.into()
    };
    format!("{site} fills the screen. Press Esc to leave.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_end_of_a_long_site_stays() {
        assert_eq!(
            text("a.test"),
            "a.test fills the screen. Press Esc to leave."
        );
        let long = text(&format!("bank.com.{}.evil.test", "a".repeat(200)));
        assert!(long.starts_with('…') && long.contains("aa.evil.test fills"));
        assert!(text("").starts_with("This page fills"));
    }
}
