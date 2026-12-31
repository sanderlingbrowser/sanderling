/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: measures text without DirectWrite, for processes that get their fonts from the
//! browser.
//!
//! While DirectWrite opens a font, it asks Windows over and over which of its features are on, the
//! more often the larger the `kern` table is. The answers are remembered in a process that may
//! listen for changes, which one in a sandbox may not. There, opening Arial took 25 ms, and Segoe UI
//! 230 ms, once for every size of it.
//!
//! The results are those of DirectWrite, for which there is a test. Fonts with variations and
//! those with outlines of PostScript are left to DirectWrite.

use euclid::default::{Point2D, Rect, Size2D};
use fonts_traits::FontDataAndIndex;
use read_fonts::tables::os2::SelectionFlags;
use read_fonts::types::Tag;
use read_fonts::{FontRef, TableProvider};
use skrifa::GlyphId;
use skrifa::MetadataProvider;
use skrifa::charmap::MappingIndex;
use skrifa::instance::{LocationRef, Size};

/// Measurements of a whole font, in its own units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct DesignMetrics {
    pub units_per_em: u16,
    pub ascent: i32,
    /// Positive if it is below the baseline.
    pub descent: i32,
    pub line_gap: i32,
    pub x_height: i32,
    pub underline_position: i32,
    pub underline_thickness: i32,
    pub strikethrough_position: i32,
    pub strikethrough_thickness: i32,
}

#[derive(Debug)]
pub(super) struct FontReader {
    font: FontDataAndIndex,
    characters: MappingIndex,
    metrics: DesignMetrics,
}

impl FontReader {
    /// `None` if this font needs DirectWrite.
    pub(super) fn new(font: FontDataAndIndex) -> Option<Self> {
        let font_ref = font.font_ref().ok()?;
        let has = |tag: &[u8; 4]| font_ref.table_data(Tag::new(tag)).is_some();
        if !has(b"glyf") || !has(b"loca") || !has(b"hmtx") || !has(b"cmap") || has(b"fvar") {
            return None;
        }
        let characters = MappingIndex::new(&font_ref);
        let metrics = design_metrics(&font_ref, &characters)?;
        Some(Self {
            characters,
            metrics,
            font,
        })
    }

    pub(super) fn font(&self) -> &FontDataAndIndex {
        &self.font
    }

    pub(super) fn metrics(&self) -> &DesignMetrics {
        &self.metrics
    }

    /// The glyph of a character, or 0.
    pub(super) fn glyph_index(&self, character: char) -> u32 {
        let Ok(font) = self.font.font_ref() else {
            return 0;
        };
        self.characters
            .charmap(&font)
            .map(character)
            .map_or(0, |glyph| glyph.to_u32())
    }

    pub(super) fn advance_width(&self, glyph: u32) -> Option<u16> {
        self.font.font_ref().ok()?.hmtx().ok()?.advance(glyph.into())
    }

    /// The box around a glyph, with the y axis up. It begins where the font says that it does,
    /// which can be another place than that of the outline.
    pub(super) fn bounds(&self, glyph: u32) -> Option<Rect<f32>> {
        let font = self.font.font_ref().ok()?;
        let bounds = outline_bounds(&font, glyph.into())?;
        let left = font.hmtx().ok()?.side_bearing(glyph.into())?;
        Some(Rect::new(
            Point2D::new(f32::from(left), bounds.y_min),
            Size2D::new(bounds.x_max - bounds.x_min, bounds.y_max - bounds.y_min),
        ))
    }

    pub(super) fn table(&self, tag: Tag) -> Option<Vec<u8>> {
        let font = self.font.font_ref().ok()?;
        Some(font.table_data(tag)?.as_bytes().to_vec())
    }
}

fn outline_bounds(font: &FontRef, glyph: GlyphId) -> Option<skrifa::metrics::BoundingBox> {
    font.glyph_metrics(Size::unscaled(), LocationRef::default())
        .bounds(glyph)
}

fn design_metrics(font: &FontRef, characters: &MappingIndex) -> Option<DesignMetrics> {
    let units_per_em = font.head().ok()?.units_per_em();
    if units_per_em == 0 {
        return None;
    }
    let hhea = font.hhea().ok()?;
    let post = font.post().ok()?;
    let os2 = font.os2().ok();

    let ascender = i32::from(hhea.ascender().to_i16());
    let descender = i32::from(hhea.descender().to_i16());
    let line_gap = i32::from(hhea.line_gap().to_i16());
    let (ascent, descent, line_gap) = match &os2 {
        Some(os2) if os2.fs_selection().contains(SelectionFlags::USE_TYPO_METRICS) => (
            i32::from(os2.s_typo_ascender()),
            -i32::from(os2.s_typo_descender()),
            i32::from(os2.s_typo_line_gap()),
        ),
        Some(os2) => {
            let ascent = i32::from(os2.us_win_ascent());
            let descent = i32::from(os2.us_win_descent());
            // What the heights of Windows already have more than the others is not added again.
            let more = (ascent + descent) - (ascender - descender);
            (ascent, descent, (line_gap - more).max(0))
        },
        None => (ascender, -descender, line_gap),
    };

    let x_height = os2
        .as_ref()
        .and_then(|os2| os2.sx_height())
        .filter(|height| *height != 0)
        .map(i32::from)
        .or_else(|| {
            let characters = characters.charmap(font);
            // An "x" of a symbol font can be any symbol.
            if characters.is_symbol() {
                return None;
            }
            Some(outline_bounds(font, characters.map('x')?)?.y_max as i32)
        })
        .unwrap_or(i32::from(units_per_em / 2));

    let or_default = |thickness: i16, default| match thickness {
        0 => default,
        thickness => i32::from(thickness),
    };
    let underline_thickness = or_default(
        post.underline_thickness().to_i16(),
        i32::from(units_per_em / 14),
    );
    Some(DesignMetrics {
        units_per_em,
        ascent,
        descent,
        line_gap,
        x_height,
        underline_position: i32::from(post.underline_position().to_i16()),
        underline_thickness,
        strikethrough_position: os2
            .as_ref()
            .map_or(0, |os2| i32::from(os2.y_strikeout_position())),
        strikethrough_thickness: os2.as_ref().map_or(underline_thickness, |os2| {
            or_default(os2.y_strikeout_size(), underline_thickness)
        }),
    })
}
