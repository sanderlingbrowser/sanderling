//! Where everything is on the start page: the words at the bottom left, the sites at the bottom
//! right, and nothing in front of the scene above them. In a narrow window the sites go below.

use vello_cpu::kurbo::Rect;

/// A site: its icon, and the name below it, which may need a second line.
pub const TILE: (f64, f64) = (76.0, 84.0);
pub const SECOND_LINE: f64 = 17.0;
const TILE_GAP: f64 = 22.0;
const BETWEEN: f64 = 40.0;
/// Below the words and the sites, for the note.
const FOOT: f64 = 52.0;
const FIELD: (f64, f64) = (640.0, 62.0);
/// The button in the text box.
const IN_FIELD: f64 = 9.0;
pub const PILL_HEIGHT: f64 = 44.0;
/// A button that is only a word.
const WORD_HEIGHT: f64 = 32.0;
const WORD_GAP: f64 = 26.0;
/// One line of the to-do list, and the one of the main focus.
pub const ROW: f64 = 36.0;
const FOCUS_ROW: f64 = 48.0;
const LIST_WIDTH: f64 = 440.0;
/// The place for a click on what takes a line away.
const REMOVE: f64 = 32.0;
/// Fewer sites than this next to the words would look lost.
const LEAST_SITES: usize = 3;

/// From the left edge of the page, and from `top`.
#[derive(Default)]
pub struct Layout {
    pub height: f64,
    pub margin: f64,
    /// The baselines of the lines of text, the first of them the heading.
    pub lines: Vec<f64>,
    pub field: Option<Rect>,
    /// The lines of the to-do list, and what takes each of them away. The text box comes after the
    /// main focus.
    pub rows: Vec<(Rect, Rect)>,
    pub buttons: Vec<Rect>,
    /// Those that there is room for.
    pub sites: Vec<Rect>,
    /// The baseline of the line at the end.
    pub note: f64,
}

pub fn margin(width: f64) -> f64 {
    if width >= 900.0 { 56.0 } else { 20.0 }
}

pub fn heading_size(width: f64, height: f64) -> f64 {
    (width * 0.046).min(height * 0.085).clamp(30.0, 60.0)
}

/// How many lines of the to-do list there is room for, so that some of the scene stays.
pub fn most_rows(width: f64, height: f64) -> usize {
    // The sites may be below.
    let others = if width >= 900.0 { 272.0 } else { 382.0 };
    ((height * 0.85 - others) / ROW).clamp(2.0, 8.0) as usize
}

impl Layout {
    /// `lines` are their sizes and widths, and `buttons` their widths. The first button is in the text
    /// box if there is one, and otherwise before the others, as high as a button, if `has_main`.
    /// `rows` are those of the to-do list, which has a text box of its own, and whether the first is
    /// the main focus.
    pub fn new(width: f64, (sites, tile): (usize, f64), lines: &[(f64, f64)], rows: Option<(usize, bool)>, has_field: bool, has_main: bool, buttons: &[f64]) -> Self {
        let margin = margin(width);
        let room = width - 2.0 * margin;
        let mut top = 4.0;
        let baselines = lines
            .iter()
            .enumerate()
            .map(|(index, (size, _))| {
                let high = size * if index == 0 || *size > 24.0 { 1.06 } else { 1.5 };
                top += high;
                top - high * 0.24
            })
            .collect();
        let mut block = lines.iter().map(|(_, wide)| *wide).fold(0.0, f64::max);
        let mut places = Vec::new();
        let mut rest = buttons;
        let field = has_field.then(|| {
            // In a smaller window it leaves room for some sites next to it.
            let wide = if width >= 900.0 { FIELD.0.min(room * 0.58) } else { FIELD.0.min(room) };
            let field = Rect::new(margin, top + 20.0, margin + wide, top + 20.0 + FIELD.1);
            top = field.y1;
            block = block.max(field.width());
            if let [first, others @ ..] = buttons {
                let right = field.x1 - IN_FIELD;
                places.push(Rect::new(right - first, field.y0 + IN_FIELD, right, field.y1 - IN_FIELD));
                rest = others;
            }
            field
        });
        let mut list = Vec::new();
        let entry = rows.map(|(count, has_focus)| {
            let wide = LIST_WIDTH.min(room);
            top += 8.0;
            let mut line = |high: f64| {
                top += high;
                Rect::new(margin, top - high, margin + wide, top)
            };
            let split = |row: Rect| (Rect { x1: row.x1 - REMOVE, ..row }, Rect { x0: row.x1 - REMOVE, ..row });
            let first = usize::from(has_focus).min(count);
            list.extend((0..first).map(|_| split(line(FOCUS_ROW))));
            let entry = line(ROW);
            line(6.0);
            list.extend((first..count).map(|_| split(line(ROW))));
            block = block.max(wide);
            entry
        });
        let field = field.or(entry);
        if !rest.is_empty() {
            let is_main = has_main && !has_field;
            let high = if is_main { PILL_HEIGHT } else { WORD_HEIGHT };
            top += if lines.is_empty() { 0.0 } else { 16.0 };
            let (mut middle, mut left) = (top + high / 2.0, margin);
            for (index, wide) in rest.iter().enumerate() {
                if left > margin && left + wide > margin + room {
                    (middle, left) = (middle + high, margin);
                    top += high;
                }
                let half = if is_main && index == 0 { PILL_HEIGHT } else { WORD_HEIGHT } / 2.0;
                places.push(Rect::new(left, middle - half, left + wide, middle + half));
                left += wide + WORD_GAP;
            }
            top += high;
            block = places.iter().map(|place| place.x1 - margin).fold(block, f64::max);
        }
        let fit = |room: f64| ((room + TILE_GAP) / (TILE.0 + TILE_GAP)).max(0.0) as usize;
        let beside = fit(if block > 0.0 { room - block - BETWEEN } else { room });
        let is_beside = beside >= sites.min(LEAST_SITES);
        let count = sites.min(if is_beside { beside } else { fit(room) });
        let bottom = match () {
            () if count == 0 => top,
            () if is_beside => top.max(4.0 + tile),
            () => top + 24.0 + tile,
        };
        // The words end where the names of the sites do.
        let down = if is_beside { bottom - top } else { 0.0 };
        let moved = |place: Rect| place + vello_cpu::kurbo::Vec2::new(0.0, down);
        let wide = count as f64 * (TILE.0 + TILE_GAP) - TILE_GAP;
        let left = if is_beside { width - margin - wide } else { margin };
        let sites = (0..count).map(|index| {
            let left = left + index as f64 * (TILE.0 + TILE_GAP);
            Rect::new(left, bottom - tile, left + TILE.0, bottom)
        });
        let lines: Vec<f64> = baselines;
        Self {
            height: bottom + FOOT,
            margin,
            lines: lines.into_iter().map(|line: f64| line + down).collect(),
            field: field.map(moved),
            rows: list.into_iter().map(|(row, remove)| (moved(row), moved(remove))).collect(),
            buttons: places.into_iter().map(moved).collect(),
            sites: sites.collect(),
            note: bottom + FOOT - 16.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_fits() {
        for width in [320.0, 500.0, 700.0, 900.0, 1280.0, 2560.0] {
            let size = heading_size(width, 800.0);
            let one = [(size, (size * 10.0f64).min(width - 2.0 * margin(width)))];
            let many = [one[0], (18.0, 250.0), (18.0, 200.0)];
            for sites in [0, 1, 4, 8] {
                for (lines, rows, has_field, has_main, buttons) in [
                    (&one[..], None, true, true, &[110.0, 60.0, 80.0][..]),
                    (&one, Some((0, false)), false, false, &[50.0]),
                    (&one, Some((most_rows(width, 800.0), true)), false, false, &[50.0]),
                    (&many, None, false, true, &[180.0, 80.0]),
                    // A long name over two lines, and what came of the welcome.
                    (&[one[0], one[0], (18.0, 250.0)], None, false, false, &[153.0, 50.0]),
                    (&one, None, false, false, &[110.0, 90.0, 80.0]),
                    // With the orb.
                    (&one, None, false, false, &[24.0, 104.0, 100.0, 50.0]),
                    (&one, None, true, true, &[110.0, 60.0, 24.0, 50.0]),
                    (&[], None, false, false, &[110.0, 90.0, 80.0]),
                    (&[], None, false, false, &[]),
                ] {
                    let layout = Layout::new(width, (sites, TILE.1 + SECOND_LINE), lines, rows, has_field, has_main, buttons);
                    assert_eq!(layout.rows.len(), rows.map_or(0, |(count, _)| count));
                    assert_eq!((layout.lines.len(), layout.buttons.len()), (lines.len(), buttons.len()));
                    assert!(layout.sites.len() >= sites.min(3), "{width} {sites}");
                    let words = lines.iter().zip(&layout.lines).map(|((size, wide), line)| {
                        Rect::new(layout.margin, line - size * 0.75, layout.margin + wide, line + size * 0.2)
                    });
                    let field = layout.field.into_iter();
                    // The button in the text box may be in it.
                    let buttons = layout.buttons.iter().copied().skip(usize::from(has_field));
                    let rows = layout.rows.iter().flat_map(|(row, remove)| [*row, *remove]);
                    let places: Vec<Rect> = words.chain(field).chain(rows).chain(buttons).chain(layout.sites.iter().copied()).collect();
                    // Lines of the list touch each other.
                    for (index, place) in places.iter().enumerate() {
                        assert!(place.x0 >= 0.0 && place.x1 <= width && place.y0 >= 0.0, "{width} {place:?}");
                        assert!(place.y1 < layout.note - 10.0, "{place:?}");
                        assert!(places[..index].iter().all(|other| !other.overlaps(place.inset(-0.01))), "{width} {sites} {places:?}");
                    }
                    if let Some(field) = layout.field.filter(|_| has_field) {
                        assert!(field.contains_rect(layout.buttons[0]));
                    }
                }
            }
        }
    }
}
