//! The flat sanderling that dialogs draw.

use vello_cpu::kurbo::{Affine, BezPath, Circle};

use super::INK;
use crate::canvas::{Canvas, Color};

const FOAM: Color = Color::from_rgb8(0xff, 0xfd, 0xf8);
const BELLY: Color = Color::from_rgb8(0xd3, 0xe2, 0xdf);
const RUST: Color = Color::from_rgb8(0xc8, 0x55, 0x2b);
const WING: Color = Color::from_rgb8(0xa4, 0x40, 0x1d);

/// The bird of `brand/bird.svg`, 210 wide and 176 high before `place`.
pub fn draw_bird(canvas: &mut Canvas, place: Affine, scale: f64, step: usize) {
    const LEGS: [[&str; 2]; 3] = [
        [
            "M97 118L102 144L128 167L141 167",
            "M103 118L81 135L57 141L66 151",
        ],
        ["M84 122L64 140L38 141", "M110 124L130 140L121 166L133 168"],
        [
            "M97 118L80 143L92 167L105 167",
            "M103 118L103 143L87 153L98 160",
        ],
    ];
    const BODY: &str = "M14 90C42 73 72 56 104 52C113 32 131 22 149 24C166 26 175 38 173 53C176 92 154 127 112 128C74 129 38 114 14 90Z";
    const PARTS: [(&str, Color); 4] = [
        (
            "M0 87C28 89 44 92 62 94C96 99 122 87 140 66C156 52 172 47 200 41V140H0Z",
            FOAM,
        ),
        ("M0 90C60 122 140 122 180 62V140H0Z", BELLY),
        (
            "M0 0H200V46C176 52 160 56 146 70C128 92 96 104 62 99C44 97 28 94 0 92Z",
            RUST,
        ),
        (
            "M104 52C100 72 80 90 40 96L62 99C96 104 128 92 146 70C136 60 122 53 104 52Z",
            WING,
        ),
    ];
    const WING_TIP: &str = "M4 88C34 90 62 88 92 78C82 98 54 106 34 99Z";
    const BILL: &str = "M172 41L203 51.5Q188 54 173 52.5Z";

    for leg in LEGS[step] {
        canvas.stroke(&(place * outline(leg)), 6.0 * scale, INK);
    }
    canvas.clip_to(&(place * outline(BODY)));
    for (part, color) in PARTS {
        canvas.fill(&(place * outline(part)), color);
    }
    canvas.unclip();
    canvas.fill(&(place * outline(WING_TIP)), INK);
    canvas.fill(&(place * outline(BILL)), INK);
    canvas.fill(&(place * Circle::new((153.0, 42.0), 5.0)), INK);
    canvas.fill(&(place * Circle::new((154.8, 40.3), 1.6)), Color::WHITE);
}

/// A path that is part of the program.
fn outline(path: &str) -> BezPath {
    BezPath::from_svg(path).expect("a path that a test has read")
}
