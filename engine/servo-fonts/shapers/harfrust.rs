/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;
use std::sync::Arc;

use app_units::Au;
use euclid::default::Point2D;
use fonts_traits::SkrifaFont;
use harfrust::{
    Buffer, ClusterLevel, Feature, Language, Script, ShapeOptions, ShapePlan, ShapePlanKey,
    ShaperFont, Tag,
};
use num_traits::Zero as _;
use read_fonts::types::GlyphId;
use smallvec::SmallVec;

use super::{GlyphShapingResult, unicode_script_to_iso15924_tag};
use crate::{
    Font, ShapedGlyph, ShapedText, ShapingFlags, ShapingOptions, fixed_to_float, float_to_fixed,
};

/// Sanderling: Upper bound on glyph count for retaining a shaped `harfrust::Buffer` in the
/// thread-local pool so an unusually long one-off text run does not pin a large allocation.
const MAX_POOLED_BUFFER_GLYPHS: usize = 4096;

thread_local! {
    /// Sanderling: Reusable per-thread `harfrust::Buffer` avoiding repeated `info`/`pos`
    /// heap allocations across shaping calls.
    static HARFRUST_BUFFER: RefCell<Option<Buffer>> = const { RefCell::new(None) };
}

pub(crate) struct HarfrustGlyphShapingResult {
    // Sanderling: Stored in `Option` so `Drop` can clear and recycle the buffer back into
    // `HARFRUST_BUFFER` once glyph extraction finishes.
    data: Option<Buffer>,
    is_upright: bool,
}

impl HarfrustGlyphShapingResult {
    #[inline]
    fn buffer(&self) -> &Buffer {
        self.data
            .as_ref()
            .expect("HarfRust buffer is present until Drop")
    }
}

impl Drop for HarfrustGlyphShapingResult {
    fn drop(&mut self) {
        if let Some(mut buffer) = self.data.take() &&
            buffer.len() <= MAX_POOLED_BUFFER_GLYPHS
        {
            buffer.clear();
            let _ = HARFRUST_BUFFER.try_with(|cell| {
                if let Ok(mut slot) = cell.try_borrow_mut() {
                    *slot = Some(buffer);
                }
            });
        }
    }
}

struct ShapedGlyphIterator<'a> {
    shaped_glyph_data: &'a HarfrustGlyphShapingResult,
    current_glyph_offset: usize,
    y_position: Au,
}

/// Sanderling: the same as `Au::from_f64_px` for pixels with 16 bits behind the point, without
/// calling a function to round.
#[inline]
fn fixed_to_au(pixels: i32) -> Au {
    let units = i64::from(pixels) * i64::from(app_units::AU_PER_PX);
    let rounded = (units.abs() + 0x8000) >> 16;
    Au::new((rounded * units.signum()) as i32)
}

impl<'a> Iterator for ShapedGlyphIterator<'a> {
    type Item = ShapedGlyph;

    fn next(&mut self) -> Option<Self::Item> {
        if self.current_glyph_offset >= self.shaped_glyph_data.len() {
            return None;
        }

        // Increment current_glyph_offset before the potential early returns
        // when accessing the glyph info below
        let offset = self.current_glyph_offset;
        self.current_glyph_offset += 1;

        let buffer = self.shaped_glyph_data.buffer();
        let glyph_info_i = buffer.glyph_infos().get(offset)?;
        let pos_info_i = buffer.glyph_positions().get(offset)?;

        let x_offset = fixed_to_au(pos_info_i.x_offset);
        let y_offset = fixed_to_au(pos_info_i.y_offset);
        let x_advance = fixed_to_au(pos_info_i.x_advance);
        let y_advance = fixed_to_au(pos_info_i.y_advance);

        // Sanderling: the pen goes down the page here, and layout takes the height for the advance.
        if self.shaped_glyph_data.is_upright {
            return Some(ShapedGlyph {
                glyph_id: glyph_info_i.glyph_id,
                string_byte_offset: glyph_info_i.cluster as usize,
                advance: -y_advance,
                offset: Some(Point2D::new(x_offset, -y_offset)),
            });
        }

        let offset = if x_offset.is_zero() && y_offset.is_zero() && y_advance.is_zero() {
            None
        } else {
            // adjust the pen..
            if y_advance > Au::zero() {
                self.y_position -= y_advance;
            }

            Some(Point2D::new(x_offset, self.y_position - y_offset))
        };

        Some(ShapedGlyph {
            glyph_id: glyph_info_i.glyph_id,
            string_byte_offset: glyph_info_i.cluster as usize,
            advance: x_advance,
            offset,
        })
    }
}

impl GlyphShapingResult for HarfrustGlyphShapingResult {
    fn len(&self) -> usize {
        self.buffer().len()
    }

    fn is_rtl(&self) -> bool {
        let glyph_infos = self.buffer().glyph_infos();
        if let Some(first) = glyph_infos.first() &&
            let Some(last) = glyph_infos.last()
        {
            last.cluster < first.cluster
        } else {
            false
        }
    }

    fn iter(&self) -> impl Iterator<Item = ShapedGlyph> {
        ShapedGlyphIterator {
            shaped_glyph_data: self,
            current_glyph_offset: 0,
            y_position: Au::zero(),
        }
    }
}

pub(crate) struct Shaper {
    /// The `skrifa::Font` instance to use for this [`Shaper`].
    skrifa_font: Arc<SkrifaFont>,
    /// Point per em (i.e. the font size).
    ppem: f64,
}

impl Shaper {
    pub(crate) fn new(font: &Font) -> Self {
        Self {
            // Set points-per-em. If zero, performs no hinting in that direction.
            ppem: font.descriptor.pt_size.to_f64_px(),
            skrifa_font: font.skrifa_font().clone(),
        }
    }
}

impl Shaper {
    pub(crate) fn shaped_glyph_data(
        &self,
        font: &Font,
        text: &str,
        options: &crate::ShapingOptions,
        font_features: &[(Tag, u32)],
    ) -> HarfrustGlyphShapingResult {
        let is_upright = options.flags.contains(ShapingFlags::UPRIGHT_FLAG);
        let direction = if is_upright {
            harfrust::Direction::TopToBottom
        } else if options.flags.contains(ShapingFlags::RTL_FLAG) {
            harfrust::Direction::RightToLeft
        } else {
            harfrust::Direction::LeftToRight
        };
        let script_tag = Tag::from_u32(unicode_script_to_iso15924_tag(options.script));
        let script = Script::from_iso15924_tag(script_tag);
        let language = match options.language_override {
            Some(language_override) => Language::from_tag(language_override),
            None => options.language.as_str().parse::<Language>().ok(),
        };
        // Sanderling: Keep small OpenType feature lists inline on the stack.
        let features: SmallVec<[Feature; 8]> = font_features
            .iter()
            .map(|(tag, value)| Feature::new(*tag, *value, ..))
            .collect();

        let shape_plan_key = ShapePlanKey::new(&self.skrifa_font, script, direction)
            .language(language.as_ref())
            .features(&features);
        let shape_plan = self.skrifa_font.shape_plan(shape_plan_key, || {
            ShapePlan::new(
                &self.skrifa_font,
                direction,
                script,
                language.as_ref(),
                &features,
            )
        });

        // Sanderling: Reuse the thread-local `harfrust::Buffer` across shaping calls.
        let mut buffer = HARFRUST_BUFFER
            .with(|cell| cell.borrow_mut().take())
            .unwrap_or_else(Buffer::new);
        buffer.set_cluster_level(ClusterLevel::MonotoneCharacters);
        buffer.set_direction(direction);
        buffer.set_script(script);
        buffer.set_language(language);
        buffer.push_str(text);

        let font_funcs = FontFuncs { font };
        let shaper_font = ShaperFont::new(&self.skrifa_font)
            .with_scale(Shaper::float_to_fixed(self.ppem))
            .with_font_funcs(Some(&font_funcs));

        harfrust::shape(
            &shaper_font,
            &mut buffer,
            ShapeOptions::new()
                .features(&features)
                .plan(Some(shape_plan.as_ref())),
        )
        .expect("Error shaping text with HarfRust");

        HarfrustGlyphShapingResult {
            data: Some(buffer),
            is_upright,
        }
    }

    #[allow(dead_code)]
    pub(crate) fn shape_text(
        &self,
        font: &Font,
        text: &str,
        options: &ShapingOptions,
        font_features: &[(Tag, u32)],
    ) -> ShapedText {
        ShapedText::with_shaped_glyph_data(
            text,
            options,
            &self.shaped_glyph_data(font, text, options, font_features),
        )
    }

    fn float_to_fixed(f: f64) -> i32 {
        float_to_fixed(16, f)
    }

    fn fixed_to_float(i: i32) -> f64 {
        fixed_to_float(16, i)
    }
}

struct FontFuncs<'a> {
    font: &'a Font,
}

impl FontFuncs<'_> {
    fn em(&self) -> f64 {
        self.font.descriptor.pt_size.to_f64_px()
    }

    /// Sanderling: in some fonts, the vertical metrics make no sense, such as no height at all or a
    /// top far above the letter (WenQuanYi Zen Hei, common on Linux). The letters would be drawn on
    /// top of each other.
    fn has_wrong_vertical_metrics(&self, font: &ShaperFont, glyph: GlyphId) -> bool {
        use harfrust::FontFuncs;
        let has_height = font.default_glyph_v_advance(glyph) != 0;
        let highest_top = Shaper::float_to_fixed(1.25 * self.em());
        !has_height && self.glyph_h_advance(font, glyph) != 0 ||
            has_height && font.default_glyph_v_origin(glyph).1 > highest_top
    }
}

impl harfrust::FontFuncs for FontFuncs<'_> {
    /// Nominal character-to-glyph mapping callback.
    fn nominal_glyph(&self, _font: &ShaperFont, c: u32) -> Option<GlyphId> {
        self.font.glyph_index(char::from_u32(c)?).map(GlyphId::new)
    }

    /// Horizontal advance callback.
    ///
    /// See "Metrics scaling" in the [trait-level docs](FontFuncs) for details
    /// on what value this method should return.
    fn glyph_h_advance(&self, _font: &ShaperFont, glyph: GlyphId) -> i32 {
        Shaper::float_to_fixed(self.font.glyph_h_advance(glyph.to_u32()))
    }

    fn glyph_v_advance(&self, font: &ShaperFont, glyph: GlyphId) -> i32 {
        if self.has_wrong_vertical_metrics(font, glyph) {
            return Shaper::float_to_fixed(-self.em());
        }
        font.default_glyph_v_advance(glyph)
    }

    fn glyph_v_origin(&self, font: &ShaperFont, glyph: GlyphId) -> (i32, i32) {
        let origin = font.default_glyph_v_origin(glyph);
        if !self.has_wrong_vertical_metrics(font, glyph) {
            return origin;
        }
        // Put the space between ascent and descent into the middle of the square.
        let ascent = self.font.metrics().ascent.to_f64_px();
        let descent = self.font.metrics().descent.to_f64_px();
        let top = ascent - (ascent + descent - self.em()) / 2.0;
        (origin.0, Shaper::float_to_fixed(top))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_to_au_rounds_like_floats() {
        for pixels in (-9_000_000..9_000_000).step_by(7).chain([i32::MIN / 64, i32::MAX / 64]) {
            assert_eq!(
                fixed_to_au(pixels),
                Au::from_f64_px(Shaper::fixed_to_float(pixels)),
                "{pixels}"
            );
        }
    }
}
