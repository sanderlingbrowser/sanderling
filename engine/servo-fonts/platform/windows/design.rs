/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: reads the sizes of a font from its file, with the numbers that DirectWrite
//! gives. In the sandbox DirectWrite needs up to 0.4 seconds to open a font, in each process again.
//! `tools/try/fonts` compares this with DirectWrite for all fonts of a computer.
//!
//! Lengths are in units of the font.

use read_fonts::TableProvider;
use read_fonts::types::Tag;
use skrifa::{Font, GlyphId};

/// What DirectWrite has in its `DWRITE_FONT_METRICS`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct DesignMetrics {
    pub units_per_em: i32,
    pub ascent: i32,
    /// Below the baseline, so mostly positive.
    pub descent: i32,
    pub line_gap: i32,
    pub x_height: i32,
    pub underline_position: i32,
    pub underline_thickness: i32,
    pub strikethrough_position: i32,
    pub strikethrough_thickness: i32,
}

impl DesignMetrics {
    pub(crate) fn of(font: &Font) -> Self {
        const USE_TYPOGRAPHIC: u16 = 1 << 7;
        let tables = font.tables();
        // How variable fonts change these lengths.
        let mvar = tables.mvar().ok();
        let changes = mvar
            .as_ref()
            .and_then(|mvar| mvar.at(font.normalized_coords()));
        let change = |tag| {
            let change = changes
                .as_ref()
                .and_then(|changes| changes.get(Tag::new(tag)));
            change.map_or(0, |change| change.to_f32().round() as i32)
        };

        let mut metrics = Self {
            units_per_em: font.units_per_em().into(),
            ..Default::default()
        };
        if let Ok(hhea) = tables.hhea() {
            metrics.ascent = i32::from(hhea.ascender().to_i16()) + change(b"hasc");
            metrics.descent = -i32::from(hhea.descender().to_i16()) - change(b"hdsc");
            metrics.line_gap = i32::from(hhea.line_gap().to_i16()) + change(b"hlgp");
        }
        if let Ok(os2) = tables.os2() {
            if os2.fs_selection().bits() & USE_TYPOGRAPHIC != 0 {
                metrics.ascent = i32::from(os2.s_typo_ascender()) + change(b"hasc");
                metrics.descent = -i32::from(os2.s_typo_descender()) - change(b"hdsc");
                metrics.line_gap = i32::from(os2.s_typo_line_gap()) + change(b"hlgp");
            } else {
                let height = metrics.ascent + metrics.descent + metrics.line_gap;
                metrics.ascent = i32::from(os2.us_win_ascent()) + change(b"hcla");
                metrics.descent = i32::from(os2.us_win_descent()) + change(b"hcld");
                metrics.line_gap = (height - metrics.ascent - metrics.descent).max(0);
            }
            if let Some(height) = os2.sx_height() {
                metrics.x_height = i32::from(height) + change(b"xhgt");
            }
            metrics.strikethrough_position =
                i32::from(os2.y_strikeout_position()) + change(b"stro");
            metrics.strikethrough_thickness = i32::from(os2.y_strikeout_size()) + change(b"strs");
        }
        if metrics.x_height == 0 {
            // Fonts of symbols have a picture there.
            let is_text = !font.charmap().unicode_is_symbol();
            let x = glyph_index(font, 'x').filter(|_| is_text);
            metrics.x_height = match x.and_then(|x| bounds(font, x)) {
                Some([_, low, _, height]) => (low + height).round() as i32,
                None => metrics.units_per_em / 2,
            };
        }
        if let Ok(post) = tables.post() {
            metrics.underline_position =
                i32::from(post.underline_position().to_i16()) + change(b"undo");
            metrics.underline_thickness =
                i32::from(post.underline_thickness().to_i16()) + change(b"unds");
        }
        metrics
    }
}

pub(crate) fn glyph_index(font: &Font, character: char) -> Option<u32> {
    let glyph = font.charmap().map_unicode(character)?.to_u32();
    (glyph != 0).then_some(glyph)
}

pub(crate) fn advance(font: &Font, glyph: u32) -> Option<i32> {
    (glyph < font.num_glyphs())
        .then(|| font.glyph_metrics().h_advance(GlyphId::new(glyph)).round() as i32)
}

/// How much further it is to the next glyph if DirectWrite makes this one bolder. Spaces stay,
/// and so do accents that go over the letter before.
pub(crate) fn bold_strength(font: &Font, glyph: u32) -> i32 {
    if advance(font, glyph).is_none_or(|advance| advance == 0) {
        return 0;
    }
    match bounds(font, glyph) {
        Some([_, _, width, height]) if width > 0.0 || height > 0.0 => {
            (i32::from(font.units_per_em()) + 25) / 50
        },
        _ => 0,
    }
}

/// The left and lower edge of the ink, its width and its height.
pub(crate) fn bounds(font: &Font, glyph: u32) -> Option<[f32; 4]> {
    let extents = font.glyph_metrics().extents(GlyphId::new(glyph))?;
    Some([
        extents.x_bearing,
        extents.y_bearing - extents.height,
        extents.width,
        extents.height,
    ])
}
