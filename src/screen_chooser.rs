//! Lets the user choose the screen or window that a page gets to see. It is drawn on an
//! [`Overlay`](crate::overlay::Overlay).

use std::sync::Arc;

use image::RgbaImage;
use image::imageops::{FilterType, resize};
use sanderling_capture::{Layout, Picture, Source, SourceKind};
use vello_cpu::Pixmap;
use vello_cpu::kurbo::{Point, Rect, RoundedRect, Shape as _, Vec2};
use vello_cpu::color::PremulRgba8;

use crate::canvas::Canvas;
use crate::overlay::{
    BUTTON, DIALOG_PADDING, LINE, LONGEST_MESSAGE, MOST_LINES, Room, draw_button, wrap,
};
use crate::parts::{Kind, Part};
use crate::question::FIRST_ROW;
use crate::strip::{Colors, TEXT_SIZE, draw_lines, rounded, scaled};
use crate::text::{Fonts, Line};

const TITLE_SIZE: f64 = 16.0;
const COLUMNS: usize = 3;
const WIDTH: f64 = 680.0;
const GAP: f64 = 8.0;
/// Around the picture of a tile.
const INSET: f64 = 8.0;
const NAME: f64 = 26.0;
const HEADING: f64 = 28.0;
/// The most of the list that shows without scrolling.
const HIGHEST_LIST: f64 = 420.0;
const LONGEST_NAME: usize = 80;
/// The number of the first line of text, for the keyboard.
const FIRST_LINE: usize = 10;

pub enum Picked {
    /// By its number.
    Source(usize),
    Cancel,
}

struct Tile {
    name: Line,
    picture: Option<Arc<Pixmap>>,
    is_window: bool,
    /// In the list, before scrolling.
    place: Rect,
}

/// Lengths are in pixels of a screen without scaling.
pub struct ScreenChooser {
    title: Line,
    lines: Vec<Line>,
    tiles: Vec<Tile>,
    /// The words above the screens and above the windows, if there are both, and where they are.
    headings: Vec<(&'static str, f64)>,
    list: Rect,
    /// How high all of the tiles are.
    content: f64,
    offset: f64,
    share: Rect,
    cancel: Rect,
    chosen: Option<usize>,
    hovered: Option<usize>,
}

impl ScreenChooser {
    /// The screens come first. `sources` keep their numbers.
    pub fn new(site: &str, sources: &[Source], fonts: &mut Fonts, room: Room) -> Self {
        let scale = room.scale;
        let width = WIDTH.min((room.width - room.left) / scale);
        let size = (TEXT_SIZE * scale) as f32;
        let title = fonts.line("Choose what to share", (TITLE_SIZE * scale) as f32);
        let text = format!("{site} will see all that shows up there, until you stop it.");
        let text: String = text.chars().take(LONGEST_MESSAGE).collect();
        let text_width = ((width - 2.0 * DIALOG_PADDING) * scale) as f32;
        let lines: Vec<_> = wrap(&text, |text| fonts.line(text, size).width <= text_width)
            .iter()
            .take(MOST_LINES)
            .map(|text| fonts.line(text, size))
            .collect();

        let inner = width - 2.0 * DIALOG_PADDING;
        let tile = ((inner - (COLUMNS - 1) as f64 * GAP) / COLUMNS as f64).max(1.0);
        let picture = ((tile - 2.0 * INSET).max(1.0) * 9.0 / 16.0).round();
        let row = INSET + picture + NAME;
        let is_window = |source: &Source| source.kind == SourceKind::Window;
        // A few fit into one row, where anybody can see which is what.
        let has_both = sources.len() > COLUMNS
            && sources.iter().any(is_window)
            && !sources.iter().all(is_window);
        let mut headings = Vec::new();
        let mut places = vec![Rect::ZERO; sources.len()];
        let mut top = 0.0;
        let mut left_over = 0;
        for (windows, heading) in [(false, "Screens"), (true, "Windows")] {
            let of_kind = sources.iter().enumerate().filter(|(_, source)| is_window(source) == windows);
            let numbers: Vec<_> = of_kind.map(|(number, _)| number).collect();
            if numbers.is_empty() {
                continue;
            }
            if has_both {
                headings.push((heading, top));
                top += HEADING;
            }
            // Without headings, windows go on where the screens end.
            let before = if has_both { 0 } else { left_over };
            left_over = numbers.len();
            for (at, number) in numbers.iter().enumerate() {
                let at = at + before;
                let left = (at % COLUMNS) as f64 * (tile + GAP);
                let top = if before > 0 { 0.0 } else { top } + (at / COLUMNS) as f64 * (row + GAP);
                places[*number] = Rect::new(left, top, left + tile, top + row);
            }
            if before == 0 {
                top += numbers.len().div_ceil(COLUMNS) as f64 * (row + GAP);
            }
        }
        let content = (top - GAP).max(0.0);
        let tiles = (sources.iter().zip(places))
            .map(|(source, place)| {
                let box_size = ((tile - 2.0 * INSET) * scale, picture * scale);
                let name: String = source.title.trim().chars().take(LONGEST_NAME).collect();
                let name = match (&*name, source.kind) {
                    ("", SourceKind::Screen) => "Screen",
                    ("", SourceKind::Window) => "Window without a name",
                    (name, _) => name,
                };
                Tile {
                    name: fonts.line(name, (12.0 * scale) as f32),
                    picture: (source.preview.as_ref())
                        .and_then(|preview| shown(preview, box_size))
                        .map(Arc::new),
                    is_window: is_window(source),
                    place,
                }
            })
            .collect();

        let list_top = DIALOG_PADDING + LINE + 6.0 + lines.len() as f64 * LINE + 14.0;
        let below = 16.0 + BUTTON.1 + DIALOG_PADDING;
        let room_height = (room.height - room.top) / scale - list_top - below - 24.0;
        let height = content.min(HIGHEST_LIST).min(room_height.max(row));
        let list = Rect::new(DIALOG_PADDING, list_top, width - DIALOG_PADDING, list_top + height);
        let button = |right: f64| {
            let top = list.y1 + 16.0;
            Rect::new(right - BUTTON.0, top, right, top + BUTTON.1)
        };
        let share = button(list.x1);
        Self {
            title,
            lines,
            tiles,
            headings,
            list,
            content,
            offset: 0.0,
            cancel: button(share.x0 - 8.0),
            share,
            chosen: None,
            hovered: None,
        }
    }

    pub fn size(&self) -> (f64, f64) {
        (self.list.x1 + DIALOG_PADDING, self.share.y1 + DIALOG_PADDING)
    }

    fn tile_at(&self, (x, y): (f64, f64)) -> Option<usize> {
        if !self.list.contains((x, y)) {
            return None;
        }
        let point = (x - self.list.x0, y - self.list.y0 + self.offset);
        self.tiles.iter().position(|tile| tile.place.contains(point))
    }

    /// Returns whether it looks different now.
    pub fn mouse_moved(&mut self, point: (f64, f64)) -> bool {
        let hovered = self.tile_at(point);
        std::mem::replace(&mut self.hovered, hovered) != hovered
    }

    /// Returns whether there is something to choose at that point.
    pub fn choose_at(&mut self, point: (f64, f64)) -> bool {
        let tile = self.tile_at(point);
        if tile.is_some() {
            self.chosen = tile;
        }
        tile.is_some()
    }

    pub fn button_at(&self, point: (f64, f64)) -> Option<Picked> {
        if self.cancel.contains(point) {
            return Some(Picked::Cancel);
        }
        let chosen = self.chosen.filter(|_| self.share.contains(point));
        chosen.map(Picked::Source)
    }

    /// What Enter does.
    pub fn accept(&self) -> Option<Picked> {
        self.chosen.map(Picked::Source)
    }

    /// What is in it, for the keyboard and screen readers: the buttons are 0 and 1, and what there is
    /// to share starts at [`FIRST_ROW`], in the order in which it shows.
    pub fn parts(&self, corner: Point, scale: f64) -> Vec<Part> {
        let part = |id, kind, name: &str, place| Part::new(id, kind, name, place, corner, scale);
        let mut parts = Vec::new();
        for (index, line) in std::iter::once(&self.title).chain(&self.lines).enumerate() {
            let top = DIALOG_PADDING + index as f64 * LINE + if index > 0 { 6.0 } else { 0.0 };
            let width = f64::from(line.width) / scale;
            let place = Rect::new(DIALOG_PADDING, top, DIALOG_PADDING + width, top + LINE);
            parts.push(part(FIRST_LINE + index, Kind::Text, &line.text, place));
        }
        let mut tiles: Vec<_> = self.tiles.iter().enumerate().collect();
        tiles.sort_by(|(_, a), (_, b)| {
            a.place.y0.total_cmp(&b.place.y0).then(a.place.x0.total_cmp(&b.place.x0))
        });
        let list = Vec2::new(self.list.x0, self.list.y0 - self.offset);
        for (number, tile) in tiles {
            let kind = Kind::Radio(self.chosen == Some(number));
            parts.push(part(FIRST_ROW + number, kind, &tile.name.text, tile.place + list));
        }
        let share = part(0, Kind::Button, "Share", self.share);
        parts.push(share.enabled(self.chosen.is_some()));
        parts.push(part(1, Kind::Button, "Cancel", self.cancel));
        parts
    }

    /// Chooses by the number that [`Self::parts`] says. Returns whether there is such a thing.
    pub fn choose(&mut self, id: usize) -> bool {
        let number = id.checked_sub(FIRST_ROW).filter(|number| *number < self.tiles.len());
        if number.is_some() {
            self.chosen = number;
        }
        number.is_some()
    }

    pub fn is_chosen(&self, id: usize) -> bool {
        self.chosen.is_some_and(|number| FIRST_ROW + number == id)
    }

    /// Brings something into sight.
    pub fn reveal(&mut self, id: usize) {
        let tile = id.checked_sub(FIRST_ROW).and_then(|number| self.tiles.get(number));
        if let Some(place) = tile.map(|tile| tile.place) {
            let least = place.y1 - self.list.height();
            self.set_offset(self.offset.max(least).min(place.y0));
        }
    }

    fn set_offset(&mut self, offset: f64) {
        self.offset = offset.clamp(0.0, (self.content - self.list.height()).max(0.0));
    }

    /// Returns whether that has moved anything.
    pub fn scroll(&mut self, by: f64) -> bool {
        let before = self.offset;
        self.set_offset(before - by);
        self.offset != before
    }

    pub fn draw(&self, canvas: &mut Canvas, fonts: &mut Fonts, colors: &Colors, scale: f64) {
        let size = (TEXT_SIZE * scale) as f32;
        let small = (12.0 * scale) as f32;
        let left = DIALOG_PADDING * scale;
        let top = DIALOG_PADDING + 14.0;
        canvas.text(&self.title, (TITLE_SIZE * scale) as f32, (left, top * scale), colors.text);
        for (index, line) in self.lines.iter().enumerate() {
            let y = top + LINE + 6.0 + index as f64 * LINE;
            canvas.text(line, size, (left, y * scale), colors.text);
        }
        // The lines around the tiles stick out a little.
        canvas.clip(scaled(self.list.inflate(2.0, 1.0), scale));
        let (list_left, list_top) = (self.list.x0, self.list.y0 - self.offset);
        for (heading, top) in &self.headings {
            let line = fonts.line(heading, small);
            canvas.text(&line, small, (left, (list_top + top + 14.0) * scale), colors.faint);
        }
        for (index, tile) in self.tiles.iter().enumerate() {
            let place = tile.place + Vec2::new(list_left, list_top);
            if place.y1 < self.list.y0 || place.y0 > self.list.y1 {
                continue;
            }
            let is_chosen = self.chosen == Some(index);
            let back = match (is_chosen, self.hovered == Some(index)) {
                (true, _) => colors.selection,
                (_, true) => colors.hover,
                _ => colors.field,
            };
            canvas.fill(&rounded(place, 8.0, scale), back);
            let picture = Rect::new(
                place.x0 + INSET,
                place.y0 + INSET,
                place.x1 - INSET,
                place.y1 - NAME,
            );
            match &tile.picture {
                Some(image) => {
                    let center = picture.center();
                    let x = center.x * scale - f64::from(image.width()) / 2.0;
                    let y = center.y * scale - f64::from(image.height()) / 2.0;
                    let (x, y) = (x.round(), y.round());
                    let shape = Rect::new(
                        x,
                        y,
                        x + f64::from(image.width()),
                        y + f64::from(image.height()),
                    );
                    canvas.clip_to(&RoundedRect::from_rect(shape, 4.0 * scale));
                    canvas.image(image, (x, y));
                    canvas.unclip();
                }
                None => {
                    let icon = if tile.is_window { WINDOW } else { SCREEN };
                    draw_lines(canvas, picture.center(), icon, scale, colors.faint);
                }
            }
            let area = Rect::new(picture.x0, picture.y1, picture.x1, place.y1);
            canvas.clip(scaled(area, scale));
            let width = f64::from(tile.name.width) / scale;
            // The start of a long name says more than its middle.
            let name_left = (area.center().x - width / 2.0).max(area.x0);
            let baseline = area.center().y + 12.0 * 0.36;
            let color = if is_chosen { colors.text } else { colors.faint };
            canvas.text(&tile.name, small, (name_left * scale, baseline * scale), color);
            canvas.unclip();
            if is_chosen {
                let line = RoundedRect::from_rect(scaled(place.inset(-1.0), scale), 7.0 * scale);
                canvas.stroke(&line.to_path(0.1), 2.0 * scale, colors.accent);
            }
        }
        canvas.unclip();
        let most = self.content - self.list.height();
        if most > 0.0 {
            let height = self.list.height();
            let length = (height * height / self.content).max(24.0);
            let top = self.list.y0 + (height - length) * self.offset / most;
            let left = self.list.x1 + 6.0;
            let bar = Rect::new(left, top, left + 4.0, top + length);
            canvas.fill(&rounded(bar, 2.0, scale), colors.faint.multiply_alpha(0.5));
        }
        draw_button(canvas, fonts, colors, "Cancel", self.cancel, false, scale);
        if self.chosen.is_some() {
            draw_button(canvas, fonts, colors, "Share", self.share, true, scale);
        } else {
            canvas.fill(&rounded(self.share, 6.0, scale), colors.field);
            let line = fonts.line("Share", size);
            let x = self.share.center().x * scale - f64::from(line.width) / 2.0;
            let y = (self.share.center().y + TEXT_SIZE * 0.36) * scale;
            canvas.text(&line, size, (x, y), colors.faint.multiply_alpha(0.6));
        }
    }
}

/// A preview as large as it fits into a box, in pixels of the screen.
fn shown(preview: &Picture, (width, height): (f64, f64)) -> Option<Pixmap> {
    if preview.layout != Layout::Bgra || preview.width == 0 || preview.height == 0 {
        return None;
    }
    let mut data = preview.data.clone();
    for pixel in data.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
    let image = RgbaImage::from_raw(preview.width, preview.height, data)?;
    let (from_width, from_height) = (f64::from(preview.width), f64::from(preview.height));
    let factor = (width / from_width).min(height / from_height);
    let side = |side: f64| (side * factor).round().clamp(1.0, 4096.0) as u32;
    let image = resize(&image, side(from_width), side(from_height), FilterType::Triangle);
    let (width, height) = image.dimensions();
    let pixels = image.pixels().map(|pixel| {
        let [r, g, b, a] = pixel.0;
        PremulRgba8 { r, g, b, a }
    });
    Some(Pixmap::from_parts(pixels.collect(), width as u16, height as u16))
}

const SCREEN: &[&[(f64, f64)]] = &[
    &[(-12.0, -9.0), (12.0, -9.0), (12.0, 6.0), (-12.0, 6.0), (-12.0, -9.0)],
    &[(-5.0, 10.0), (5.0, 10.0)],
];
const WINDOW: &[&[(f64, f64)]] = &[
    &[(-12.0, -9.0), (12.0, -9.0), (12.0, 9.0), (-12.0, 9.0), (-12.0, -9.0)],
    &[(-12.0, -4.0), (12.0, -4.0)],
];

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn source(kind: SourceKind, title: &str, size: (u32, u32)) -> Source {
        Source {
            id: title.into(),
            kind,
            title: title.into(),
            preview: Some(Picture {
                width: size.0,
                height: size.1,
                layout: Layout::Bgra,
                data: [10, 20, 30, 0].repeat((size.0 * size.1) as usize),
                time: Duration::ZERO,
            }),
            system_asks: false,
        }
    }

    fn chooser(windows: usize, height: f64) -> ScreenChooser {
        let mut sources = vec![source(SourceKind::Window, "First", (30, 300))];
        sources.push(source(SourceKind::Screen, "Screen", (320, 180)));
        let more = (1..windows).map(|at| source(SourceKind::Window, &format!("{at}"), (320, 200)));
        sources.extend(more);
        let room = Room { width: 1280.0, height, left: 0.0, top: 80.0, scale: 1.0 };
        ScreenChooser::new("meet.example", &sources, &mut Fonts::new(), room)
    }

    #[test]
    fn going_through_with_the_keyboard() {
        let mut chooser = chooser(5, 800.0);
        assert!(chooser.accept().is_none());
        let stops = |chooser: &ScreenChooser| -> Vec<_> {
            let parts = chooser.parts(Point::ORIGIN, 1.0).into_iter();
            parts.filter(Part::is_stop).map(|part| part.id).collect()
        };
        // The screen is the first, and there is nothing to share yet.
        let tiles = [1, 0, 2, 3, 4, 5].map(|number| FIRST_ROW + number);
        assert_eq!(stops(&chooser), [&tiles[..], &[1]].concat());
        assert!(chooser.choose(FIRST_ROW + 2));
        assert!(!chooser.choose(FIRST_ROW + 6) && !chooser.choose(0));
        assert_eq!(stops(&chooser), [&tiles[..], &[0, 1]].concat());
        assert!(matches!(chooser.accept(), Some(Picked::Source(2))));
    }

    #[test]
    fn a_few_share_a_row() {
        let chooser = chooser(2, 800.0);
        assert!(chooser.headings.is_empty());
        let mut places: Vec<_> = chooser.tiles.iter().map(|tile| tile.place).collect();
        assert!(places.iter().all(|place| place.y0 == 0.0));
        places.sort_by(|a, b| a.x0.total_cmp(&b.x0));
        assert!(places.windows(2).all(|pair| pair[0].x1 < pair[1].x0));
        assert_eq!(chooser.content, places[0].y1);
    }

    #[test]
    fn many_windows_scroll() {
        let mut chooser = chooser(40, 700.0);
        let (width, height) = chooser.size();
        assert!(width <= 1280.0 && height <= 620.0);
        let on_share = (chooser.share.center().x, chooser.share.center().y);
        assert!(chooser.button_at(on_share).is_none());
        let first = (chooser.list.x0 + 20.0, chooser.list.y0 + HEADING + 20.0);
        assert!(chooser.choose_at(first));
        assert_eq!(chooser.chosen, Some(1));
        assert!(matches!(chooser.button_at(on_share), Some(Picked::Source(1))));
        assert!(!chooser.scroll(100.0));
        assert!(chooser.scroll(-100_000.0));
        assert!(!chooser.scroll(-1.0));
        // A click below the list is not one on what is hidden there.
        assert!(!chooser.choose_at((chooser.list.x0 + 20.0, chooser.list.y1 + 3.0)));
        chooser.reveal(FIRST_ROW + 0);
        assert!(chooser.offset <= chooser.tiles[0].place.y0);
        chooser.reveal(FIRST_ROW + 40);
        assert!(chooser.offset > 1000.0);
    }

    #[test]
    fn previews_keep_their_shape() {
        let preview = |size| source(SourceKind::Screen, "", size).preview.unwrap();
        let shown = |size| shown(&preview(size), (400.0, 225.0)).unwrap();
        let picture = shown((320, 180));
        assert_eq!((picture.width(), picture.height()), (400, 225));
        assert_eq!(picture.data_as_u8_slice()[..4], [30, 20, 10, 255]);
        let picture = shown((30, 300));
        assert_eq!((picture.width(), picture.height()), (23, 225));
    }
}
