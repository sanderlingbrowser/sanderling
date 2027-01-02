//! Text for the browser's own interface, in the system's fonts.

use std::fs::File;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use harfrust::font::Font;
use harfrust::{Buffer, Direction, Feature, ShapeOptions, ShaperFont, Tag};
use memmap2::Mmap;
use unicode_bidi::BidiInfo;
use unicode_segmentation::UnicodeSegmentation;
use vello_cpu::Glyph;
use vello_cpu::peniko::{Blob, FontData};

/// Tried in this order. A file is opened only when no earlier one has a character, so most people
/// only ever load the first. On Linux `installed` finds them.
#[cfg(windows)]
const FILES: &[&str] = &[
    "segoeui.ttf",
    "seguisym.ttf",
    EMOJI,
    "msyh.ttc",
    "YuGothR.ttc",
    "malgun.ttf",
    "msjh.ttc",
    "Nirmala.ttc",
    "Nirmala.ttf",
    "LeelawUI.ttf",
    "ebrima.ttf",
    "gadugi.ttf",
    "mmrtext.ttf",
    "arial.ttf",
];
#[cfg(windows)]
const EMOJI: &str = "seguiemj.ttf";

#[cfg(target_os = "macos")]
const FILES: &[&str] = &[
    "/System/Library/Fonts/SFNS.ttf",
    "/System/Library/Fonts/Apple Symbols.ttf",
    EMOJI,
    "/System/Library/Fonts/Hiragino Sans GB.ttc",
    "/System/Library/Fonts/AppleSDGothicNeo.ttc",
    "/System/Library/Fonts/SFArabic.ttf",
    "/System/Library/Fonts/SFHebrew.ttf",
    "/System/Library/Fonts/Kohinoor.ttc",
    "/System/Library/Fonts/Thonburi.ttc",
    // Has nearly everything else.
    "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
];
#[cfg(target_os = "macos")]
const EMOJI: &str = "/System/Library/Fonts/Apple Color Emoji.ttc";

/// Shaping works in this many parts of a pixel.
const PARTS: f32 = 64.0;

struct Face {
    shaping: Font,
    drawing: FontData,
    /// The style of a variable font: how far it is along each of its axes. Empty for others.
    coordinates: Arc<[i16]>,
}

/// A font that may be used.
struct Candidate {
    file: PathBuf,
    /// Which one it is in a file with several.
    index: u32,
    /// Which of the styles of a variable font, from 1. 0 is how it is without any settings.
    named_instance: u16,
    is_emoji: bool,
    /// None if it has not been needed yet, and `Some(None)` if it cannot be opened.
    face: Option<Option<Face>>,
}

pub struct Fonts {
    candidates: Vec<Candidate>,
    /// Whether these are all there are, or only the one that most text needs.
    is_complete: bool,
}

pub struct Run {
    pub font: FontData,
    pub coordinates: Arc<[i16]>,
    /// Placed from the start of the line, on its baseline.
    pub glyphs: Vec<Glyph>,
}

/// A line of text that is ready to be drawn.
#[derive(Default)]
pub struct Line {
    /// What it says.
    pub text: String,
    pub runs: Vec<Run>,
    pub width: f32,
    /// Where each character starts: its position in the text, and on the line.
    places: Vec<(usize, f32)>,
}

impl Line {
    /// The same with its letters further apart, or closer together.
    pub fn spaced(mut self, by: f32) -> Self {
        let mut count = 0.0;
        for glyph in self.runs.iter_mut().flat_map(|run| &mut run.glyphs) {
            glyph.x += count * by;
            count += 1.0;
        }
        for (index, (_, x)) in self.places.iter_mut().enumerate() {
            *x += index as f32 * by;
        }
        self.width += count * by;
        self
    }

    /// Where a cursor at this position in the text goes.
    pub fn x(&self, position: usize) -> f32 {
        self.places
            .iter()
            .find(|(start, _)| *start >= position)
            .map_or(self.width, |(_, x)| *x)
    }

    /// The position in the text closest to a point on the line.
    pub fn position(&self, x: f32, text_length: usize) -> usize {
        let end = (text_length, self.width);
        self.places
            .iter()
            .copied()
            .chain([end])
            .min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs()))
            .map_or(0, |(position, _)| position)
    }
}

impl Fonts {
    /// Only the developer panel opens a code font.
    pub fn code() -> Self {
        #[allow(unused_mut)]
        let mut fonts = Self::new();
        #[cfg(windows)]
        fonts.candidates.insert(0, Candidate::new(in_system_folder("consola.ttf"), 0, false));
        #[cfg(target_os = "macos")]
        fonts.candidates.insert(0, Candidate::new(in_system_folder("/System/Library/Fonts/Menlo.ttc"), 0, false));
        fonts
    }

    /// For headings: Newsreader, as on the page for somebody new. What it does not have comes from the
    /// system's fonts.
    pub fn heading() -> Self {
        let mut fonts = Self::new();
        let font = fontsan::process(include_bytes!("welcome/newsreader.woff2"));
        let face = font.ok().and_then(|font| Face::new(Arc::new(font), 0, 0));
        fonts.candidates.insert(0, Candidate { face: Some(face), ..Candidate::new(PathBuf::new(), 0, false) });
        fonts
    }

    pub fn new() -> Self {
        #[cfg(any(windows, target_os = "macos"))]
        let candidates = FILES
            .iter()
            .map(|file| Candidate::new(in_system_folder(file), 0, *file == EMOJI))
            .collect();
        #[cfg(not(any(windows, target_os = "macos")))]
        let candidates = installed::first().into_iter().collect();
        Self {
            candidates,
            is_complete: cfg!(any(windows, target_os = "macos")),
        }
    }

    /// Looks for the fonts that were left out. Returns whether there are more now.
    fn complete(&mut self) -> bool {
        if self.is_complete {
            return false;
        }
        self.is_complete = true;
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let known = self.candidates.len();
            for candidate in installed::all() {
                let is_known = self.candidates[..known]
                    .iter()
                    .any(|known| known.is_same_font(&candidate));
                if !is_known {
                    self.candidates.push(candidate);
                }
            }
            return self.candidates.len() > known;
        }
        #[cfg(any(windows, target_os = "macos"))]
        false
    }

    pub fn line(&mut self, text: &str, size: f32) -> Line {
        let mut line = Line {
            text: text.to_owned(),
            ..Line::default()
        };
        for (range, is_rtl) in visual_runs(text) {
            let mut pieces = self.by_face(&text[range.clone()]);
            if is_rtl {
                pieces.reverse();
            }
            for (face, piece) in pieces {
                let piece = range.start + piece.start..range.start + piece.end;
                self.add(&mut line, face, text, piece, size, is_rtl);
            }
        }
        line.places.sort_by_key(|(position, _)| *position);
        line
    }

    fn face(&mut self, index: usize) -> Option<&Face> {
        let candidate = self.candidates.get_mut(index)?;
        candidate
            .face
            .get_or_insert_with(|| open(&candidate.file, candidate.index, candidate.named_instance))
            .as_ref()
    }

    /// Splits text into pieces that one font can draw. What no font has goes to the first, which
    /// draws a box.
    fn by_face(&mut self, text: &str) -> Vec<(usize, Range<usize>)> {
        let mut pieces: Vec<(usize, Range<usize>)> = Vec::new();
        for (start, character) in text.grapheme_indices(true) {
            let end = start + character.len();
            let face = self.face_for(character);
            match pieces.last_mut() {
                Some((last, range)) if *last == face => range.end = end,
                _ => pieces.push((face, start..end)),
            }
        }
        pieces
    }

    fn face_for(&mut self, character: &str) -> usize {
        // This mark after a character asks for the colourful version.
        let is_emoji = character.contains('\u{fe0f}');
        let Some(first) = character.chars().next() else {
            return 0;
        };
        if is_emoji {
            self.complete();
        }
        let face = self.face_with(first, is_emoji);
        let face = face.or_else(|| {
            self.complete().then_some(())?;
            self.face_with(first, is_emoji)
        });
        face.or_else(|| (0..self.candidates.len()).find(|index| self.face(*index).is_some()))
            .unwrap_or(0)
    }

    fn face_with(&mut self, character: char, is_emoji: bool) -> Option<usize> {
        let emoji = self
            .candidates
            .iter()
            .position(|candidate| is_emoji && candidate.is_emoji);
        emoji
            .into_iter()
            .chain(0..self.candidates.len())
            .find(|index| {
                self.face(*index)
                    .is_some_and(|face| face.shaping.charmap().map_unicode(character).is_some())
            })
    }

    fn add(
        &mut self,
        line: &mut Line,
        face: usize,
        text: &str,
        piece: Range<usize>,
        size: f32,
        is_rtl: bool,
    ) {
        let Some(face) = self.face(face) else { return };
        let mut buffer = Buffer::new();
        buffer.push_str(&text[piece.clone()]);
        buffer.set_direction(if is_rtl {
            Direction::RightToLeft
        } else {
            Direction::LeftToRight
        });
        buffer.guess_segment_properties();
        let font = ShaperFont::new(&face.shaping).with_scale((size * PARTS) as i32);
        // The cursor must be able to go between any two letters.
        let features = [Feature::new(Tag::new(b"liga"), 0, ..)];
        let options = ShapeOptions::new().features(&features);
        if harfrust::shape(&font, &mut buffer, options).is_err() {
            return;
        }

        let mut glyphs = Vec::with_capacity(buffer.len());
        let mut last_cluster = None;
        for (info, place) in buffer.glyph_infos().iter().zip(buffer.glyph_positions()) {
            let start = line.width;
            glyphs.push(Glyph {
                id: info.glyph_id,
                x: start + place.x_offset as f32 / PARTS,
                y: -place.y_offset as f32 / PARTS,
            });
            line.width += place.x_advance as f32 / PARTS;
            let position = piece.start + info.cluster as usize;
            if last_cluster != Some(position) {
                line.places
                    .push((position, if is_rtl { line.width } else { start }));
                last_cluster = Some(position);
            }
        }
        line.runs.push(Run {
            font: face.drawing.clone(),
            coordinates: face.coordinates.clone(),
            glyphs,
        });
    }
}

/// Parts of the text that go in one direction, from left to right on the screen.
fn visual_runs(text: &str) -> Vec<(Range<usize>, bool)> {
    let bidi = BidiInfo::new(text, None);
    let mut runs = Vec::new();
    for paragraph in &bidi.paragraphs {
        let (levels, ranges) = bidi.visual_runs(paragraph, paragraph.range.clone());
        runs.extend(ranges.into_iter().map(|range| {
            let is_rtl = levels[range.start].is_rtl();
            (range, is_rtl)
        }));
    }
    runs
}

impl Candidate {
    fn new(file: PathBuf, index: u32, is_emoji: bool) -> Self {
        Self {
            file,
            index,
            named_instance: 0,
            is_emoji,
            face: None,
        }
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    fn is_same_font(&self, other: &Self) -> bool {
        self.file == other.file
            && self.index == other.index
            && self.named_instance == other.named_instance
    }
}

#[cfg(windows)]
fn in_system_folder(file: &str) -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default())
        .join("Fonts")
        .join(file)
}

#[cfg(target_os = "macos")]
fn in_system_folder(file: &str) -> PathBuf {
    PathBuf::from(file)
}

fn open(file: &Path, index: u32, named_instance: u16) -> Option<Face> {
    let file = File::open(file).ok()?;
    // SAFETY: the system's font files do not change while programs use them. Servo does the same.
    Face::new(Arc::new(unsafe { Mmap::map(&file) }.ok()?), index, named_instance)
}

impl Face {
    fn new(data: Arc<dyn AsRef<[u8]> + Send + Sync>, index: u32, named_instance: u16) -> Option<Self> {
        let mut shaping = Font::new(data.clone(), index)?;
        if let Some(style) = named_instance.checked_sub(1) {
            shaping = shaping.instance_builder().named_instance(style.into()).build();
        }
        let coordinates = shaping.normalized_coords();
        Some(Self {
            coordinates: coordinates.iter().map(|coordinate| coordinate.to_bits()).collect(),
            shaping,
            drawing: FontData::new(Blob::new(data), index),
        })
    }
}

/// The fonts that are installed. Every distribution has others, in other places.
#[cfg(not(any(windows, target_os = "macos")))]
mod installed {
    use sanderling_installed_fonts::{Font, Installed, Wish};

    use super::Candidate;

    const WISH: Wish = Wish {
        families: &["system-ui", "sans-serif"],
        character: None,
        language: None,
        color: false,
    };

    /// The one that the desktop uses.
    pub fn first() -> Option<Candidate> {
        Installed::get().best(WISH).map(candidate)
    }

    /// Those that have characters that no earlier one has. This looks into all fonts, which takes
    /// a while.
    pub fn all() -> Vec<Candidate> {
        Installed::get()
            .all(WISH)
            .into_iter()
            .map(candidate)
            .collect()
    }

    fn candidate(font: Font) -> Candidate {
        Candidate {
            named_instance: font.named_instance(),
            ..Candidate::new(font.path().into(), font.face().into(), font.has_colors())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places() {
        let mut fonts = Fonts::new();
        let text = "brave.com/é";
        let line = fonts.line(text, 13.0);
        assert!(line.width > 30.0);
        assert_eq!(line.x(0), 0.0);
        assert_eq!(line.x(text.len()), line.width);
        for (position, _) in text.char_indices() {
            assert_eq!(line.position(line.x(position) + 0.1, text.len()), position);
        }
        assert_eq!(line.position(1000.0, text.len()), text.len());
    }

    #[test]
    fn headings_have_their_own_font() {
        let (mut heading, mut plain) = (Fonts::heading(), Fonts::new());
        let text = "How are you doing today?";
        let line = heading.line(text, 60.0);
        assert!(matches!(heading.candidates[0].face, Some(Some(_))));
        assert!(line.runs.len() == 1 && line.width != plain.line(text, 60.0).width);
        let (width, count) = (line.width, text.len() as f32);
        assert!((line.spaced(-1.0).width - (width - count)).abs() < 0.01);
    }

    #[test]
    fn other_scripts() {
        let mut fonts = Fonts::new();
        for text in [
            "",
            "日本語 ページ",
            "עברית ABC 12",
            "👩‍🚀 ok ☀️",
            "\u{10ffff}",
        ] {
            let line = fonts.line(text, 13.0);
            assert_eq!(text.is_empty(), line.runs.is_empty(), "{text}");
            assert!(line.width.is_finite());
        }
        // Reading starts at the right.
        let line = fonts.line("אב", 13.0);
        assert!(line.x(0) > line.x(2));
    }
}
