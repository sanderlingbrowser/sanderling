/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: reads fonts itself, see `design.rs`. Servo asks DirectWrite here, which needs up to
//! 0.4 seconds to open a font in the sandbox. WebRender draws the glyphs with DirectWrite, in the
//! browser's process.

use std::fmt;
use std::sync::Arc;

use app_units::Au;
use euclid::default::{Point2D, Rect, Size2D};
use fonts_traits::{FontData, FontDataAndIndex, LocalFontIdentifier, SkrifaFont};
use log::debug;
use read_fonts::TableProvider;
use skrifa::Tag;
use skrifa::font::{Blob, Font, Variation};
use style::Zero;
use webrender_api::{FontInstanceFlags, FontVariation};

use super::design::{self, DesignMetrics};
use crate::font::{FontTableMethods, FractionalPixel};
use crate::{FontIdentifier, FontMetrics, GlyphId, PlatformFontMethods};

// 1em = 12pt = 16px, assuming 72 points per inch and 96 px per inch
fn pt_to_px(pt: f64) -> f64 {
    pt / 72. * 96.
}
fn em_to_px(em: f64) -> f64 {
    em * 16.
}
fn au_from_em(em: f64) -> Au {
    Au::from_f64_px(em_to_px(em))
}
fn au_from_pt(pt: f64) -> Au {
    Au::from_f64_px(pt_to_px(pt))
}

#[derive(Debug)]
pub struct FontTable {
    data: FontDataAndIndex,
    tag: Tag,
}

impl FontTableMethods for FontTable {
    fn buffer(&self) -> &[u8] {
        let table = self
            .data
            .font_ref()
            .ok()
            .and_then(|font| font.table_data(self.tag));
        table.map_or(&[], |table| table.as_bytes())
    }
}

pub struct PlatformFont {
    font: Font,
    data_and_index: FontDataAndIndex,
    design_metrics: DesignMetrics,
    synthetic_bold: bool,
    em_size: f32,
    du_to_px: f32,
    scaled_du_to_px: f32,
    variations: Vec<FontVariation>,
}

impl fmt::Debug for PlatformFont {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("PlatformFont")
            .field("em_size", &self.em_size)
            .field("variations", &self.variations)
            .finish_non_exhaustive()
    }
}

impl PlatformFont {
    fn new(data_and_index: FontDataAndIndex, pt_size: Option<Au>) -> Result<Self, &'static str> {
        let blob = Blob::Shared(Arc::new(data_and_index.data.clone()));
        let font = Font::new(blob, data_and_index.index).ok_or("Could not read the font")?;
        // DirectWrite does not open such a font, so WebRender could not draw it.
        if font.tables().maxp().is_err() {
            return Err("The font does not say how many glyphs it has");
        }
        Ok(Self::with_font(
            font,
            data_and_index,
            pt_size.unwrap_or(au_from_pt(12.)).to_f32_px() / 16.,
            vec![],
        ))
    }

    fn with_font(
        font: Font,
        data_and_index: FontDataAndIndex,
        em_size: f32,
        variations: Vec<FontVariation>,
    ) -> Self {
        let design_metrics = DesignMetrics::of(&font);
        let design_units_per_pixel = design_metrics.units_per_em as f32 / 16.;
        Self {
            font,
            data_and_index,
            design_metrics,
            synthetic_bold: false,
            em_size,
            du_to_px: 1. / design_units_per_pixel,
            scaled_du_to_px: em_size / design_units_per_pixel,
            variations,
        }
    }
}

impl PlatformFontMethods for PlatformFont {
    fn new_from_data(
        _font_identifier: FontIdentifier,
        data: &FontData,
        pt_size: Option<Au>,
    ) -> Result<Self, &'static str> {
        let data = data.clone();
        Self::new(FontDataAndIndex { data, index: 0 }, pt_size)
    }

    fn new_from_local_font_identifier(
        font_identifier: LocalFontIdentifier,
        pt_size: Option<Au>,
    ) -> Result<PlatformFont, &'static str> {
        // A process that cannot open files gets the font from the browser.
        let data = font_identifier.load().ok_or("Could not find the font")?;
        let font = Self::new(data.font, pt_size)?;
        if data.variations.is_empty() {
            return Ok(font);
        }
        font.copy_with_variations(&data.variations)
    }

    fn copy_with_variations(self, variations: &[FontVariation]) -> Result<Self, &'static str> {
        // Only what the font has counts, within its range.
        let variations: Vec<_> = self
            .font
            .axes()
            .iter()
            .map(|axis| {
                let tag = u32::from_be_bytes(axis.tag().to_be_bytes());
                let asked = variations.iter().find(|variation| variation.tag == tag);
                FontVariation {
                    tag,
                    value: asked
                        .map_or(axis.default_value(), |variation| variation.value)
                        .min(axis.max_value())
                        .max(axis.min_value()),
                }
            })
            .collect();
        let settings = variations.iter().map(|variation| Variation {
            tag: Tag::from_u32(variation.tag),
            value: variation.value,
        });
        let font = self.font.instance_builder().variations(settings).build();
        Ok(Self::with_font(
            font,
            self.data_and_index,
            self.em_size,
            variations,
        ))
    }

    fn copy_with_synthetic_bold(mut self) -> Result<Self, &'static str> {
        self.synthetic_bold = true;
        Ok(self)
    }

    fn glyph_index(&self, codepoint: char) -> Option<GlyphId> {
        design::glyph_index(&self.font, codepoint)
    }

    fn glyph_h_advance(&self, glyph: GlyphId) -> Option<FractionalPixel> {
        if glyph == 0 {
            return None;
        }
        let mut advance = design::advance(&self.font, glyph)?;
        if self.synthetic_bold {
            advance += design::bold_strength(&self.font, glyph);
        }
        Some((advance as f32 * self.scaled_du_to_px) as FractionalPixel)
    }

    fn metrics(&self) -> FontMetrics {
        let dm = &self.design_metrics;

        let au_from_du = |du: i32| -> Au { Au::from_f32_px(du as f32 * self.du_to_px) };
        let au_from_du_s = |du: i32| -> Au { Au::from_f32_px(du as f32 * self.scaled_du_to_px) };

        // anything that we calculate and don't just pull out of self.face.metrics
        // is pulled out here for clarity
        let leading = dm.line_gap;
        let line_height = dm.ascent + dm.descent + leading;

        let zero_horizontal_advance = self
            .glyph_index('0')
            .and_then(|idx| self.glyph_h_advance(idx))
            .map(Au::from_f64_px);
        let ic_horizontal_advance = self
            .glyph_index('\u{6C34}')
            .and_then(|idx| self.glyph_h_advance(idx))
            .map(Au::from_f64_px);

        // TODO: These should be retrieved from the OS/2 table if possible and then
        // fall back to measuring 'x' if that is not available.
        let average_advance = Au::zero();
        let max_advance = Au::zero();

        let space_advance = self
            .glyph_index(' ')
            .and_then(|index| self.glyph_h_advance(index))
            .map(Au::from_f64_px)
            .unwrap_or(average_advance);

        let metrics = FontMetrics {
            underline_size: au_from_du(dm.underline_thickness),
            underline_offset: au_from_du_s(dm.underline_position),
            strikeout_size: au_from_du(dm.strikethrough_thickness),
            strikeout_offset: au_from_du_s(dm.strikethrough_position),
            leading: au_from_du_s(leading),
            x_height: au_from_du_s(dm.x_height),
            em_size: au_from_em(self.em_size as f64),
            ascent: au_from_du_s(dm.ascent),
            descent: au_from_du_s(dm.descent),
            max_advance,
            average_advance,
            line_gap: au_from_du_s(line_height),
            zero_horizontal_advance,
            ic_horizontal_advance,
            space_advance,
            square_glyph: None,
        };
        debug!("Font metrics (@{} pt): {:?}", self.em_size * 12., metrics);
        metrics
    }

    fn table_for_tag(&self, tag: Tag) -> Option<FontTable> {
        self.data_and_index.font_ref().ok()?.table_data(tag)?;
        Some(FontTable {
            data: self.data_and_index.clone(),
            tag,
        })
    }

    fn webrender_font_instance_flags(&self) -> FontInstanceFlags {
        let mut flags = FontInstanceFlags::SUBPIXEL_POSITION;

        // TODO: Add support for synthetic italics.
        // <https://github.com/servo/servo/issues/39637>
        if self.synthetic_bold {
            flags |= FontInstanceFlags::SYNTHETIC_BOLD;
        }

        flags
    }

    fn typographic_bounds(&self, glyph_id: GlyphId) -> Rect<f32> {
        let Some([x, y, width, height]) = design::bounds(&self.font, glyph_id) else {
            return Rect::zero();
        };
        // Sanderling: Servo gives the font's own units here, not pixels.
        Rect::new(Point2D::new(x, y), Size2D::new(width, height)) * self.scaled_du_to_px
    }

    fn variations(&self) -> &[FontVariation] {
        &self.variations
    }

    fn create_skrifa_font(&self) -> Option<Arc<SkrifaFont>> {
        SkrifaFont::new(
            Blob::Shared(Arc::new(self.data_and_index.data.clone())),
            self.data_and_index.index,
        )
    }
}
