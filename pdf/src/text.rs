//! Finds the text of a page, for selecting, copying and finding it, and for screen readers.

use std::collections::HashMap;
use std::panic;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use hayro::hayro_interpret::font::{Glyph, GlyphRun};
use hayro::hayro_interpret::hayro_cmap::{BfString, WritingMode};
use hayro::hayro_interpret::pattern::{Pattern, TilingPattern};
use hayro::hayro_interpret::{
    BlendMode, CacheKey, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, Paint, SoftMask, StrokeProps, interpret_page,
};
use hayro::hayro_syntax::Filter;
use hayro::hayro_syntax::page::Page;
use hayro::kurbo::{Affine, BezPath, PathEl, Point, Rect, Vec2};
use serde::Serialize;

use crate::document::Problem;

/// A page that takes longer than this is not drawn either.
const LONGEST: Duration = Duration::from_secs(20);
const MOST_LETTERS: usize = 300_000;
const MOST_PIECES: usize = 30_000;
/// Of one picture in a page: its pixels times its colours, and its tiles times its colours.
const MOST_SAMPLES: u64 = 1 << 28;
const MOST_TILES: u64 = 1 << 18;
/// Of all dashed lines of a page together.
const MOST_DASHES: f64 = 4e6;
/// hayro draws dashes from 0.1 pixels on, and a page can be made 24 times as large.
const SMALLEST_PERIOD: f64 = 0.004;
/// How often a pattern is drawn for one of its tiles, as its parts can reach into other tiles.
const MOST_COPIES: f64 = 10_000.0;

/// Distances are in heights of the letters. What is further apart than this has a space in between,
/// as many files don't write one down.
const SPACE: f64 = 0.17;
/// Further apart, it is another piece, such as the next column of a table.
const FAR: f64 = 1.2;

/// Letters beside each other, in the order of the file.
#[derive(Debug, Serialize)]
pub(crate) struct Piece {
    pub text: String,
    /// Where the line that the letters stand on begins.
    pub x: f64,
    pub y: f64,
    pub width: f64,
    /// Of the letters.
    pub size: f64,
    /// To the right is 0, in radians.
    pub angle: f64,
    /// What is between this and the next one: nothing, a space or a new line.
    pub end: &'static str,
}

/// Ends the reading. Goes through the reader as a panic, which has no other way out.
struct Stopped;

pub(crate) fn read<'a>(
    page: &'a Page<'a>,
    settings: &InterpreterSettings,
    placing: Affine,
    longest: f64,
    is_stopped: &AtomicBool,
) -> Result<Vec<Piece>, Problem> {
    let mut reader = Reader {
        pieces: Vec::new(),
        end: Point::ZERO,
        letters: 0,
        dashes: 0.0,
        last_run: None,
        depth: 0,
        insides: HashMap::new(),
        extra: Duration::ZERO,
        longest,
        until: Instant::now() + LONGEST,
        is_stopped,
    };
    // Not shared with the drawing: a panic can leave it half done.
    let cache = InterpreterCache::new();
    let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
        let area = Rect::new(-1e6, -1e6, 1e6, 1e6);
        let mut context = Context::new(placing, area, &cache, page.xref(), settings.clone());
        interpret_page(page, &mut context, &mut reader);
    }));
    result.map_err(|_| Problem::Page)?;
    for piece in &mut reader.pieces {
        turn_around(&mut piece.text);
    }
    Ok(reader.pieces)
}

struct Reader<'r> {
    pieces: Vec<Piece>,
    /// Of the last piece.
    end: Point,
    letters: usize,
    dashes: f64,
    /// Text with an outline comes twice, once for each way to draw it.
    last_run: Option<(Affine, usize)>,
    /// Inside of patterns, masks and letters that are drawings, whose text is nobody's to read.
    depth: u32,
    /// How long these took to read, and how many dashes they have.
    insides: HashMap<u128, (Duration, f64)>,
    /// What drawing them again and again would add to the time.
    extra: Duration,
    longest: f64,
    until: Instant,
    is_stopped: &'r AtomicBool,
}

impl Reader<'_> {
    fn look(&self) {
        if self.is_stopped.load(Ordering::Relaxed) || Instant::now() + self.extra > self.until {
            // Without the message of a panic, as nothing is wrong with the program.
            panic::resume_unwind(Box::new(Stopped));
        }
    }

    /// Ends the reading of a page that has too many.
    fn count_dashes(&mut self, path: &BezPath, line: &StrokeProps, transform: Affine) {
        self.add_dashes(dashes(path, line, transform));
    }

    fn add_dashes(&mut self, dashes: f64) {
        self.dashes += dashes;
        // Also for what is not a number.
        if self.dashes.is_nan() || self.dashes > MOST_DASHES {
            panic::resume_unwind(Box::new(Stopped));
        }
    }

    /// Reads something that is drawn so many times, once. It counts as often as it is drawn.
    fn look_inside(&mut self, key: u128, copies: f64, read: impl FnOnce(&mut Self)) {
        self.look();
        let (time, dashes) = if let Some(known) = self.insides.get(&key).copied() {
            self.add_dashes(known.1);
            self.extra += known.0;
            known
        } else {
            let (started, extra, dashes) = (Instant::now(), self.extra, self.dashes);
            self.depth += 1;
            read(self);
            self.depth -= 1;
            let found = (
                started.elapsed() + (self.extra - extra),
                self.dashes - dashes,
            );
            self.insides.insert(key, found);
            found
        };
        // One is counted above.
        let more = (copies - 1.0).max(0.0);
        self.add_dashes(dashes * more);
        self.extra += time.mul_f64(more);
    }

    fn add(&mut self, text: &str, at: Affine, advance: f64, is_upright: bool) {
        let start = at * Point::ZERO;
        let along = at * Point::new(1000.0, 0.0) - start;
        let up = at * Point::new(0.0, 1000.0) - start;
        let size = up.hypot();
        let end = at * Point::new(advance, 0.0);
        let is_usable = [start.x, start.y, end.x, end.y, size]
            .iter()
            .all(|n| n.is_finite());
        let reach = self.longest * 2.0;
        if !is_usable
            || size < 0.5
            || size > reach
            || start.x.abs() > reach
            || start.y.abs() > reach
        {
            return;
        }
        let Some(direction) = unit(along) else { return };
        let angle = direction.y.atan2(direction.x);

        if let Some(last) = self.pieces.last_mut() {
            let gap = start - self.end;
            let size = size.max(last.size);
            let (ahead, aside) = (gap.dot(direction) / size, gap.cross(direction).abs() / size);
            let is_beside = aside < 0.7 && (-0.5..30.0).contains(&ahead) && !is_upright;
            let has_space = ahead > SPACE && !last.text.ends_with(' ') && !text.starts_with(' ');
            let is_same = is_beside
                && aside < 0.1
                && ahead < FAR
                && (last.angle - angle).abs() < 0.01
                && size < last.size * 1.05 + 0.01;
            if is_same {
                if has_space {
                    last.text.push(' ');
                }
                last.text.push_str(text);
                let origin = Point::new(last.x, last.y);
                last.width = last.width.max((end - origin).dot(direction));
                self.end = end;
                return;
            }
            last.end = match (is_beside, has_space) {
                (true, true) => " ",
                (true, false) => "",
                (false, _) => "\n",
            };
        }
        if text.trim().is_empty() || self.pieces.len() >= MOST_PIECES {
            return;
        }
        self.pieces.push(Piece {
            text: text.to_owned(),
            x: start.x,
            y: start.y,
            width: (end - start).dot(direction),
            size,
            angle,
            end: "",
        });
        self.end = end;
    }
}

/// How often a pattern is drawn at most to get the picture that is then repeated.
fn copies(pattern: &TilingPattern<'_>) -> f64 {
    let along = |length: f64, step: f32| (length / f64::from(step.abs())).ceil() + 1.0;
    let (width, height) = (pattern.bbox.width(), pattern.bbox.height());
    along(width, pattern.x_step) * along(height, pattern.y_step)
}

impl<'a> Reader<'_> {
    fn look_at_paint(&mut self, paint: &Paint<'a>) {
        if let Paint::Pattern(pattern) = paint
            && let Pattern::Tiling(pattern) = &**pattern
        {
            let copies = copies(pattern);
            // Also for what is not a number.
            if copies.is_nan() || copies > MOST_COPIES {
                panic::resume_unwind(Box::new(Stopped));
            }
            self.look_inside(pattern.cache_key(), copies, |reader| {
                pattern.interpret(reader, pattern.matrix);
            });
        }
    }

    fn look_at_mask(&mut self, mask: Option<&SoftMask<'a>>) {
        if let Some(mask) = mask {
            self.look_inside(mask.cache_key(), 1.0, |reader| mask.interpret(reader));
        }
    }
}

fn unit(vector: Vec2) -> Option<Vec2> {
    let length = vector.hypot();
    (length > 1e-9).then(|| vector / length)
}

impl<'a> Device<'a> for Reader<'_> {
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, mode: &DrawMode) {
        self.look();
        self.look_at_paint(&props.paint);
        self.look_at_mask(props.soft_mask.as_ref());
        for glyph in run.glyphs() {
            if let Glyph::Type3(letter) = &**glyph {
                let paint = &props.paint;
                self.look_inside(letter.cache_key(), 1.0, |reader| {
                    letter.interpret(reader, props.transform, glyph.transform(), paint);
                });
            }
        }
        // The outlines of letters can have dashes as well.
        if let DrawMode::Stroke(line) | DrawMode::FillAndStroke(_, line) = mode
            && !line.dash_array.is_empty()
        {
            for glyph in run.glyphs() {
                if let Glyph::Outline(letter) = &**glyph {
                    self.count_dashes(
                        &(glyph.transform() * letter.outline()),
                        line,
                        props.transform,
                    );
                }
            }
        }
        if self.depth > 0 {
            return;
        }
        let Some(first) = run.glyphs().first() else {
            return;
        };
        let this = Some((props.transform * first.transform(), run.glyphs().len()));
        if self.last_run == this || self.letters > MOST_LETTERS {
            return;
        }
        self.last_run = this;
        self.letters += run.glyphs().len();
        let is_upright = run.writing_mode() == WritingMode::Vertical;
        for glyph in run.glyphs() {
            let advance = match &**glyph {
                Glyph::Outline(glyph) => glyph.advance_width(),
                Glyph::Type3(glyph) => glyph.advance_width(),
            };
            let Some(text) = glyph.as_unicode() else {
                continue;
            };
            let text = match text {
                BfString::Char(letter) => plain(letter.encode_utf8(&mut [0; 4])),
                BfString::String(text) => plain(&text),
            };
            if !text.is_empty() {
                let advance = f64::from(advance.unwrap_or(500.0));
                self.add(
                    &text,
                    props.transform * glyph.transform(),
                    advance,
                    is_upright,
                );
            }
        }
    }

    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, mode: &DrawMode) {
        self.look();
        self.look_at_paint(&props.paint);
        self.look_at_mask(props.soft_mask.as_ref());
        if let DrawMode::Stroke(line) | DrawMode::FillAndStroke(_, line) = mode {
            self.count_dashes(path, line, props.transform);
        }
    }
    fn push_clip_path(&mut self, _: &ClipPath) {
        self.look();
    }
    fn push_transparency_group(
        &mut self,
        _: f32,
        mask: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
        self.look();
        self.look_at_mask(mask.as_ref());
    }
    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        self.look();
        self.look_at_mask(props.soft_mask.as_ref());
        let stream = match &image {
            Image::Stencil(image) => image.stream(),
            Image::Raster(image) => image.stream(),
        };
        if stream.filters().contains(&Filter::JpxDecode) && !is_sane_jpeg2000(&stream.raw_data()) {
            panic::resume_unwind(Box::new(Stopped));
        }
        if let Image::Stencil(image) = &image {
            image.with_stencil(|_, paint| self.look_at_paint(paint), Some((1, 1)));
        }
    }
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

/// How many dashes a line has at most. Each of them is drawn, also those far outside of the page, so
/// that one line could keep the drawing busy for hours.
fn dashes(path: &BezPath, line: &StrokeProps, transform: Affine) -> f64 {
    let period: f64 = line
        .dash_array
        .iter()
        .map(|&length| f64::from(length.abs()))
        .sum();
    // Dashes too small to see are drawn as a line.
    if period * transform.determinant().abs().sqrt() < SMALLEST_PERIOD {
        return 0.0;
    }
    let (mut length, mut last) = (f64::from(line.dash_offset.abs()), Point::ZERO);
    let mut add = |points: &[Point]| {
        for &point in points {
            length += (point - last).hypot();
            last = point;
        }
    };
    for element in path.elements() {
        match *element {
            // Counted too, which also covers the way back of a closed part.
            PathEl::MoveTo(a) | PathEl::LineTo(a) => add(&[a]),
            PathEl::QuadTo(a, b) => add(&[a, b]),
            PathEl::CurveTo(a, b, c) => add(&[a, b, c]),
            PathEl::ClosePath => {}
        }
    }
    let count = 2.0 * length / period * line.dash_array.len() as f64;
    if count.is_finite() {
        count
    } else {
        f64::INFINITY
    }
}

/// Looks at the size that a JPEG 2000 picture says it has. The program for these makes room for all
/// of its tiles at once, so 2 kB could ask for more memory than there is.
fn is_sane_jpeg2000(data: &[u8]) -> bool {
    // Each place that looks like the start of a picture, as the first one need not be the one that is
    // drawn. None means that it is in a filter of another kind, or broken.
    let mut starts = (data.windows(4).enumerate())
        .filter(|(_, four)| *four == [0xff, 0x4f, 0xff, 0x51])
        .peekable();
    starts.peek().is_some() && starts.all(|(start, _)| has_sane_size(&data[start..]))
}

fn has_sane_size(data: &[u8]) -> bool {
    // The sizes of the picture, where it begins, of a tile, where the first is, and the number of
    // colours.
    let Some(sizes) = data.get(8..42) else {
        return false;
    };
    let (sides, rest) = sizes.as_chunks::<4>();
    let side = |index: usize| u64::from(u32::from_be_bytes(sides[index]));
    let colors = u64::from(u16::from_be_bytes([rest[0], rest[1]]));
    let tiles = |whole: usize| side(whole).div_ceil(side(whole + 4).max(1));
    (side(0) * side(1)).saturating_mul(colors) <= MOST_SAMPLES
        && tiles(0).saturating_mul(tiles(1)).saturating_mul(colors) <= MOST_TILES
}

/// Signs that change the direction of the text after them, with which a name or a link can look like
/// another one. The letters themselves know their direction.
pub fn turns_text(letter: char) -> bool {
    matches!(letter, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{61c}')
}

/// Without what has no place in a text, and with letters that were joined apart again, so that
/// words with them are found.
fn plain(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    for letter in text.chars() {
        match letter {
            'ﬀ' => plain.push_str("ff"),
            'ﬁ' => plain.push_str("fi"),
            'ﬂ' => plain.push_str("fl"),
            'ﬃ' => plain.push_str("ffi"),
            'ﬄ' => plain.push_str("ffl"),
            'ﬅ' | 'ﬆ' => plain.push_str("st"),
            '\t' | '\n' | '\r' | '\u{a0}' => plain.push(' '),
            '\u{fffd}' | '\u{feff}' | '\u{ad}' => {}
            letter if letter.is_control() || turns_text(letter) => {}
            letter => plain.push(letter),
        }
    }
    plain
}

/// Files have Hebrew and Arabic as it looks, from left to right. Text goes the other way.
fn turn_around(text: &mut String) {
    let is_rightward = |letter: char| matches!(u32::from(letter), 0x590..=0x8ff | 0xfb1d..=0xfdff | 0xfe70..=0xfefc);
    if text.chars().any(is_rightward)
        && !text
            .chars()
            .any(|letter| letter.is_alphanumeric() && !is_rightward(letter))
    {
        *text = text.chars().rev().collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A box of a JP2 file, then the sizes of a picture.
    fn picture(side: u32, tile: u32, colors: u16) -> Vec<u8> {
        let mut data = b"\0\0\0\x08jp2c\xff\x4f\xff\x51\0\x29\0\0".to_vec();
        for size in [side, side, 0, 0, tile, tile, 0, 0] {
            data.extend(size.to_be_bytes());
        }
        data.extend(colors.to_be_bytes());
        data
    }

    #[test]
    fn sizes_of_pictures() {
        assert!(is_sane_jpeg2000(&picture(4000, 256, 3)));
        assert!(!is_sane_jpeg2000(&picture(4000, 1, 3)));
        assert!(!is_sane_jpeg2000(&picture(16_000, 16_000, 64)));
        assert!(!is_sane_jpeg2000(&picture(u32::MAX, u32::MAX, u16::MAX)));
        // A good one in front does not hide the other.
        assert!(!is_sane_jpeg2000(
            &[picture(40, 40, 3), picture(4000, 1, 3)].concat()
        ));
        assert!(!is_sane_jpeg2000(b"something else"));
    }
}
