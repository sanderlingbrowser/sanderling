//! The colours that a double click gives to a tab, one after the other.

use serde::{Deserialize, Serialize};
use vello_cpu::peniko::Color;

pub const COUNT: usize = 10;

/// By its place in [`LIGHT`] and [`DARK`]. This number is on the disk, so new colours go to the end.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(transparent)]
pub struct TabColor(u8);

impl TabColor {
    /// What the next double click makes of a tab. After the last colour it has none again.
    pub fn after(color: Option<Self>) -> Option<Self> {
        let next = color.map_or(0, |color| color.0.saturating_add(1));
        Self(next).known()
    }

    /// None for one that a newer version may have saved.
    pub fn known(self) -> Option<Self> {
        (usize::from(self.0) < COUNT).then_some(self)
    }

    /// The one that is closest to a colour of Chrome's tab groups.
    pub fn named(name: &str) -> Option<Self> {
        Some(Self(match name {
            "red" => 0,
            "orange" => 1,
            "yellow" => 2,
            "green" => 3,
            "cyan" => 5,
            "blue" => 6,
            "purple" => 7,
            "pink" => 8,
            _ => return None,
        }))
    }

    pub fn of(self, palette: &[Color; COUNT]) -> Color {
        palette[usize::from(self.0) % COUNT]
    }
}

/// Red, orange, yellow, green, teal, sky blue, blue, purple, pink and brown, under dark text.
pub const LIGHT: [Color; COUNT] = [
    Color::from_rgb8(0xf5, 0x91, 0x8a),
    Color::from_rgb8(0xfb, 0xb1, 0x6b),
    Color::from_rgb8(0xf7, 0xd9, 0x5c),
    Color::from_rgb8(0x8f, 0xd1, 0x8b),
    Color::from_rgb8(0x6c, 0xcf, 0xbd),
    Color::from_rgb8(0x7f, 0xd0, 0xf0),
    Color::from_rgb8(0x8f, 0xb1, 0xf8),
    Color::from_rgb8(0xc0, 0x9c, 0xf5),
    Color::from_rgb8(0xf5, 0x99, 0xcb),
    Color::from_rgb8(0xcb, 0xab, 0x90),
];

/// The same, under light text.
pub const DARK: [Color; COUNT] = [
    Color::from_rgb8(0xa1, 0x31, 0x2d),
    Color::from_rgb8(0xa0, 0x4c, 0x10),
    Color::from_rgb8(0x7f, 0x65, 0x08),
    Color::from_rgb8(0x2c, 0x73, 0x37),
    Color::from_rgb8(0x0f, 0x70, 0x66),
    Color::from_rgb8(0x13, 0x69, 0x8c),
    Color::from_rgb8(0x2d, 0x57, 0xb5),
    Color::from_rgb8(0x6b, 0x40, 0xb0),
    Color::from_rgb8(0x9c, 0x2f, 0x72),
    Color::from_rgb8(0x75, 0x51, 0x3a),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn through_all_and_back() {
        let mut color = None;
        for number in 0..COUNT {
            color = TabColor::after(color);
            assert_eq!(color, Some(TabColor(number as u8)));
        }
        assert_eq!(TabColor::after(color), None);
        assert_eq!(TabColor(200).known(), None);
        for name in sanderling::extensions::GROUP_COLORS {
            assert_eq!(TabColor::named(name).is_none(), name == "grey", "{name}");
        }
        assert_eq!(TabColor::after(Some(TabColor(255))), None);
    }
}
