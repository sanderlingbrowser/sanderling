/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: what the `MATH` table of a font says about the layout of formulas.
//! <https://learn.microsoft.com/en-us/typography/opentype/spec/math>

use app_units::Au;
use read_fonts::TableProvider;
use read_fonts::tables::math::{GlyphAssembly, Math, PartFlags};
pub use read_fonts::tables::math::{MathConstant, StretchAxis};
use read_fonts::types::{GlyphId as FontGlyphId, GlyphId16};
use style::computed_values::font_variant_position::T as FontVariantPosition;
use style::values::computed::{
    FontFeatureSettings, FontVariantEastAsian, FontVariantLigatures, FontVariantNumeric,
};
use stylo_atoms::Atom;
use unicode_script::Script;

use crate::glyph::GlyphId;
use crate::{Font, ShapingFlags, ShapingOptions};

/// More pieces than this are not put together for one glyph.
const MAX_PIECES: f32 = 1000.;

/// The `MATH` table of a font, for the size that the font has.
pub struct MathTable<'a> {
    font: &'a Font,
    table: Math<'a>,
    /// How many pixels a font unit is.
    scale: f32,
}

/// A glyph that was made longer.
#[derive(Clone, Debug)]
pub struct StretchedGlyph {
    /// The pieces, and how far each is from the left or from the bottom.
    pub pieces: Vec<(GlyphId, f32)>,
    /// How long it is now.
    pub length: f32,
    pub italics_correction: f32,
}

impl Font {
    pub fn math_table(&self) -> Option<MathTable<'_>> {
        let table = self.skrifa_font().tables().math().ok()?;
        let units_per_em = self.skrifa_font().units_per_em();
        (units_per_em != 0).then(|| MathTable {
            font: self,
            table,
            scale: self.descriptor.pt_size.to_f32_px() / f32::from(units_per_em),
        })
    }

    /// The glyph of a character in text from right to left, where a bracket is the other one.
    pub fn glyph_from_right_to_left(&self, character: char) -> Option<GlyphId> {
        let options = ShapingOptions {
            letter_spacing: Au(0),
            word_spacing: Au(0),
            script: Script::Common,
            language: Atom::from(""),
            language_override: None,
            ligatures: FontVariantLigatures::NORMAL,
            numeric: FontVariantNumeric::NORMAL,
            east_asian: FontVariantEastAsian::NORMAL,
            feature_settings: FontFeatureSettings::normal(),
            position: FontVariantPosition::Normal,
            alternates: Default::default(),
            flags: ShapingFlags::RTL_FLAG,
        };
        let text = self.shape_text(character.encode_utf8(&mut [0; 4]), &options);
        text.glyphs().next().map(|glyph| glyph.id())
    }
}

impl MathTable<'_> {
    /// A length in pixels. Not for the percentages, see [`Self::percentage`].
    pub fn constant(&self, constant: MathConstant) -> Option<f32> {
        let constants = self.table.math_constants().ok()?;
        Some(constants.constant(constant) as f32 * self.scale)
    }

    pub fn percentage(&self, constant: MathConstant) -> Option<f32> {
        let constants = self.table.math_constants().ok()?;
        Some(constants.constant(constant) as f32 / 100.)
    }

    /// How much a slanted glyph leans out of its box.
    pub fn italics_correction(&self, glyph: GlyphId) -> f32 {
        self.table
            .math_glyph_info()
            .ok()
            .and_then(|info| info.math_italics_correction_info()?.ok())
            .and_then(|info| info.correction(FontGlyphId::new(glyph)))
            .map_or(0., |correction| correction as f32 * self.scale)
    }

    /// The smallest form of a glyph that is at least as long as `target`, or the longest one there
    /// is. `None` if the font has no other forms of it.
    /// <https://w3c.github.io/mathml-core/#algorithms-for-glyph-stretching>
    pub fn stretch(
        &self,
        glyph: GlyphId,
        axis: StretchAxis,
        target: f32,
    ) -> Option<StretchedGlyph> {
        let variants = self.table.math_variants().ok()?;
        let construction = variants.glyph_construction(FontGlyphId::new(glyph), axis)?;
        let single = |glyph: GlyphId, length: f32| StretchedGlyph {
            pieces: vec![(glyph, 0.)],
            length,
            italics_correction: self.italics_correction(glyph),
        };

        let bounds = self.font.typographic_bounds(glyph);
        let own_length = match axis {
            StretchAxis::Vertical => bounds.size.height,
            StretchAxis::Horizontal => self.font.glyph_h_advance(glyph) as f32,
        };
        if own_length >= target {
            return Some(single(glyph, own_length));
        }

        let mut longest = (glyph, own_length);
        for record in construction.math_glyph_variant_records() {
            let variant = GlyphId::from(record.variant_glyph().to_u16());
            let length = f32::from(record.advance_measurement().to_u16()) * self.scale;
            if length >= target {
                return Some(single(variant, length));
            }
            if length > longest.1 {
                longest = (variant, length);
            }
        }

        let assembled = construction
            .glyph_assembly()
            .and_then(Result::ok)
            .and_then(|assembly| {
                let min_overlap = f32::from(variants.min_connector_overlap().to_u16());
                self.assemble(&assembly, min_overlap, target / self.scale)
            });
        Some(match assembled {
            Some(assembled) if assembled.length >= longest.1 => assembled,
            _ => single(longest.0, longest.1),
        })
    }

    /// Puts pieces together. All lengths are in font units.
    /// <https://w3c.github.io/mathml-core/#the-glyphassembly-table>
    fn assemble(
        &self,
        assembly: &GlyphAssembly,
        min_overlap: f32,
        target: f32,
    ) -> Option<StretchedGlyph> {
        let parts = assembly.part_records();
        let is_extender = |flags: PartFlags| flags.contains(PartFlags::EXTENDER_FLAG);
        let (mut extenders, mut extenders_length) = (0., 0.);
        let (mut others, mut others_length) = (0., 0.);
        for part in parts {
            let length = f32::from(part.full_advance().to_u16());
            if is_extender(part.part_flags()) {
                extenders += 1.;
                extenders_length += length;
            } else {
                others += 1.;
                others_length += length;
            }
        }
        let gain = extenders_length - min_overlap * extenders;
        if extenders == 0. || gain <= 0. {
            return None;
        }

        let missing = target - others_length + min_overlap * (others - 1.);
        let repetitions = (missing / gain)
            .ceil()
            .clamp(0., (MAX_PIECES / extenders).floor());
        let count = others + repetitions * extenders;
        if count < 1. {
            return None;
        }

        let pieces = || {
            parts.iter().flat_map(|part| {
                let repetitions = match is_extender(part.part_flags()) {
                    true => repetitions as usize,
                    false => 1,
                };
                std::iter::repeat_n(part, repetitions)
            })
        };
        let full_length = others_length + repetitions * extenders_length;
        let overlap = if count > 1. {
            let mut overlap = (full_length - target) / (count - 1.);
            let following = pieces().skip(1);
            for (part, next) in pieces().zip(following) {
                overlap = overlap
                    .min(f32::from(part.end_connector_length().to_u16()))
                    .min(f32::from(next.start_connector_length().to_u16()));
            }
            overlap.max(min_overlap)
        } else {
            0.
        };

        let mut position = 0.;
        let pieces = pieces()
            .map(|part| {
                let piece = (
                    GlyphId::from(GlyphId16::to_u16(part.glyph_id())),
                    position * self.scale,
                );
                position += f32::from(part.full_advance().to_u16()) - overlap;
                piece
            })
            .collect();
        Some(StretchedGlyph {
            pieces,
            length: (position + overlap) * self.scale,
            italics_correction: f32::from(assembly.italics_correction().value().to_i16())
                * self.scale,
        })
    }
}
