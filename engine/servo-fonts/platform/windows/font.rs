/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// NOTE: https://www.chromium.org/directwrite-font-proxy has useful
// information for an approach that we'll likely need to take when the
// renderer moves to a sandboxed process.

use std::ffi::c_void;
use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use app_units::Au;
use dwrote::{
    DWRITE_FONT_AXIS_VALUE, DWRITE_FONT_SIMULATIONS_BOLD, DWRITE_FONT_SIMULATIONS_NONE,
    FontCollection, FontFace, FontFile, FontSimulations,
};
use euclid::default::{Point2D, Rect, Size2D};
use fonts_traits::{FontData, FontDataAndIndex, LocalFontIdentifier, SkrifaFont, local_fonts};
use log::debug;
use skrifa::Tag;
use skrifa::font::{Blob, TableFunction};
use style::Zero;
use webrender_api::{FontInstanceFlags, FontVariation};
use winapi::shared::minwindef::{BOOL, FALSE};

use super::font_reader::{DesignMetrics, FontReader};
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

pub struct FontTable {
    data: Vec<u8>,
}

impl FontTableMethods for FontTable {
    fn buffer(&self) -> &[u8] {
        &self.data
    }
}

#[derive(Debug)]
pub struct PlatformFont {
    face: Face,
    em_size: f32,
    du_to_px: f32,
    scaled_du_to_px: f32,
    variations: Vec<FontVariation>,
}

// Based on information from the Skia codebase, it seems that DirectWrite APIs from
// Windows 10 and beyond are thread safe.  If problems arise from this, we can protect the
// platform font with a Mutex.
// See https://source.chromium.org/chromium/chromium/src/+/main:third_party/skia/src/ports/SkScalerContext_win_dw.cpp;l=56;bpv=0;bpt=1.
unsafe impl Sync for PlatformFont {}
unsafe impl Send for PlatformFont {}

/// Sanderling: what a font is measured with.
#[derive(Debug)]
enum Face {
    DirectWrite(Nondebug<FontFace>),
    Reader(FontReader),
}

impl Face {
    fn metrics(&self) -> DesignMetrics {
        let face = match self {
            Face::DirectWrite(face) => face,
            Face::Reader(reader) => return *reader.metrics(),
        };
        let metrics = face.metrics();
        let metrics = metrics.metrics0();
        DesignMetrics {
            units_per_em: metrics.designUnitsPerEm,
            ascent: metrics.ascent.into(),
            descent: metrics.descent.into(),
            line_gap: metrics.lineGap.into(),
            x_height: metrics.xHeight.into(),
            underline_position: metrics.underlinePosition.into(),
            underline_thickness: metrics.underlineThickness.into(),
            strikethrough_position: metrics.strikethroughPosition.into(),
            strikethrough_thickness: metrics.strikethroughThickness.into(),
        }
    }

    fn advance_width(&self, glyph: GlyphId) -> Option<u32> {
        match self {
            Face::DirectWrite(face) => {
                let metrics = face.design_glyph_metrics(&[glyph as u16], false).ok()?;
                Some(metrics.first()?.advanceWidth)
            },
            Face::Reader(reader) => reader.advance_width(glyph).map(u32::from),
        }
    }

    /// The box around a glyph in the units of the font, with the y axis up.
    fn bounds(&self, glyph: GlyphId) -> Option<Rect<f32>> {
        let face = match self {
            Face::DirectWrite(face) => face,
            Face::Reader(reader) => return reader.bounds(glyph),
        };
        let metrics = face.design_glyph_metrics(&[glyph as u16], false).ok()?;
        let metrics = metrics.first()?;
        let advance_width = metrics.advanceWidth as f32;
        let advance_height = metrics.advanceHeight as f32;
        let left_side_bearing = metrics.leftSideBearing as f32;
        let right_side_bearing = metrics.rightSideBearing as f32;
        let top_side_bearing = metrics.topSideBearing as f32;
        let bottom_side_bearing = metrics.bottomSideBearing as f32;
        let vertical_origin_y = metrics.verticalOriginY as f32;
        let y_offset = vertical_origin_y + bottom_side_bearing - advance_height;
        let width = advance_width - (left_side_bearing + right_side_bearing);
        let height = advance_height - (top_side_bearing + bottom_side_bearing);

        Some(Rect::new(
            Point2D::new(left_side_bearing, y_offset),
            Size2D::new(width, height),
        ))
    }

    /// The font for DirectWrite, which can take a while to open it.
    fn direct_write(&self) -> Result<FontFace, &'static str> {
        match self {
            Face::DirectWrite(face) => Ok(face.0.clone()),
            Face::Reader(reader) => open_with_direct_write(reader.font()),
        }
    }
}

fn open_with_direct_write(font: &FontDataAndIndex) -> Result<FontFace, &'static str> {
    FontFile::new_from_buffer(Arc::new(font.data.clone()))
        .ok_or("Could not create FontFile")?
        .create_face(font.index, DWRITE_FONT_SIMULATIONS_NONE)
        .map_err(|_| "Could not create FontFace")
}

struct Nondebug<T>(T);

impl<T> fmt::Debug for Nondebug<T> {
    fn fmt(&self, _f: &mut fmt::Formatter) -> fmt::Result {
        Ok(())
    }
}

impl<T> Deref for Nondebug<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl PlatformFont {
    fn new(
        face: Face,
        pt_size: Option<Au>,
        variations: Vec<FontVariation>,
    ) -> Result<Self, &'static str> {
        let pt_size = pt_size.unwrap_or(au_from_pt(12.));
        let du_per_em = face.metrics().units_per_em as f32;

        let em_size = pt_size.to_f32_px() / 16.;
        let design_units_per_pixel = du_per_em / 16.;

        let design_units_to_pixels = 1. / design_units_per_pixel;
        let scaled_design_units_to_pixels = em_size / design_units_per_pixel;

        Ok(PlatformFont {
            face,
            em_size,
            du_to_px: design_units_to_pixels,
            scaled_du_to_px: scaled_design_units_to_pixels,
            variations,
        })
    }

    fn new_with_variations(
        font_face: FontFace,
        pt_size: Option<Au>,
        variations: &[FontVariation],
    ) -> Result<Self, &'static str> {
        // On FreeType and CoreText platforms, the platform layer is able to read the minimum, maximum,
        // and default values of each axis. This doesn't seem possible here and it seems that Gecko
        // also just sets the value of the axis based on the values from the style as well.
        //
        // dwrote (and presumably the Windows APIs) accept a reversed version of the table
        // tag bytes, which means that `u32::swap_bytes` must be called here in order to
        // use a byte order compatible with the rest of Servo.
        let variations: Vec<_> = variations
            .iter()
            .map(|variation| DWRITE_FONT_AXIS_VALUE {
                axisTag: variation.tag.swap_bytes(),
                value: variation.value,
            })
            .collect();

        let Some(font_face) =
            font_face.create_font_face_with_variations(DWRITE_FONT_SIMULATIONS_NONE, &variations)
        else {
            return Err("Could not adapt FontFace to given variations");
        };

        let variations = font_face.variations().unwrap_or_default();
        let variations = variations
            .iter()
            .map(|dwrote_variation| FontVariation {
                tag: dwrote_variation.axisTag.swap_bytes(),
                value: dwrote_variation.value,
            })
            .collect();

        Self::new(Face::DirectWrite(Nondebug(font_face)), pt_size, variations)
    }

    fn uses_synthetic_bold(&self) -> bool {
        let Face::DirectWrite(face) = &self.face else {
            return false;
        };
        matches!(
            face.simulations(),
            FontSimulations::Bold | FontSimulations::BoldOblique
        )
    }
}

impl PlatformFontMethods for PlatformFont {
    fn new_from_data(
        _font_identifier: FontIdentifier,
        data: &FontData,
        pt_size: Option<Au>,
    ) -> Result<Self, &'static str> {
        let font_face = FontFile::new_from_buffer(Arc::new(data.clone()))
            .ok_or("Could not create FontFile")?
            .create_face(0 /* face_index */, DWRITE_FONT_SIMULATIONS_NONE)
            .map_err(|_| "Could not create FontFace")?;
        Self::new(Face::DirectWrite(Nondebug(font_face)), pt_size, vec![])
    }

    fn new_from_local_font_identifier(
        font_identifier: LocalFontIdentifier,
        pt_size: Option<Au>,
    ) -> Result<PlatformFont, &'static str> {
        // Sanderling: a process that cannot open files gets the font from the browser.
        if let Some(data) = local_fonts::get(&font_identifier) {
            let data = data.ok_or("The browser does not have this font")?;
            if data.variations.is_empty() {
                let face = match FontReader::new(data.font.clone()) {
                    Some(reader) => Face::Reader(reader),
                    None => Face::DirectWrite(Nondebug(open_with_direct_write(&data.font)?)),
                };
                return Self::new(face, pt_size, vec![]);
            }
            let font_face = open_with_direct_write(&data.font)?;
            return Self::new_with_variations(font_face, pt_size, &data.variations);
        }

        let mut font_face = FontCollection::system()
            .font_from_descriptor(&font_identifier.font_descriptor)
            .ok()
            .flatten()
            .ok_or("Could not create Font from descriptor")?
            .create_font_face();

        // If DirectWrite created this font face with simulations already applied, we need
        // to strip them here. That way if Servo decides not to apply synthetic bold the
        // face will reflect that.
        if matches!(
            font_face.simulations(),
            FontSimulations::Bold | FontSimulations::BoldOblique
        ) {
            font_face = font_face.create_font_face_with_simulations(DWRITE_FONT_SIMULATIONS_NONE);
        }

        Self::new(Face::DirectWrite(Nondebug(font_face)), pt_size, vec![])
    }

    fn copy_with_variations(self, variations: &[FontVariation]) -> Result<Self, &'static str> {
        Self::new_with_variations(
            self.face.direct_write()?,
            Some(Au::from_f32_px(self.em_size * 16.)),
            variations,
        )
    }

    fn copy_with_synthetic_bold(self) -> Result<Self, &'static str> {
        let font_face = self
            .face
            .direct_write()?
            .create_font_face_with_simulations(DWRITE_FONT_SIMULATIONS_BOLD);
        Self::new(
            Face::DirectWrite(Nondebug(font_face)),
            Some(Au::from_f32_px(self.em_size * 16.)),
            vec![],
        )
    }

    fn glyph_index(&self, codepoint: char) -> Option<GlyphId> {
        let glyph = match &self.face {
            Face::DirectWrite(face) => {
                let glyphs = face.glyph_indices(&[codepoint as u32]).ok()?;
                *glyphs.first()? as GlyphId
            },
            Face::Reader(reader) => reader.glyph_index(codepoint),
        };
        (glyph != 0).then_some(glyph)
    }

    fn glyph_h_advance(&self, glyph: GlyphId) -> Option<FractionalPixel> {
        if glyph == 0 {
            return None;
        }
        let advance_width = self.face.advance_width(glyph)?;
        Some((advance_width as f32 * self.scaled_du_to_px) as FractionalPixel)
    }

    fn metrics(&self) -> FontMetrics {
        let dm = self.face.metrics();

        let au_from_du = |du| -> Au { Au::from_f32_px(du as f32 * self.du_to_px) };
        let au_from_du_s = |du| -> Au { Au::from_f32_px(du as f32 * self.scaled_du_to_px) };

        // anything that we calculate and don't just pull out of self.face.metrics
        // is pulled out here for clarity
        // Values may be negative, so we convert to signed integers, see
        // <https://learn.microsoft.com/en-us/windows/win32/api/dwrite/ns-dwrite-dwrite_font_metrics>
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
        let face = match &self.face {
            Face::DirectWrite(face) => face,
            Face::Reader(reader) => return reader.table(tag).map(|data| FontTable { data }),
        };
        // dwrote (and presumably the Windows APIs) accept a reversed version of the table
        // tag bytes, which means that `u32::swap_bytes` must be called here in order to
        // use a byte order compatible with the rest of Servo.
        face.font_table(u32::from_be_bytes(tag.to_be_bytes()).swap_bytes())
            .ok()
            .flatten()
            .map(|bytes| FontTable { data: bytes })
    }

    fn webrender_font_instance_flags(&self) -> FontInstanceFlags {
        let mut flags = FontInstanceFlags::SUBPIXEL_POSITION;

        // TODO: Add support for synthetic italics.
        // <https://github.com/servo/servo/issues/39637>
        if self.uses_synthetic_bold() {
            flags |= FontInstanceFlags::SYNTHETIC_BOLD;
        }

        flags
    }

    fn typographic_bounds(&self, glyph_id: GlyphId) -> Rect<f32> {
        // Sanderling: Servo gives the font's own units here, not pixels.
        self.face
            .bounds(glyph_id)
            .map_or(Rect::zero(), |bounds| bounds * self.scaled_du_to_px)
    }

    fn variations(&self) -> &[FontVariation] {
        &self.variations
    }

    fn create_skrifa_font(&self) -> Option<Arc<SkrifaFont>> {
        let face = match &self.face {
            Face::DirectWrite(face) => face,
            Face::Reader(reader) => {
                let font = reader.font();
                return SkrifaFont::new(Blob::Shared(Arc::new(font.data.clone())), font.index);
            },
        };
        let font = ThreadSafeDirectWriteFontFace::new(face.0.clone());
        let table_function = TableFunction::new(Arc::new(move |tag: Tag| -> Option<Blob> {
            font.table_data_blob(tag)
        }));
        SkrifaFont::new(
            table_function,
            0, /* This value is ignored, for a table function */
        )
    }
}

/// A wrapper struct around [`FontFace`] which is responsible for allowing
/// access to table data across threads.
struct ThreadSafeDirectWriteFontFace {
    face: FontFace,
}

// SAFETY: Table data is immutable and we assume that DirectWrite handles are thread safe.
// See the comment about this on PlatformFont above.
unsafe impl Sync for ThreadSafeDirectWriteFontFace {}
unsafe impl Send for ThreadSafeDirectWriteFontFace {}

impl ThreadSafeDirectWriteFontFace {
    fn new(face: FontFace) -> Self {
        Self { face }
    }

    fn table_data_blob(&self, tag: Tag) -> Option<Blob> {
        let direct_write_face = unsafe { self.face.as_ptr() };
        if direct_write_face.is_null() {
            return None;
        }

        let direct_write_face = unsafe { &*direct_write_face };
        let direct_write_tag = u32::from_be_bytes(tag.to_be_bytes()).swap_bytes();
        let mut table_data_ptr: *const u8 = std::ptr::null_mut();
        let mut table_length: u32 = 0;
        let mut table_context: *mut c_void = std::ptr::null_mut();
        let mut exists: BOOL = FALSE;

        let hr = unsafe {
            direct_write_face.TryGetFontTable(
                direct_write_tag,
                &mut table_data_ptr as *mut *const _ as *mut *const c_void,
                &mut table_length,
                &mut table_context,
                &mut exists,
            )
        };

        if hr != 0 || exists == 0 {
            return None;
        }

        let table = ThreadSafeDirectWriteFontTable {
            face: self.face.clone(),
            context: table_context,
            data: table_data_ptr,
            length: table_length as usize,
        };
        if table.data.is_null() || table.length == 0 {
            return None;
        }

        Some(Blob::Shared(Arc::new(table)))
    }
}

struct ThreadSafeDirectWriteFontTable {
    face: FontFace,
    context: *mut c_void,
    data: *const u8,
    length: usize,
}

// SAFETY: The slice returned from DirectWrite must not be mutated while the slice is
// alive. Data returned from DirectWrite is immutable.
unsafe impl Send for ThreadSafeDirectWriteFontTable {}
unsafe impl Sync for ThreadSafeDirectWriteFontTable {}

impl AsRef<[u8]> for ThreadSafeDirectWriteFontTable {
    fn as_ref(&self) -> &[u8] {
        if self.data.is_null() {
            return &[];
        }
        // SAFETY: The slice returned from DirectWrite must not be mutated while the slice
        // is alive. Data returned from DirectWrite font tables is immutable.
        unsafe { std::slice::from_raw_parts(self.data, self.length) }
    }
}

impl Drop for ThreadSafeDirectWriteFontTable {
    fn drop(&mut self) {
        let direct_write_face = unsafe { self.face.as_ptr() };
        assert!(!direct_write_face.is_null());
        let direct_write_face = unsafe { &*direct_write_face };
        unsafe { direct_write_face.ReleaseFontTable(self.context) };
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    /// All fonts of this computer are measured the same with and without DirectWrite.
    #[test]
    fn reader_agrees_with_direct_write() {
        let mut seen = HashSet::new();
        let mut read = 0;
        for family in FontCollection::system().families_iter() {
            for index in 0..family.get_font_count() {
                let Ok(font) = family.font(index) else {
                    continue;
                };
                let face = font.create_font_face();
                let index = face.get_index();
                let path = face.files().unwrap()[0].font_file_path().unwrap();
                if !seen.insert((path.clone(), index)) {
                    continue;
                }
                let font = FontDataAndIndex {
                    data: FontData::from_vec(std::fs::read(&path).unwrap()),
                    index,
                };
                let Some(reader) = FontReader::new(font.clone()) else {
                    continue;
                };
                read += 1;
                let name = format!("{} {index}", path.display());
                let glyphs = u32::from(face.get_glyph_count());
                let direct_write = Face::DirectWrite(Nondebug(
                    open_with_direct_write(&font).expect("DirectWrite cannot open it"),
                ));
                let reader = Face::Reader(reader);
                assert_eq!(reader.metrics(), direct_write.metrics(), "{name}");
                for glyph in 0..glyphs {
                    let width = reader.advance_width(glyph);
                    assert_eq!(width, direct_write.advance_width(glyph), "{name}: {glyph}");
                    let bounds = reader.bounds(glyph);
                    assert_eq!(bounds, direct_write.bounds(glyph), "{name}: {glyph}");
                }
                let [reader, direct_write] = [reader, direct_write]
                    .map(|face| PlatformFont::new(face, None, vec![]).unwrap());
                for character in '\0'..'\u{32000}' {
                    let glyph = reader.glyph_index(character);
                    assert_eq!(glyph, direct_write.glyph_index(character), "{name}: {character:?}");
                }
                for tag in [b"GPOS", b"kern", b"OS/2", b"COLR"] {
                    let [ours, theirs] = [&reader, &direct_write]
                        .map(|font| font.table_for_tag(Tag::new(tag)).map(|table| table.data));
                    assert!(ours == theirs, "{name}: {tag:?}");
                }
            }
        }
        assert!(read > 0, "no font was read");
    }
}
