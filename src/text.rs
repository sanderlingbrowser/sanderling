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
}

/// A font that may be used.
struct Candidate {
    file: PathBuf,
    /// Which one it is in a file with several.
    index: u32,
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
    /// Placed from the start of the line, on its baseline.
    pub glyphs: Vec<Glyph>,
}

/// A line of text that is ready to be drawn.
#[derive(Default)]
pub struct Line {
    pub runs: Vec<Run>,
    pub width: f32,
    /// Where each character starts: its position in the text, and on the line.
    places: Vec<(usize, f32)>,
}

impl Line {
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
                    .any(|known| known.file == candidate.file && known.index == candidate.index);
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
        let mut line = Line::default();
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
            .get_or_insert_with(|| open(&candidate.file, candidate.index))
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
            is_emoji,
            face: None,
        }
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

fn open(file: &Path, index: u32) -> Option<Face> {
    let file = File::open(file).ok()?;
    // SAFETY: the system's font files do not change while programs use them. Servo does the same.
    let data = Arc::new(unsafe { Mmap::map(&file) }.ok()?);
    let shared: Arc<dyn AsRef<[u8]> + Send + Sync> = data.clone();
    Some(Face {
        shaping: Font::new(shared.clone(), index)?,
        drawing: FontData::new(Blob::new(shared), index),
    })
}

/// The fonts that Fontconfig knows. Every distribution has others, in other places.
#[cfg(not(any(windows, target_os = "macos")))]
mod installed {
    use std::ffi::{CStr, OsStr, c_int};
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::ptr;

    use fontconfig_sys::constants::{FC_COLOR, FC_FILE, FC_FONTFORMAT, FC_INDEX};
    use fontconfig_sys::*;

    use super::Candidate;

    /// The one that the desktop uses.
    pub fn first() -> Option<Candidate> {
        // SAFETY: `pattern` and what is found are only used before they are freed.
        unsafe {
            let pattern = pattern()?;
            let mut result = 0;
            let found = FcFontMatch(ptr::null_mut(), pattern, &mut result);
            FcPatternDestroy(pattern);
            if found.is_null() {
                return None;
            }
            let candidate = candidate(found);
            FcPatternDestroy(found);
            candidate
        }
    }

    /// Those that have characters that no earlier one has. This looks into all fonts, which takes
    /// a while.
    pub fn all() -> Vec<Candidate> {
        // SAFETY: as above.
        unsafe {
            let Some(pattern) = pattern() else {
                return Vec::new();
            };
            let mut result = 0;
            let found = FcFontSort(ptr::null_mut(), pattern, 1, ptr::null_mut(), &mut result);
            FcPatternDestroy(pattern);
            if found.is_null() {
                return Vec::new();
            }
            let candidates = (0..(*found).nfont as usize)
                .filter_map(|index| candidate(*(*found).fonts.add(index)))
                .collect();
            FcFontSetDestroy(found);
            candidates
        }
    }

    /// SAFETY: the caller has to free it.
    unsafe fn pattern() -> Option<*mut FcPattern> {
        unsafe {
            let pattern = FcNameParse(c"system-ui,sans-serif".as_ptr().cast());
            if pattern.is_null() {
                return None;
            }
            FcConfigSubstitute(ptr::null_mut(), pattern, FcMatchPattern);
            FcDefaultSubstitute(pattern);
            Some(pattern)
        }
    }

    /// SAFETY: the pattern must exist.
    unsafe fn candidate(font: *mut FcPattern) -> Option<Candidate> {
        // SAFETY: the texts belong to the pattern, and end with a zero.
        unsafe {
            let text = |name: &CStr| {
                let mut text = ptr::null_mut();
                let result = FcPatternGetString(font, name.as_ptr(), 0, &mut text);
                (result == FcResultMatch).then(|| CStr::from_ptr(text.cast()))
            };
            // The rest are bitmaps and other old kinds.
            if !matches!(text(FC_FONTFORMAT)?.to_bytes(), b"TrueType" | b"CFF") {
                return None;
            }
            let file = PathBuf::from(OsStr::from_bytes(text(FC_FILE)?.to_bytes()));
            let (mut index, mut has_colors): (c_int, FcBool) = (0, 0);
            FcPatternGetInteger(font, FC_INDEX.as_ptr(), 0, &mut index);
            FcPatternGetBool(font, FC_COLOR.as_ptr(), 0, &mut has_colors);
            // The upper half says which style of a variable font it is.
            Some(Candidate::new(file, index as u32 & 0xffff, has_colors != 0))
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
