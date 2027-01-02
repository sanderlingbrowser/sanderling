//! What a window or a list of the browser's own has in it, for the keyboard and for screen
//! readers. Whoever draws it says what is where, so that everything works the same everywhere: the
//! Tab key goes from one part to the next, and Enter does what a click on its place does.

use vello_cpu::kurbo::{Point, Rect, Vec2};
use winit::keyboard::NamedKey;

use crate::text_field::TextField;

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// Something to read.
    Text,
    Button,
    Check(bool),
    /// One of a few, of which one is on.
    Radio(bool),
    /// Opens a list to choose from.
    List,
    /// A text box, and what is selected in it: from where to where, with the cursor at the second.
    Field {
        selection: (usize, usize),
        is_secret: bool,
    },
    /// From 0 to 1.
    Slider(f64),
    /// From 0 to 1, if that is known.
    Progress(Option<f64>),
    /// A row of a list or a menu.
    Row(RowState),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RowState {
    /// Whether it is the one that Enter takes.
    pub is_chosen: bool,
    /// None if it cannot be on or off.
    pub is_checked: Option<bool>,
    /// Whether the menu that it opens is there. None if it opens none.
    pub is_open: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    /// Stays the same as long as the part is there.
    pub id: usize,
    pub kind: Kind,
    pub name: String,
    /// What a text box or a list says, or more about the part.
    pub value: String,
    /// On the window, in pixels of the screen.
    pub place: Rect,
    /// Where a click on it goes.
    pub point: Point,
    pub is_enabled: bool,
}

impl Part {
    /// The place is on the window that the part is on, before scaling. `corner` is where that is, in
    /// pixels of the screen.
    pub fn new(id: usize, kind: Kind, name: &str, place: Rect, corner: Point, scale: f64) -> Self {
        let place = place.scale_from_origin(scale) + corner.to_vec2();
        Self {
            id,
            kind,
            name: name.to_owned(),
            value: String::new(),
            place,
            point: place.center(),
            is_enabled: true,
        }
    }

    pub fn field(id: usize, name: &str, field: &TextField, place: Rect, corner: Point, scale: f64) -> Self {
        let kind = Kind::Field {
            selection: field.selected_from_to(),
            is_secret: field.is_secret(),
        };
        Self::new(id, kind, name, place, corner, scale).with_value(&field.shown().text())
    }

    pub fn with_value(self, value: &str) -> Self {
        Self {
            value: value.to_owned(),
            ..self
        }
    }

    pub fn enabled(self, is_enabled: bool) -> Self {
        Self { is_enabled, ..self }
    }

    /// Has clicks go to the top left corner, for a part that has others on it.
    pub fn with_others_on_it(self) -> Self {
        Self {
            point: self.place.origin() + Vec2::new(4.0, 4.0),
            ..self
        }
    }

    /// Whether the Tab key stops at it.
    pub fn is_stop(&self) -> bool {
        let is_stop = !matches!(self.kind, Kind::Text | Kind::Progress(_) | Kind::Row(_));
        self.is_enabled && is_stop
    }

    pub fn is_button(&self) -> bool {
        self.kind == Kind::Button
    }

    pub fn is_field(&self) -> bool {
        matches!(self.kind, Kind::Field { .. })
    }
}

/// The one after or before another one in a row. None at the end, or the first or the last if there
/// is no other one yet.
pub fn next<T: Copy + PartialEq>(all: &[T], now: Option<T>, forward: bool) -> Option<T> {
    let place = now.and_then(|now| all.iter().position(|other| *other == now));
    match (place, forward) {
        (Some(place), true) => all.get(place + 1).copied(),
        (Some(place), false) => all.get(place.checked_sub(1)?).copied(),
        (None, true) => all.first().copied(),
        (None, false) => all.last().copied(),
    }
}

/// The closest one in the direction of an arrow key, for what is in rows and columns.
pub fn towards(all: &[(usize, Rect)], now: usize, arrow: NamedKey) -> Option<usize> {
    let from = all.iter().find(|(id, _)| *id == now)?.1.center();
    let away = |place: &Rect| {
        let to = place.center() - from;
        // How far ahead it is, and how far beside.
        let (ahead, beside) = match arrow {
            NamedKey::ArrowLeft => (-to.x, to.y),
            NamedKey::ArrowRight => (to.x, to.y),
            NamedKey::ArrowUp => (-to.y, to.x),
            _ => (to.y, to.x),
        };
        (ahead > 1.0).then(|| ahead + 3.0 * beside.abs())
    };
    let found = all.iter().filter_map(|(id, place)| Some((*id, away(place)?)));
    found.min_by(|one, other| one.1.total_cmp(&other.1)).map(|(id, _)| id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_after_the_other() {
        let all = [3, 5, 9];
        assert_eq!(next(&all, None, true), Some(3));
        assert_eq!(next(&all, None, false), Some(9));
        assert_eq!(next(&all, Some(3), true), Some(5));
        assert_eq!(next(&all, Some(3), false), None);
        assert_eq!(next(&all, Some(9), true), None);
        // One that has gone.
        assert_eq!(next(&all, Some(4), true), Some(3));
        assert_eq!(next::<usize>(&[], None, true), None);
    }

    #[test]
    fn arrows_in_a_grid() {
        // Three in the first row, and two wider ones below.
        let place = |x: f64, y: f64, width: f64| Rect::new(x, y, x + width, y + 50.0);
        let all = [
            (0, place(0.0, 0.0, 90.0)),
            (1, place(100.0, 0.0, 90.0)),
            (2, place(200.0, 0.0, 90.0)),
            (3, place(0.0, 60.0, 140.0)),
            (4, place(150.0, 60.0, 140.0)),
        ];
        assert_eq!(towards(&all, 0, NamedKey::ArrowRight), Some(1));
        assert_eq!(towards(&all, 0, NamedKey::ArrowDown), Some(3));
        assert_eq!(towards(&all, 2, NamedKey::ArrowDown), Some(4));
        assert_eq!(towards(&all, 4, NamedKey::ArrowUp), Some(2));
        assert_eq!(towards(&all, 4, NamedKey::ArrowLeft), Some(3));
        assert_eq!(towards(&all, 0, NamedKey::ArrowLeft), None);
        assert_eq!(towards(&all, 0, NamedKey::ArrowUp), None);
    }

    #[test]
    fn stops() {
        let part = |kind| Part::new(0, kind, "", Rect::new(1.0, 2.0, 3.0, 4.0), Point::new(10.0, 10.0), 2.0);
        assert_eq!(part(Kind::Button).place, Rect::new(12.0, 14.0, 16.0, 18.0));
        assert!(part(Kind::Button).is_stop());
        assert!(!part(Kind::Button).enabled(false).is_stop());
        assert!(!part(Kind::Text).is_stop());
    }
}
