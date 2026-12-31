/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;
use std::iter::Zip;
use std::slice::Iter as SliceIter;
use std::sync::Arc;

use app_units::Au;
use euclid::default::Point2D;
use fonts_traits::SkrifaFont;
use harfrust::{
    Advances, Buffer, ClusterLevel, Feature, GlyphInfo as HarfrustGlyphInfo, GlyphPosition,
    Language, NominalGlyphs, Script, ShapeOptions, ShapePlan, ShapePlanKey, ShaperFont, Tag,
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
    // Sanderling: Iterate zipped glyph info/position slices directly to avoid per-glyph
    // `Option::expect` and triple bounds checks inside `Iterator::next`.
    iter: Zip<SliceIter<'a, HarfrustGlyphInfo>, SliceIter<'a, GlyphPosition>>,
    y_position: Au,
}

impl ShapedGlyphIterator<'_> {
    #[cold]
    #[inline(never)]
    fn compute_offset(&mut self, pos_info: &GlyphPosition) -> Option<Point2D<Au>> {
        let x_offset = Au::from_f64_px(Shaper::fixed_to_float(pos_info.x_offset));
        let y_offset = Au::from_f64_px(Shaper::fixed_to_float(pos_info.y_offset));
        let y_advance = Au::from_f64_px(Shaper::fixed_to_float(pos_info.y_advance));

        if x_offset.is_zero() && y_offset.is_zero() && y_advance.is_zero() {
            None
        } else {
            // adjust the pen..
            if y_advance > Au::zero() {
                self.y_position -= y_advance;
            }

            Some(Point2D::new(x_offset, self.y_position - y_offset))
        }
    }
}

impl Iterator for ShapedGlyphIterator<'_> {
    type Item = ShapedGlyph;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let (glyph_info, pos_info) = self.iter.next()?;
        let x_advance = Au::from_f64_px(Shaper::fixed_to_float(pos_info.x_advance));

        // Sanderling: Fast-check the raw integer offsets/y_advance before doing three
        // float-to-Au conversions that are zero on >99.9% of Latin glyphs.
        let offset = if (pos_info.x_offset | pos_info.y_offset | pos_info.y_advance) == 0 {
            None
        } else {
            self.compute_offset(pos_info)
        };

        Some(ShapedGlyph {
            glyph_id: glyph_info.glyph_id,
            string_byte_offset: glyph_info.cluster as usize,
            advance: x_advance,
            offset,
        })
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.iter.size_hint()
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
        let buffer = self.buffer();
        ShapedGlyphIterator {
            iter: buffer.glyph_infos().iter().zip(buffer.glyph_positions().iter()),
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
        let direction = if options.flags.contains(ShapingFlags::RTL_FLAG) {
            harfrust::Direction::RightToLeft
        } else {
            harfrust::Direction::LeftToRight
        };
        let script_tag = Tag::from_u32(unicode_script_to_iso15924_tag(options.script));
        let script = Script::from_iso15924_tag(script_tag);
        let language = match options.language_override {
            Some(language_override) => Language::from_tag(language_override),
            None if options.language.as_str().is_empty() => None,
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

        HarfrustGlyphShapingResult { data: Some(buffer) }
    }

    #[allow(dead_code)]
    pub(crate) fn shape_text(
        &self,
        font: &Font,
        text: &str,
        options: &ShapingOptions,
        font_features: &[(Tag, u32)],
    ) -> ShapedText {
        let shaped_data = self.shaped_glyph_data(font, text, options, font_features);

        // Sanderling: Direct 1:1 ASCII LTR fast path skips UTF-8 `char_indices` decoding and
        // `ShapedGlyphIterator` dispatch when no ligatures or multi-glyph clusters occurred.
        if text.is_ascii() {
            let buffer = shaped_data.buffer();
            let infos = buffer.glyph_infos();
            let positions = buffer.glyph_positions();
            let bytes = text.as_bytes();
            if infos.len() == bytes.len() && positions.len() == bytes.len() {
                let mut glyph_store = ShapedText::new(bytes.len(), false);
                let mut y_position = Au::zero();
                let letter_spacing = options.letter_spacing;
                let word_spacing = options.word_spacing;
                let mut one_to_one = true;

                for (i, ((&byte, info), pos)) in bytes
                    .iter()
                    .zip(infos.iter())
                    .zip(positions.iter())
                    .enumerate()
                {
                    if info.cluster as usize != i {
                        one_to_one = false;
                        break;
                    }
                    let mut advance =
                        Au::from_f64_px(Shaper::fixed_to_float(pos.x_advance)) + letter_spacing;
                    if byte == b' ' {
                        advance += word_spacing;
                    }
                    let offset = if (pos.x_offset | pos.y_offset | pos.y_advance) == 0 {
                        None
                    } else {
                        let x_offset = Au::from_f64_px(Shaper::fixed_to_float(pos.x_offset));
                        let y_offset = Au::from_f64_px(Shaper::fixed_to_float(pos.y_offset));
                        let y_advance = Au::from_f64_px(Shaper::fixed_to_float(pos.y_advance));
                        if x_offset.is_zero() && y_offset.is_zero() && y_advance.is_zero() {
                            None
                        } else {
                            if y_advance > Au::zero() {
                                y_position -= y_advance;
                            }
                            Some(Point2D::new(x_offset, y_position - y_offset))
                        }
                    };
                    let shaped_glyph = ShapedGlyph {
                        glyph_id: info.glyph_id,
                        string_byte_offset: i,
                        advance,
                        offset,
                    };
                    glyph_store.add_glyph(byte as char, &shaped_glyph);
                }

                if one_to_one {
                    return glyph_store;
                }
            }
        }

        ShapedText::with_shaped_glyph_data(text, options, &shaped_data)
    }

    #[inline]
    fn float_to_fixed(f: f64) -> i32 {
        float_to_fixed(16, f)
    }

    #[inline]
    fn fixed_to_float(i: i32) -> f64 {
        fixed_to_float(16, i)
    }
}

struct FontFuncs<'a> {
    font: &'a Font,
}

impl harfrust::FontFuncs for FontFuncs<'_> {
    /// Nominal character-to-glyph mapping callback.
    #[inline]
    fn nominal_glyph(&self, _font: &ShaperFont, c: u32) -> Option<GlyphId> {
        self.font.glyph_index(char::from_u32(c)?).map(GlyphId::new)
    }

    /// Sanderling: Batch character-to-glyph mapping avoids per-character virtual dispatch
    /// inside HarfRust and lets LLVM inline `Font::glyph_index`'s lock-free fast path.
    fn nominal_glyphs(&self, _font: &ShaperFont, glyphs: NominalGlyphs<'_>) -> usize {
        let mut done = 0;
        for (codepoint, glyph) in glyphs {
            let Some(ch) = char::from_u32(codepoint) else {
                break;
            };
            match self.font.glyph_index(ch) {
                Some(gid) => *glyph = GlyphId::new(gid),
                None => break,
            }
            done += 1;
        }
        done
    }

    /// Horizontal advance callback.
    ///
    /// See "Metrics scaling" in the [trait-level docs](FontFuncs) for details
    /// on what value this method should return.
    #[inline]
    fn glyph_h_advance(&self, _font: &ShaperFont, glyph: GlyphId) -> i32 {
        Shaper::float_to_fixed(self.font.glyph_h_advance(glyph.to_u32()))
    }

    /// Sanderling: Batch horizontal-advance callback avoids per-glyph virtual dispatch
    /// inside HarfRust and lets LLVM inline `Font::glyph_h_advance`'s lock-free fast path.
    fn glyph_h_advances(&self, _font: &ShaperFont, advances: Advances<'_>) {
        for (glyph, advance) in advances {
            *advance = Shaper::float_to_fixed(self.font.glyph_h_advance(glyph.to_u32()));
        }
    }
}
