//! The ring around what the keys go to in the browser's own interface.

use vello_cpu::kurbo::Rect;
use winit::window::Theme;

use crate::strip::{self, Strip};

/// In pixels of a screen without scaling, as the next one.
const WIDTH: f64 = 2.0;
/// Between the ring and what it is around, so that it also shows on what has its colour.
const GAP: f64 = 1.0;

/// Draws it around a place on the window. All are in pixels of the screen.
pub fn draw(strip: &Strip, place: Rect, theme: Theme, scale: f64, window: (f64, f64)) {
    let colors = strip::colors(theme);
    let (ring, gap) = lines(place, scale, window);
    for (lines, color) in [(gap, colors.front), (ring, colors.accent)] {
        for line in lines {
            let part = [line.x0, line.y0, line.width(), line.height()].map(|length| length as i32);
            strip.fill_window(part.into(), color);
        }
    }
}

/// The four sides of the ring, and those of the gap in it. At the edge of the window it goes inside
/// of the place.
fn lines(place: Rect, scale: f64, window: (f64, f64)) -> ([Rect; 4], [Rect; 4]) {
    let (width, gap) = ((WIDTH * scale).round().max(2.0), (GAP * scale).round().max(1.0));
    let whole = place.inset(width + gap).intersect(Rect::new(0.0, 0.0, window.0, window.1));
    let whole = Rect::new(whole.x0.round(), whole.y0.round(), whole.x1.round(), whole.y1.round());
    // Without its corners, which makes it look a little round.
    let sides = |of: Rect, width: f64, corner: f64| {
        [
            Rect::new(of.x0 + corner, of.y0, of.x1 - corner, of.y0 + width),
            Rect::new(of.x0 + corner, of.y1 - width, of.x1 - corner, of.y1),
            Rect::new(of.x0, of.y0 + corner, of.x0 + width, of.y1 - corner),
            Rect::new(of.x1 - width, of.y0 + corner, of.x1, of.y1 - corner),
        ]
        .map(|side| if side.x1 > side.x0 && side.y1 > side.y0 { side } else { Rect::ZERO })
    };
    (sides(whole, width, gap), sides(whole.inset(-width), gap, 0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn around_a_place() {
        let (ring, gap) = lines(Rect::new(10.0, 10.0, 30.0, 20.0), 1.0, (100.0, 100.0));
        assert_eq!(ring[0], Rect::new(8.0, 7.0, 32.0, 9.0));
        assert_eq!(ring[2], Rect::new(7.0, 8.0, 9.0, 22.0));
        assert_eq!(gap[3], Rect::new(30.0, 9.0, 31.0, 21.0));
        // It stays on the window, and is at least two pixels wide everywhere.
        for place in [Rect::new(0.0, 0.0, 100.0, 20.0), Rect::new(90.0, 90.0, 100.0, 100.0)] {
            for scale in [0.8, 1.0, 1.5, 2.0] {
                for line in lines(place, scale, (100.0, 100.0)).0 {
                    assert!(line.x0 >= 0.0 && line.x1 <= 100.0 && line.y1 <= 100.0);
                    assert!(line.width().min(line.height()) >= 2.0, "{line:?}");
                }
            }
        }
        // A window without any room.
        assert_eq!(lines(Rect::ZERO, 1.0, (0.0, 0.0)).0, [Rect::ZERO; 4]);
    }
}
