/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::HashMap;
use std::hash::{BuildHasher, Hash, Hasher};
use std::ops::Deref;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::{iter, str};

use app_units::Au;
use atomic_refcell::AtomicRef;
use bitflags::bitflags;
use euclid::default::Rect;
use euclid::num::Zero;
use font_types::{BigEndian, NameId};
use fonts_traits::tag::{CBDT, CLIG, COLR, ITAL, LIGA, SBIX, SLNT, WDTH, WGHT};
use fonts_traits::{FontDescriptor, FontFaceRuleInfo, FontSizeAdjustMetric, SkrifaFont};
use hashlink::LruCache;
use icu_locale_core::subtags::Language;
use icu_properties::props::{EnumeratedProperty, GeneralCategory};
use log::debug;
use malloc_size_of_derive::MallocSizeOf;
use parking_lot::RwLock;
use read_fonts::TableProvider;
use read_fonts::collections::int_set::Domain;
use read_fonts::model::glyph::outline::{DrawMemory, DrawOptions, PathElement, PathSink};
use read_fonts::types::Tag;
use rustc_hash::{FxBuildHasher, FxHashMap};
use serde::{Deserialize, Serialize};
use servo_base::id::PainterId;
use servo_base::text::{UnicodeBlock, UnicodeBlockMethod};
use skrifa::font::Variation;
use skrifa::font::attribute::Weight;
use smallvec::SmallVec;
use style::Atom;
use style::computed_values::font_optical_sizing::T as FontOpticalSizing;
use style::computed_values::font_variant_caps;
use style::computed_values::font_variant_position::T as FontVariantPosition;
use style::properties::style_structs::Font as FontStyleStruct;
use style::values::computed::font::{
    FamilyName, FontFamilyNameSyntax, GenericFontFamily, SingleFontFamily,
};
use style::values::computed::{
    FontFeatureSettings, FontStyle, FontSynthesis, FontVariantEastAsian, FontVariantLigatures,
    FontVariantNumeric, FontWeight,
};
use unicode_script::Script;
use webrender_api::{
    FontInstanceFlags, FontInstanceKey, FontInstancePlatformOptions, FontVariation,
};

use crate::font_context::SkrifaFontCache;
use crate::font_feature_values::ResolvedFontVariantAlternates;
use crate::fonts_on_demand::FontOnDemand;
use crate::shaped_words::ShapedWords;
use crate::platform::font::{FontTable, PlatformFont};
use crate::platform::font_list::fallback_font_families;
use crate::{
    EmojiPresentationPreference, FallbackFontSelectionOptions, FontContext, FontData,
    FontDataAndIndex, FontDataError, FontIdentifier, FontTemplateRef, FontTemplateRefMethods,
    GlyphId, LocalFontIdentifier, ShapedText, Shaper, compute_used_font_features,
};

pub const LAST_RESORT_GLYPH_ADVANCE: FractionalPixel = 10.0;

/// The maximum byte length of strings to store in the shaping cache. Longer strings
/// increase the cache's memory usage more and rarely lead to cache hits. When strings
/// are longer, it is less likely that they will be shaped twice. Before changing this
/// value, you should be ensure that it does not cause a regression in Speedometer.
const MAXIMUM_SHAPE_CACHE_STRING_BYTE_LENGTH: usize = 4096;

/// The maximum number of entries to keep in the shape cache. Before changing this
/// value you should ensure that the change does not regress Speedometer.
const MAXIMUM_SHAPE_CACHE_ENTRIES: usize = 4096;

/// Sanderling: Sentinel values for the lock-free ASCII `glyph_index` cache on [`Font`].
const ASCII_GLYPH_UNCACHED: u32 = u32::MAX;
const ASCII_GLYPH_MISSING: u32 = u32::MAX - 1;

/// Sanderling: Sentinel value for the lock-free low-glyph `glyph_h_advance` cache on [`Font`].
/// Uses the all-ones NaN bit pattern (`u64::MAX`), which no valid finite advance produces.
const LOW_GLYPH_ADVANCE_UNCACHED: u64 = u64::MAX;

// PlatformFont encapsulates access to the platform's font API,
// e.g. quartz, FreeType. It provides access to metrics and tables
// needed by the text shaper as well as access to the underlying font
// resources needed by the graphics layer to draw glyphs.

pub trait PlatformFontMethods: Sized {
    #[servo_tracing::instrument(name = "PlatformFontMethods::new_from_template", skip_all)]
    fn new_from_template(
        template: FontTemplateRef,
        pt_size: Option<Au>,
        data: &Option<FontData>,
    ) -> Result<PlatformFont, &'static str> {
        let template = template.borrow();
        let font_identifier = template.identifier.clone();

        match font_identifier {
            FontIdentifier::Local(font_identifier) => {
                Self::new_from_local_font_identifier(font_identifier, pt_size)
            },
            FontIdentifier::Web(_) | FontIdentifier::ArrayBuffer(_) => Self::new_from_data(
                font_identifier,
                data.as_ref()
                    .expect("Should never create a web font without data."),
                pt_size,
            ),
        }
    }

    fn new_from_local_font_identifier(
        font_identifier: LocalFontIdentifier,
        pt_size: Option<Au>,
    ) -> Result<PlatformFont, &'static str>;

    fn new_from_data(
        font_identifier: FontIdentifier,
        data: &FontData,
        pt_size: Option<Au>,
    ) -> Result<PlatformFont, &'static str>;

    /// Create a [`skrifa::Font`] for this `PlatformFont`. Generally, this should not be
    /// used and you should try to retrieve the cached version of the [`SkrifaFont`] from
    /// the `FontContext`.
    fn create_skrifa_font(&self) -> Option<Arc<SkrifaFont>>;

    /// Create a platform font with the given variations from an existing font.
    ///
    /// `self` is consumed to work around platform differences. On some platforms, changing the
    /// variations requires creating an entirely new font face, whereas on others the returned
    /// font is `self`.
    fn copy_with_variations(self, variations: &[FontVariation]) -> Result<Self, &'static str>;

    /// Create a platform font with synthetic bold from an existing font.
    ///
    /// `self` is consumed to work around platform differences. On some platforms, making a font
    /// have synthetic bold requires creating an entirely new font face, whereas on others the
    /// returned font is `self`.
    fn copy_with_synthetic_bold(self) -> Result<Self, &'static str>;

    fn glyph_index(&self, codepoint: char) -> Option<GlyphId>;
    fn glyph_h_advance(&self, _: GlyphId) -> Option<FractionalPixel>;

    fn metrics(&self) -> FontMetrics;
    fn table_for_tag(&self, _: Tag) -> Option<FontTable>;
    fn typographic_bounds(&self, _: GlyphId) -> Rect<f32>;

    /// Get the necessary [`FontInstanceFlags`] for this font.
    fn webrender_font_instance_flags(&self) -> FontInstanceFlags;

    /// Get the necessary [`FontInstancePlatformOptions`] for this font.
    fn webrender_font_instance_platform_options(&self) -> FontInstancePlatformOptions {
        Default::default()
    }

    /// Return all the variation values that the font was instantiated with.
    fn variations(&self) -> &[FontVariation];
}

// Used to abstract over the shaper's choice of fixed int representation.
pub(crate) type FractionalPixel = f64;

#[allow(unused)]
pub(crate) trait FontTableMethods {
    fn buffer(&self) -> &[u8];
}

/// Sanderling: a glyph that fills its whole place with a rectangle. Fonts made for tests have one.
#[derive(Clone, Copy, Debug, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct SquareGlyph {
    pub glyph: GlyphId,
    /// The upper edge, measured down from the baseline. It is as wide as the font's size.
    pub top: Au,
    /// The lower edge, measured down from the baseline.
    pub bottom: Au,
}

/// The outline of a glyph, as long as it has only straight lines.
#[derive(Default)]
struct Corners {
    points: Vec<(f32, f32)>,
    outlines: usize,
    curved: bool,
}

impl Corners {
    /// The upper and lower edge, if this is one upright rectangle from 0 to `width`.
    fn full_width(mut self, width: f32) -> Option<(f32, f32)> {
        if self.points.len() == 5 && self.points.first() == self.points.last() {
            self.points.pop();
        }
        let &[a, b, c, d] = self.points.as_slice() else {
            return None;
        };
        let upright = (a.0 == b.0 && b.1 == c.1 && c.0 == d.0 && d.1 == a.1) ||
            (a.1 == b.1 && b.0 == c.0 && c.1 == d.1 && d.0 == a.0);
        let near = |x: f32, y: f32| (x - y).abs() <= 0.01;
        let (top, bottom) = (a.1.max(c.1), a.1.min(c.1));
        (self.outlines == 1 &&
            !self.curved &&
            upright &&
            near(a.0.min(c.0), 0.0) &&
            near(a.0.max(c.0), width) &&
            top > bottom)
            .then_some((top, bottom))
    }
}

impl PathSink for Corners {
    fn move_to(&mut self, x: f32, y: f32) {
        self.outlines += 1;
        self.points.push((x, y));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.points.push((x, y));
    }

    fn quad_to(&mut self, _: f32, _: f32, _: f32, _: f32) {
        self.curved = true;
    }

    fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {
        self.curved = true;
    }

    fn close(&mut self) {}
}

#[derive(Clone, Debug, Default, Deserialize, MallocSizeOf, PartialEq, Serialize)]
pub struct FontMetrics {
    pub underline_size: Au,
    pub underline_offset: Au,
    pub strikeout_size: Au,
    pub strikeout_offset: Au,
    pub leading: Au,
    pub x_height: Au,
    pub em_size: Au,
    pub ascent: Au,
    pub descent: Au,
    pub max_advance: Au,
    pub average_advance: Au,
    pub line_gap: Au,
    pub zero_horizontal_advance: Option<Au>,
    pub ic_horizontal_advance: Option<Au>,
    /// The advance of the space character (' ') in this font or if there is no space,
    /// the average char advance.
    pub space_advance: Au,
    /// Sanderling: the glyph of "X", if it is a full rectangle, as in the font Ahem. Text is
    /// smoothed at its edges and boxes sit on whole pixels, so a box behind such a letter would
    /// show around it. Layout draws the letter as a box instead.
    pub square_glyph: Option<SquareGlyph>,
}

impl FontMetrics {
    /// Create an empty [`FontMetrics`] mainly to be used in situations where
    /// no font can be found.
    pub fn empty() -> Arc<Self> {
        static EMPTY: OnceLock<Arc<FontMetrics>> = OnceLock::new();
        EMPTY.get_or_init(Default::default).clone()
    }

    /// Whether or not the block metrics of the two `FontMetrics` instances differ in a way
    /// that requires the resulting block size of a containing inline box to change.
    pub fn block_metrics_meaningfully_differ(&self, other: &Self) -> bool {
        self.ascent != other.ascent ||
            self.descent != other.descent ||
            self.line_gap != other.line_gap
    }
}

/// Sanderling: finds which part of an outline is between two heights, for lines below or above text
/// that leave a gap where letters reach into them.
struct InkInBand {
    lower: f32,
    upper: f32,
    start: (f32, f32),
    point: (f32, f32),
    ink: Option<(f32, f32)>,
}

impl InkInBand {
    fn new(lower: f32, upper: f32) -> Self {
        Self {
            lower,
            upper,
            start: (0.0, 0.0),
            point: (0.0, 0.0),
            ink: None,
        }
    }

    fn curve_through(&mut self, place: impl Fn(f32, f32) -> (f32, f32)) {
        const STEPS: usize = 8;
        for step in 1..=STEPS {
            let share = step as f32 / STEPS as f32;
            let (x, y) = place(1.0 - share, share);
            self.line_to(x, y);
        }
    }
}

impl PathSink for InkInBand {
    fn move_to(&mut self, x: f32, y: f32) {
        self.start = (x, y);
        self.point = (x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let from = std::mem::replace(&mut self.point, (x, y));
        let to = (x, y);
        if from.1.max(to.1) <= self.lower || from.1.min(to.1) >= self.upper {
            return;
        }
        // Where the line enters and leaves the band.
        let at_height = |height: f32| {
            if from.1 == to.1 {
                return from.0;
            }
            let share = ((height - from.1) / (to.1 - from.1)).clamp(0.0, 1.0);
            from.0 + (to.0 - from.0) * share
        };
        let (one, other) = if from.1 == to.1 {
            (from.0, to.0)
        } else {
            (at_height(self.lower), at_height(self.upper))
        };
        let (left, right) = self.ink.unwrap_or((f32::MAX, f32::MIN));
        self.ink = Some((left.min(one).min(other), right.max(one).max(other)));
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (x0, y0) = self.point;
        self.curve_through(|a, b| {
            let (first, middle, last) = (a * a, 2.0 * a * b, b * b);
            (
                x0 * first + x1 * middle + x * last,
                y0 * first + y1 * middle + y * last,
            )
        });
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (x0, y0) = self.point;
        self.curve_through(|a, b| {
            let weights = [a * a * a, 3.0 * a * a * b, 3.0 * a * b * b, b * b * b];
            (
                x0 * weights[0] + x1 * weights[1] + x2 * weights[2] + x * weights[3],
                y0 * weights[0] + y1 * weights[1] + y2 * weights[2] + y * weights[3],
            )
        });
    }

    fn close(&mut self) {
        let (x, y) = self.start;
        self.line_to(x, y);
    }
}

#[derive(Debug, Default)]
struct CachedShapeData {
    /// Sanderling: see [`Font::ink_between`]. The keys are a glyph and two heights, as bits.
    ink: FxHashMap<(GlyphId, u32, u32), Option<(f32, f32)>>,
    glyph_advances: FxHashMap<GlyphId, FractionalPixel>,
    glyph_bounds: FxHashMap<GlyphId, Rect<f32>>,
    glyph_indices: FxHashMap<char, Option<GlyphId>>,
}

impl malloc_size_of::MallocSizeOf for CachedShapeData {
    fn size_of(&self, ops: &mut malloc_size_of::MallocSizeOfOps) -> usize {
        self.glyph_advances.size_of(ops) +
            self.glyph_bounds.size_of(ops) +
            self.glyph_indices.size_of(ops)
    }
}

fn cap_height(font: &SkrifaFont, size: Au) -> Option<Au> {
    font.metrics()
        .scaled_f32(size.to_f32_px())
        .cap_height()
        .filter(|height| *height > 0.)
        .map(Au::from_f32_px)
}

pub struct Font {
    pub(crate) handle: PlatformFont,
    pub(crate) template: FontTemplateRef,
    pub metrics: OnceLock<Arc<FontMetrics>>,
    pub descriptor: FontDescriptor,

    /// The data for this font. And the index of the font within the data (in case it's a TTC)
    /// This might be uninitialized for system fonts.
    data_and_index: OnceLock<FontDataAndIndex>,

    /// A `skrifa` `Font` instance for this [`Font`] used to access table data in
    /// a platform-independent way.
    skrifa_font: Arc<SkrifaFont>,

    /// The original [`SkrifaFont`] for when this [`Font`] was created with variations. This
    /// keeps the original font alive in the shared cache.
    _original_skrifa_font: Option<Arc<SkrifaFont>>,

    shaper: OnceLock<Shaper>,
    cached_shape_data: RwLock<CachedShapeData>,
    /// Sanderling: Dedicated shaped-text LRU cache using `FxBuildHasher` so read-locked
    /// cache hits do not contend with glyph metric writes or other Rayon readers.
    shaped_text_cache: RwLock<LruCache<ShapeCacheEntry, Arc<ShapedText>, FxBuildHasher>>,
    /// Sanderling: the words that were shaped with this font.
    shaped_words: ShapedWords,
    /// Sanderling: Lock-free cache for ASCII `glyph_index` lookups (`codepoint < 128`).
    ascii_glyphs: [AtomicU32; 128],
    /// Sanderling: Lock-free cache for low glyph ID `glyph_h_advance` lookups (`glyph_id < 256`),
    /// stored as `f64::to_bits`.
    low_glyph_advances: [AtomicU64; 256],
    font_instance_key: RwLock<FxHashMap<PainterId, FontInstanceKey>>,

    /// If this is a synthesized small caps font, then this font reference is for
    /// the version of the font used to replace lowercase ASCII letters. It's up
    /// to the consumer of this font to properly use this reference.
    pub(crate) synthesized_small_caps: Option<FontRef>,

    /// Whether or not this font supports color bitmaps or a COLR table. This is
    /// essentially equivalent to whether or not we use it for emoji presentation.
    /// This is cached, because getting table data is expensive.
    has_color_bitmap_or_colr_table: OnceLock<bool>,

    /// The family name of the font.
    ///
    /// This is the name as it is declared in the `name` table, *not* the name provided by the system
    /// font service.
    family_name: OnceLock<Result<Atom, NoUsableFamilyName>>,
}

/// An error indicating that the `name` table contained no usable family names.
///
/// For example, this can happen if the family name uses an incompatible or unknown encoding.
#[derive(Clone)]
struct NoUsableFamilyName;

impl std::fmt::Debug for Font {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Font")
            .field("template", &self.template)
            .field("descriptor", &self.descriptor)
            .finish()
    }
}

impl malloc_size_of::MallocSizeOf for Font {
    fn size_of(&self, ops: &mut malloc_size_of::MallocSizeOfOps) -> usize {
        // TODO: Collect memory usage for platform fonts and for shapers.
        // This skips the template, because they are already stored in the template cache.

        let metrics_size = self.metrics.get().map_or(0, |metrics| metrics.size_of(ops));
        // Estimate the size of the shaped text cache. This will be smaller, because
        // LruCache has some overhead, but we are mainly interested in the actual data.
        let shaped_text_size = self
            .shaped_text_cache
            .read()
            .iter()
            .map(|(key, value)| key.size_of(ops) + (*value).size_of(ops))
            .sum::<usize>();
        metrics_size +
            self.descriptor.size_of(ops) +
            self.cached_shape_data.read().size_of(ops) +
            shaped_text_size +
            self.shaped_words.size_of(ops) +
            self.font_instance_key
                .read()
                .values()
                .map(|key| key.size_of(ops))
                .sum::<usize>()
    }
}

impl Font {
    pub fn new(
        template: FontTemplateRef,
        mut descriptor: FontDescriptor,
        data: Option<FontData>,
        synthesized_small_caps: Option<FontRef>,
        skrifa_font_cache: &SkrifaFontCache,
    ) -> Result<Font, &'static str> {
        let mut handle =
            PlatformFont::new_from_template(template.clone(), Some(descriptor.pt_size), &data)?;

        let data_for_size = descriptor.size_adjust.and_then(|_| data.clone());
        let data_and_index = data
            .map(|data| OnceLock::from(FontDataAndIndex { data, index: 0 }))
            .unwrap_or_default();
        let Some(mut skrifa_font) =
            skrifa_font_cache.get(&template.identifier(), || handle.create_skrifa_font())
        else {
            return Err("Could not create Skrifa font for font");
        };

        // Added for Sanderling.
        // <https://drafts.csswg.org/css-fonts-5/#font-size-adjust-prop>
        if let Some(size_adjust) = descriptor.size_adjust {
            let metrics = handle.metrics();
            let metric = match size_adjust.metric {
                FontSizeAdjustMetric::ExHeight => Some(metrics.x_height),
                FontSizeAdjustMetric::CapHeight => cap_height(&skrifa_font, descriptor.pt_size),
                FontSizeAdjustMetric::ChWidth => metrics.zero_horizontal_advance,
                FontSizeAdjustMetric::IcWidth => metrics.ic_horizontal_advance,
                FontSizeAdjustMetric::IcHeight => None,
            };
            let aspect = metric
                .map(|metric| metric.to_f32_px() / descriptor.pt_size.to_f32_px())
                .filter(|aspect| aspect.is_finite() && *aspect > 0.)
                .unwrap_or(match size_adjust.metric {
                    FontSizeAdjustMetric::ExHeight | FontSizeAdjustMetric::ChWidth => 0.5,
                    FontSizeAdjustMetric::CapHeight => {
                        metrics.ascent.to_f32_px() / metrics.em_size.to_f32_px().max(1.)
                    },
                    FontSizeAdjustMetric::IcWidth | FontSizeAdjustMetric::IcHeight => 1.,
                });
            // Larger text than this is of no use, and would need too much memory.
            let scale = size_adjust.factor() / aspect;
            if scale.is_finite() {
                descriptor.pt_size = descriptor.pt_size.scale_by(scale).min(Au::from_px(10_000));
                handle = PlatformFont::new_from_template(
                    template.clone(),
                    Some(descriptor.pt_size),
                    &data_for_size,
                )?;
            }
        }

        let variation_axes = servo_config::pref!(layout_css_font_variations_enabled)
            .then(|| VariationAxes::from_skrifa_font(&skrifa_font))
            .unwrap_or_else(VariationAxes::empty);

        // Either apply variations or font synthesis, but not both. Variable fonts do not
        // count as font synthesis and their use is not affected by the font-synthesis
        // property. See <https://www.w3.org/TR/css-fonts-4/#font-synthesis-intro>.
        let mut original_skrifa_font = None;
        if variation_axes.contains(VariationAxes::IS_VARIABLE) {
            let used_variations = compute_variations(&descriptor, &template, variation_axes);
            handle = handle.copy_with_variations(&used_variations)?;
            original_skrifa_font = Some(skrifa_font.clone());
            skrifa_font = Arc::new(
                skrifa_font
                    .instance_builder()
                    .variations(used_variations.iter().map(|variation| Variation {
                        tag: Tag::from_u32(variation.tag),
                        value: variation.value,
                    }))
                    .build()
                    .into(),
            );
        } else {
            let template_descriptor = template.descriptor();
            let apply_synthetic_bold = descriptor.weight >= FontWeight::BOLD_THRESHOLD &&
                matches!(descriptor.synthesis_weight, FontSynthesis::Auto) &&
                template_descriptor.weight.1 < FontWeight::BOLD_THRESHOLD &&
                skrifa_font.default_attributes().weight < Weight::SEMI_BOLD;
            if apply_synthetic_bold {
                handle = handle.copy_with_synthetic_bold()?;
            }
        }

        Ok(Font {
            handle,
            template,
            metrics: OnceLock::new(),
            descriptor,
            data_and_index,
            skrifa_font,
            _original_skrifa_font: original_skrifa_font,
            shaper: OnceLock::new(),
            cached_shape_data: Default::default(),
            shaped_text_cache: RwLock::new(LruCache::with_hasher(
                MAXIMUM_SHAPE_CACHE_ENTRIES,
                FxBuildHasher,
            )),
            shaped_words: Default::default(),
            ascii_glyphs: [const { AtomicU32::new(ASCII_GLYPH_UNCACHED) }; 128],
            low_glyph_advances: [const { AtomicU64::new(LOW_GLYPH_ADVANCE_UNCACHED) }; 256],
            font_instance_key: Default::default(),
            synthesized_small_caps,
            has_color_bitmap_or_colr_table: OnceLock::new(),
            family_name: Default::default(),
        })
    }

    /// Added for Sanderling: the height of capital letters, if the font tells it.
    pub fn cap_height(&self) -> Option<Au> {
        cap_height(&self.skrifa_font, self.descriptor.pt_size)
    }

    /// Added for Sanderling: how much smaller the first and the second level of scripts in a
    /// formula are, if the font has a `MATH` table.
    pub fn math_script_scales(&self) -> (Option<f32>, Option<f32>) {
        let Ok(constants) = self
            .skrifa_font
            .tables()
            .math()
            .and_then(|table| table.math_constants())
        else {
            return (None, None);
        };
        let scale = |percent: i16| (percent > 0).then(|| f32::from(percent) / 100.);
        (
            scale(constants.script_percent_scale_down()),
            scale(constants.script_script_percent_scale_down()),
        )
    }

    /// A unique identifier for the font, allowing comparison.
    pub fn identifier(&self) -> AtomicRef<'_, FontIdentifier> {
        self.template.identifier()
    }

    pub fn metrics(&self) -> &Arc<FontMetrics> {
        self.metrics.get_or_init(|| {
            let mut metrics = self.handle.metrics();
            metrics.square_glyph = self.square_glyph();
            Arc::new(metrics)
        })
    }

    /// Return a reference to the [`SkrifaFont`] for this [`Font`].
    pub(crate) fn skrifa_font(&self) -> &Arc<SkrifaFont> {
        &self.skrifa_font
    }

    pub(crate) fn webrender_font_instance_flags(&self) -> FontInstanceFlags {
        self.handle.webrender_font_instance_flags()
    }

    pub(crate) fn webrender_font_instance_platform_options(&self) -> FontInstancePlatformOptions {
        self.handle.webrender_font_instance_platform_options()
    }

    pub(crate) fn has_color_bitmap_or_colr_table(&self) -> bool {
        *self.has_color_bitmap_or_colr_table.get_or_init(|| {
            self.table_for_tag(SBIX).is_some() ||
                self.table_for_tag(CBDT).is_some() ||
                self.table_for_tag(COLR).is_some()
        })
    }

    pub fn key(&self, painter_id: PainterId, font_context: &FontContext) -> FontInstanceKey {
        if let Some(key) = self.font_instance_key.read().get(&painter_id) {
            return *key;
        }
        *self
            .font_instance_key
            .write()
            .entry(painter_id)
            .or_insert_with(|| font_context.create_font_instance_key(self, painter_id))
    }

    /// Return the data for this `Font`. Note that this is currently highly inefficient for system
    /// fonts and should not be used except in legacy canvas code.
    pub fn font_data_and_index(&self) -> Result<&FontDataAndIndex, FontDataError> {
        if let Some(data_and_index) = self.data_and_index.get() {
            return Ok(data_and_index);
        }

        let FontIdentifier::Local(local_font_identifier) = &*self.identifier() else {
            unreachable!("All web fonts should already have initialized data");
        };
        let Some(data_and_index) = local_font_identifier.font_data_and_index() else {
            return Err(FontDataError::FailedToLoad);
        };

        let data_and_index = self.data_and_index.get_or_init(move || data_and_index);
        Ok(data_and_index)
    }

    pub(crate) fn variations(&self) -> &[FontVariation] {
        self.handle.variations()
    }
}

bitflags! {
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    pub struct ShapingFlags: u8 {
        /// Set if we are to disable kerning.
        const DISABLE_KERNING_SHAPING_FLAG = 1 << 3;
        /// Text direction is right-to-left.
        const RTL_FLAG = 1 << 4;
        /// Set if word-break is set to keep-all.
        const KEEP_ALL_FLAG = 1 << 5;
        /// Sanderling: the letters stand upright below each other. The advances are heights.
        const UPRIGHT_FLAG = 1 << 6;
    }
}

/// Various options that control text shaping.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ShapingOptions {
    /// Spacing to add between each letter. Corresponds to the CSS 2.1 `letter-spacing` property.
    ///
    /// Letter spacing is not applied to all characters. Use [Self::letter_spacing_for_character] to
    /// determine the amount of spacing to apply.
    pub letter_spacing: Au,
    /// Spacing to add between each word. Corresponds to the CSS 2.1 `word-spacing` property.
    pub word_spacing: Au,
    /// The Unicode script property of the characters in this run.
    pub script: Script,
    /// The preferred language, obtained from the `lang` attribute.
    pub language: Atom,
    /// The `font-language-override` value from style as an OpenType language tag or `None` when
    /// `normal`.
    pub language_override: Option<Tag>,
    /// The value of the `font-variant-ligatures` property.
    pub ligatures: FontVariantLigatures,
    /// The value of the `font-variant-numeric` property.
    pub numeric: FontVariantNumeric,
    /// The value of the `font-variant-east-asian` property.
    pub east_asian: FontVariantEastAsian,
    /// The value of the `font-feature-settings` property.
    pub feature_settings: FontFeatureSettings,
    /// The value of the `font-variant-position` property.
    pub position: FontVariantPosition,
    /// The value of the `font-variant-alternates` property.
    pub alternates: ResolvedFontVariantAlternates,
    /// Various flags.
    pub flags: ShapingFlags,
}

impl ShapingOptions {
    pub(crate) fn letter_spacing_for_character(&self, character: char) -> Au {
        // https://drafts.csswg.org/css-text/#letter-spacing-property
        // Letter spacing ignores invisible zero-width formatting characters (such as those from the Unicode Cf category).
        // Spacing must be added as if those characters did not exist in the document.
        if GeneralCategory::for_char(character) == GeneralCategory::Format {
            return Au::zero();
        }
        self.letter_spacing
    }
}

/// An entry in the shape cache.
#[derive(Clone, Debug, Eq, PartialEq)]
struct ShapeCacheEntry {
    text: String,
    letter_spacing: Au,
    word_spacing: Au,
    script: Script,
    language: Atom,
    language_override: Option<Tag>,
    font_features: Box<[(Tag, u32)]>,
    flags: ShapingFlags,
}

/// Sanderling: Borrowed lookup view matching [`ShapeCacheEntry`] for zero-allocation
/// read-locked lookups via `LruCache::raw_entry().from_hash(...)`.
#[derive(Eq, Hash, PartialEq)]
struct ShapeCacheLookup<'a> {
    text: &'a str,
    letter_spacing: Au,
    word_spacing: Au,
    script: Script,
    language: &'a Atom,
    language_override: Option<Tag>,
    font_features: &'a [(Tag, u32)],
    flags: ShapingFlags,
}

impl ShapeCacheEntry {
    #[inline]
    fn as_lookup(&self) -> ShapeCacheLookup<'_> {
        ShapeCacheLookup {
            text: &self.text,
            letter_spacing: self.letter_spacing,
            word_spacing: self.word_spacing,
            script: self.script,
            language: &self.language,
            language_override: self.language_override,
            font_features: &self.font_features,
            flags: self.flags,
        }
    }
}

// Sanderling: Delegate `Hash` through `as_lookup()` so `ShapeCacheEntry` and
// `ShapeCacheLookup` are guaranteed to hash identically.
impl Hash for ShapeCacheEntry {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_lookup().hash(state);
    }
}

/// Sanderling: Returns true when `compute_used_font_features` would only emit the default
/// `(LIGA, 1)` and `(CLIG, 1)` features, letting us skip its temporary `FxHashMap` allocation.
#[inline]
fn has_default_font_features(
    options: &ShapingOptions,
    font_face_rule: Option<&FontFaceRuleInfo>,
) -> bool {
    options.ligatures == FontVariantLigatures::NORMAL &&
        options.numeric == FontVariantNumeric::NORMAL &&
        options.east_asian == FontVariantEastAsian::NORMAL &&
        options.position == FontVariantPosition::Normal &&
        !options.alternates.historical_forms &&
        options.alternates.stylistic.is_none() &&
        options.alternates.styleset.is_empty() &&
        options.alternates.character_variant.is_empty() &&
        options.alternates.swash.is_none() &&
        options.alternates.ornaments.is_none() &&
        options.alternates.annotation.is_none() &&
        !options
            .flags
            .contains(ShapingFlags::DISABLE_KERNING_SHAPING_FLAG) &&
        options.feature_settings.0.is_empty() &&
        font_face_rule
            .and_then(|rule| rule.descriptors.font_feature_settings.as_ref())
            .is_none_or(|settings| settings.0.is_empty())
}

impl Font {
    #[servo_tracing::instrument(name = "Font::shape_text", skip_all)]
    pub fn shape_text(&self, text: &str, options: &ShapingOptions) -> Arc<ShapedText> {
        // Sanderling: Keep small feature lists on the stack and skip the temporary `FxHashMap`
        // in `compute_used_font_features` when no non-default features are active.
        let font_features: SmallVec<[(Tag, u32); 8]> = {
            let template = self.template.borrow();
            let font_face_rule = template.font_face_rule.as_deref();
            if has_default_font_features(options, font_face_rule) {
                SmallVec::from_slice(&[(LIGA, 1), (CLIG, 1)])
            } else {
                compute_used_font_features(options, font_face_rule).collect()
            }
        };

        let cacheable = text.len() <= MAXIMUM_SHAPE_CACHE_STRING_BYTE_LENGTH;
        if cacheable {
            let lookup = ShapeCacheLookup {
                text,
                letter_spacing: options.letter_spacing,
                word_spacing: options.word_spacing,
                script: options.script,
                language: &options.language,
                language_override: options.language_override,
                font_features: &font_features,
                flags: options.flags,
            };
            let hash = FxBuildHasher.hash_one(&lookup);

            // Sanderling: Zero-allocation read-locked lookup via `raw_entry().from_hash(...)`
            // eliminates per-hit allocations and write-lock contention across Rayon threads.
            let cache = self.shaped_text_cache.read();
            if let Some((_, shaped_text)) = cache
                .raw_entry()
                .from_hash(hash, |entry| entry.as_lookup() == lookup)
            {
                return shaped_text.clone();
            }
        }

        let shaper = self.shaper.get_or_init(|| Shaper::new(self));
        let shape = |text: &str| shaper.shape_text(self, text, options, &font_features);
        let shaped_text = Arc::new(
            self.shaped_words
                .shape(self, text, options, &font_features, shape)
                .unwrap_or_else(|| shape(text)),
        );

        if cacheable {
            let entry = ShapeCacheEntry {
                text: text.to_owned(),
                letter_spacing: options.letter_spacing,
                word_spacing: options.word_spacing,
                script: options.script,
                language: options.language.clone(),
                language_override: options.language_override,
                font_features: font_features.into_boxed_slice(),
                flags: options.flags,
            };
            self.shaped_text_cache
                .write()
                .insert(entry, shaped_text.clone());
        }

        shaped_text
    }

    pub(crate) fn table_for_tag(&self, tag: Tag) -> Option<FontTable> {
        let result = self.handle.table_for_tag(tag);
        let status = if result.is_some() {
            "Found"
        } else {
            "Didn't find"
        };

        debug!(
            "{} font table[{}] in {:?},",
            status,
            str::from_utf8(tag.as_ref()).unwrap(),
            self.identifier()
        );
        result
    }

    #[inline]
    fn resolve_variant_codepoint(&self, codepoint: char) -> char {
        match self.descriptor.variant {
            font_variant_caps::T::SmallCaps => codepoint.to_ascii_uppercase(),
            font_variant_caps::T::Normal => codepoint,
            // The other values are behind `layout.css.font-variant-caps.all-values.enabled`
            // which Servo does not enable, so they are never parsed.
            font_variant_caps::T::AllSmallCaps |
            font_variant_caps::T::PetiteCaps |
            font_variant_caps::T::AllPetiteCaps |
            font_variant_caps::T::Unicase |
            font_variant_caps::T::TitlingCaps => unreachable!(),
        }
    }

    #[inline]
    pub fn glyph_index(&self, codepoint: char) -> Option<GlyphId> {
        // Sanderling: Lock-free fast path for ASCII codepoints.
        if let Some(slot) = self.ascii_glyphs.get(codepoint as usize) {
            let cached = slot.load(Ordering::Relaxed);
            if cached != ASCII_GLYPH_UNCACHED {
                return (cached != ASCII_GLYPH_MISSING).then_some(cached);
            }

            let resolved_codepoint = self.resolve_variant_codepoint(codepoint);
            let glyph_index = self.handle.glyph_index(resolved_codepoint);
            let encoded = match glyph_index {
                Some(glyph) if glyph < ASCII_GLYPH_MISSING => glyph,
                None => ASCII_GLYPH_MISSING,
                Some(_) => ASCII_GLYPH_UNCACHED,
            };
            if encoded != ASCII_GLYPH_UNCACHED {
                slot.store(encoded, Ordering::Relaxed);
            }
            return glyph_index;
        }

        {
            let cache = self.cached_shape_data.read();
            if let Some(glyph) = cache.glyph_indices.get(&codepoint) {
                return *glyph;
            }
        }
        let codepoint = self.resolve_variant_codepoint(codepoint);
        let glyph_index = self.handle.glyph_index(codepoint);

        let mut cache = self.cached_shape_data.write();
        cache.glyph_indices.insert(codepoint, glyph_index);
        glyph_index
    }

    pub fn has_glyph_for(&self, codepoint: char) -> bool {
        self.glyph_index(codepoint).is_some()
    }

    fn uncached_glyph_h_advance(&self, glyph_id: GlyphId) -> FractionalPixel {
        // Sanderling: with `font-size: 0`, there is no glyph to load on Linux, and macOS takes a size
        // of 12 instead.
        if self.descriptor.pt_size <= Au(0) {
            return 0.0;
        }
        self.handle
            .glyph_h_advance(glyph_id)
            .unwrap_or(LAST_RESORT_GLYPH_ADVANCE as FractionalPixel)
    }

    #[inline]
    pub fn glyph_h_advance(&self, glyph_id: GlyphId) -> FractionalPixel {
        // Sanderling: Lock-free fast path for low glyph IDs (covers ASCII and common glyphs).
        if let Some(slot) = self.low_glyph_advances.get(glyph_id as usize) {
            let cached = slot.load(Ordering::Relaxed);
            if cached != LOW_GLYPH_ADVANCE_UNCACHED {
                return f64::from_bits(cached);
            }

            let new_width = self.uncached_glyph_h_advance(glyph_id);
            let bits = new_width.to_bits();
            if bits != LOW_GLYPH_ADVANCE_UNCACHED {
                slot.store(bits, Ordering::Relaxed);
            }
            return new_width;
        }

        {
            let cache = self.cached_shape_data.read();
            if let Some(width) = cache.glyph_advances.get(&glyph_id) {
                return *width;
            }
        }

        let new_width = self.uncached_glyph_h_advance(glyph_id);
        let mut cache = self.cached_shape_data.write();
        cache.glyph_advances.insert(glyph_id, new_width);
        new_width
    }

    pub fn typographic_bounds(&self, glyph_id: GlyphId) -> Rect<f32> {
        {
            let cache = self.cached_shape_data.read();
            if let Some(bounds) = cache.glyph_bounds.get(&glyph_id) {
                return *bounds;
            }
        }

        let bounds = self.handle.typographic_bounds(glyph_id);
        let mut cache = self.cached_shape_data.write();
        cache.glyph_bounds.insert(glyph_id, bounds);
        bounds
    }

    /// Sanderling: draws the outline of a glyph into `sink`, in pixels, with the y axis up. This is
    /// for text that clips something. Glyphs that are only a picture have no outline.
    pub fn draw_outline(&self, glyph_id: GlyphId, sink: &mut dyn PathSink) {
        let options = DrawOptions::new().with_ppem(Some(self.descriptor.pt_size.to_f32_px()));
        if let Some(outline) = self.skrifa_font().outline_glyphs().get(glyph_id.into()) {
            let _ = outline.draw(&options, DrawMemory::Scratch, sink);
        }
    }

    /// Sanderling: whether a glyph can be drawn from its outline.
    pub fn has_outline(&self, glyph_id: GlyphId) -> bool {
        let mut elements: Vec<PathElement> = Vec::new();
        self.draw_outline(glyph_id, &mut elements);
        !elements.is_empty()
    }

    /// Sanderling: from where to where a glyph has ink between two heights above the baseline.
    pub fn ink_between(&self, glyph_id: GlyphId, lower: f32, upper: f32) -> Option<(f32, f32)> {
        let key = (glyph_id, lower.to_bits(), upper.to_bits());
        if let Some(ink) = self.cached_shape_data.read().ink.get(&key) {
            return *ink;
        }
        let mut band = InkInBand::new(lower, upper);
        self.draw_outline(glyph_id, &mut band);
        self.cached_shape_data.write().ink.insert(key, band.ink);
        band.ink
    }

    /// Sanderling: see [`FontMetrics::square_glyph`].
    fn square_glyph(&self) -> Option<SquareGlyph> {
        let glyph = self.glyph_index('X')?;
        let size = self.descriptor.pt_size.to_f32_px();
        // Nearly every font ends here, before anything is drawn.
        if size <= 0.0 || (self.glyph_h_advance(glyph) as f32 - size).abs() > 0.01 {
            return None;
        }
        let flags = self.webrender_font_instance_flags();
        if flags.contains(FontInstanceFlags::SYNTHETIC_BOLD) ||
            !self.handle.variations().is_empty()
        {
            return None;
        }

        let mut corners = Corners::default();
        self.draw_outline(glyph, &mut corners);
        let (top, bottom) = corners.full_width(size)?;
        Some(SquareGlyph {
            glyph,
            top: Au::from_f32_px(-top),
            bottom: Au::from_f32_px(-bottom),
        })
    }

    /// Get the [`FontBaseline`] for this font.
    pub fn baseline(&self) -> Option<FontBaseline> {
        // Load the horizontal axis of the BASE table
        let base_table = self.skrifa_font().tables().base().ok()?;
        let horiz_axis = base_table.horiz_axis()?.ok()?;

        // Get the index of each baseline tag in the tag list
        let tag_list = horiz_axis.base_tag_list()?.ok()?;
        let baseline_tags = tag_list.baseline_tags();
        let romn_tag_idx = baseline_tags
            .binary_search(&BigEndian::from(Tag::new(b"romn")))
            .ok();
        let hang_tag_idx = baseline_tags
            .binary_search(&BigEndian::from(Tag::new(b"hang")))
            .ok();
        let ideo_tag_idx = baseline_tags
            .binary_search(&BigEndian::from(Tag::new(b"ideo")))
            .ok();

        // Bail early if none of the baseline tags exist in the tag list
        if romn_tag_idx.is_none() && hang_tag_idx.is_none() && ideo_tag_idx.is_none() {
            return None;
        }

        // Find the DFLT (default) script record
        let script_list = horiz_axis.base_script_list().ok()?;
        let script_records = script_list.base_script_records();
        let default_script_record_idx = script_records
            .binary_search_by_key(&Tag::from_be_bytes(*b"DFLT"), |record| {
                record.base_script_tag()
            })
            .ok()?;
        let default_script_record = &script_records[default_script_record_idx];

        // Lookup the baseline coordinates DFLT script record
        let base_script = default_script_record
            .base_script(script_list.offset_data())
            .ok()?;
        let base_script_values = base_script.base_values()?.ok()?;
        let base_coords = base_script_values.base_coords();

        // Search for the baseline corresponding to a given baseline index. BASE table
        // coordinates are whole numbers in font design units, so they need to be scaled
        // to the font size in pixels.
        let units_per_em = self.skrifa_font().units_per_em();

        // Avoid division by 0 on broken fonts.
        if units_per_em == 0 {
            return None;
        }
        let scale = self.descriptor.pt_size.to_f64_px() / units_per_em as f64;
        let get_coord = |idx: usize| {
            base_coords
                .get(idx)
                .ok()
                .map(|coord| (coord.coordinate() as f64 * scale) as f32)
        };

        Some(FontBaseline {
            ideographic_baseline: ideo_tag_idx.and_then(get_coord).unwrap_or(0.0),
            alphabetic_baseline: romn_tag_idx.and_then(get_coord).unwrap_or(0.0),
            hanging_baseline: hang_tag_idx.and_then(get_coord).unwrap_or(0.0),
        })
    }

    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    pub(crate) fn find_fallback_using_system_font_api(
        &self,
        font_context: &FontContext,
        options: &FallbackFontSelectionOptions,
    ) -> Option<FontTemplateRef> {
        font_context.system_font_service_proxy().font_with_character(options)
    }

    #[cfg(not(any(target_os = "macos", all(target_os = "linux", not(target_env = "ohos")))))]
    pub(crate) fn find_fallback_using_system_font_api(
        &self,
        _: &FontContext,
        _: &FallbackFontSelectionOptions,
    ) -> Option<FontTemplateRef> {
        None
    }

    fn family_name_from_font_data(&self) -> Result<Atom, NoUsableFamilyName> {
        self.skrifa_font()
            .names()
            .get(NameId::FAMILY_NAME)
            .and_then(|family_name| family_name.english_or_first())
            .map(|name| name.name().to_string().into())
            .ok_or(NoUsableFamilyName)
    }

    /// Return the font's declared family name:
    ///  - Platform: fonts: A value from OpenType `name` table, or `None` if either the platform
    ///    does not support that query or the font does not have a usable name.
    ///  - Web fonts: the family name specified in the `@font-face` rule
    pub fn family_name(&self) -> Option<Atom> {
        self.template
            .font_face_rule()
            .and_then(|font_face_rule| {
                AtomicRef::filter_map(font_face_rule, |rule| rule.descriptors.font_family.as_ref())
            })
            .map(|font_family| font_family.name.clone())
            .or_else(|| {
                self.family_name
                    .get_or_init(|| self.family_name_from_font_data())
                    .clone()
                    .ok()
            })
    }
}

#[derive(Clone, Debug, MallocSizeOf)]
pub struct FontRef(#[conditional_malloc_size_of] pub(crate) Arc<Font>);

impl PartialEq for FontRef {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(self, other)
    }
}

impl Deref for FontRef {
    type Target = Arc<Font>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(Clone, Debug, Eq, Hash, MallocSizeOf, PartialEq)]
pub struct FallbackKey {
    script: Script,
    unicode_block: Option<UnicodeBlock>,
    language: Language,
}

impl FallbackKey {
    fn new(options: &FallbackFontSelectionOptions) -> Self {
        Self {
            script: Script::from(options.character),
            unicode_block: options.character.block(),
            language: options.language,
        }
    }
}

/// A `FontGroup` is a prioritised list of fonts for a given set of font styles. It is used by
/// `TextRun` to decide which font to render a character with. If none of the fonts listed in the
/// styles are suitable, a fallback font may be used.
#[derive(MallocSizeOf)]
pub struct FontGroup {
    /// The [`FontDescriptor`] which describes the properties of the fonts that should
    /// be loaded for this [`FontGroup`].
    descriptor: FontDescriptor,
    /// The families that have been loaded for this [`FontGroup`]. This correponds to the
    /// list of fonts specified in CSS.
    families: SmallVec<[FontGroupFamily; 8]>,
    /// A list of fallbacks that have been used in this [`FontGroup`]. Currently this
    /// can grow indefinitely, but maybe in the future it should be an LRU cache.
    /// It's unclear if this is the right thing to do. Perhaps fallbacks should
    /// always be stored here as it's quite likely that they will be used again.
    fallbacks: RwLock<HashMap<FallbackKey, FontRef>>,
    /// Added for Sanderling: the font of most of the text, and the ASCII characters that are known
    /// to be drawn with it, one bit for each. Fonts of a group never change once they are loaded.
    #[ignore_malloc_size_of = "This measured in the FontContext font cache."]
    ascii_font: OnceLock<FontRef>,
    #[ignore_malloc_size_of = "No allocation"]
    ascii_characters: [AtomicU64; 2],
}

impl FontGroup {
    pub(crate) fn new(style: &FontStyleStruct, descriptor: FontDescriptor) -> FontGroup {
        let families: SmallVec<[FontGroupFamily; 8]> = style
            .font_family
            .families
            .iter()
            .map(FontGroupFamily::local_or_web)
            .collect();

        FontGroup {
            descriptor,
            families,
            fallbacks: Default::default(),
            ascii_font: Default::default(),
            ascii_characters: Default::default(),
        }
    }

    /// Added for Sanderling: where `ascii_characters` has this character, and which bit it is.
    fn ascii_bit(&self, character: char) -> Option<(&AtomicU64, u64)> {
        let bits = self.ascii_characters.get(character as usize / 64)?;
        Some((bits, 1 << (character as usize % 64)))
    }

    /// Added for Sanderling: whether [`Self::find_by_codepoint`] is known to answer `font` for an
    /// ASCII character before another one or at the end. This counts no reference: several threads
    /// that lay out text with the same font would wait for each other at every letter.
    #[inline]
    pub fn is_known_ascii_font(
        &self,
        character: char,
        next_character: Option<char>,
        font: &FontRef,
    ) -> bool {
        next_character.is_none_or(|next| next.is_ascii()) &&
            self.ascii_bit(character)
                .is_some_and(|(bits, bit)| bits.load(Ordering::Acquire) & bit != 0) &&
            self.ascii_font.get() == Some(font)
    }

    /// Added for Sanderling: how many bytes at the start of `text` are printable ASCII characters for
    /// which [`Self::is_known_ascii_font`] is true.
    pub fn known_ascii_length(&self, text: &str, font: &FontRef) -> usize {
        if self.ascii_font.get() != Some(font) {
            return 0;
        }
        let bits = [0, 1].map(|index| self.ascii_characters[index].load(Ordering::Acquire));
        let bytes = text.as_bytes();
        let length = bytes
            .iter()
            .position(|byte| {
                !matches!(byte, b' '..=b'~') ||
                    bits[usize::from(byte / 64)] & (1 << (byte % 64)) == 0
            })
            .unwrap_or(bytes.len());
        // What follows the last one can turn it into an emoji.
        match bytes.get(length) {
            Some(next) if !next.is_ascii() => length.saturating_sub(1),
            _ => length,
        }
    }

    /// Finds the first font, or else the first fallback font, which contains a glyph for
    /// `codepoint`. If no such font is found, returns the first available font or fallback font
    /// (which will cause a "glyph not found" character to be rendered). If no font at all can be
    /// found, returns None.
    pub fn find_by_codepoint(
        &self,
        font_context: &FontContext,
        codepoint: char,
        next_codepoint: Option<char>,
        language: Language,
    ) -> Option<FontRef> {
        // Tab characters are converted into spaces when rendering.
        // TODO: We should not render a tab character. Instead they should be converted into tab stops
        // based upon the width of a space character in inline formatting contexts.
        let codepoint = match codepoint {
            '\t' => ' ',
            _ => codepoint,
        };

        // An ASCII character can only become an emoji because of what follows it.
        let ascii_bit = self
            .ascii_bit(codepoint)
            .filter(|_| next_codepoint.is_none_or(|next| next.is_ascii()));
        if let Some((bits, bit)) = ascii_bit &&
            bits.load(Ordering::Acquire) & bit != 0
        {
            return self.ascii_font.get().cloned();
        }

        let options = FallbackFontSelectionOptions::new(codepoint, next_codepoint, language);

        let should_look_for_small_caps = self.descriptor.variant == font_variant_caps::T::SmallCaps &&
            options.character.is_ascii_lowercase();
        let font_or_synthesized_small_caps = |font: FontRef| {
            if should_look_for_small_caps && font.synthesized_small_caps.is_some() {
                return font.synthesized_small_caps.clone();
            }
            Some(font)
        };

        let font_has_glyph_and_presentation = |font: &FontRef| {
            // Do not select this font if it goes against our emoji preference.
            match options.presentation_preference {
                EmojiPresentationPreference::Text if font.has_color_bitmap_or_colr_table() => {
                    return false;
                },
                EmojiPresentationPreference::Emoji if !font.has_color_bitmap_or_colr_table() => {
                    return false;
                },
                _ => {},
            }
            font.has_glyph_for(options.character)
        };

        let char_in_template =
            |template: FontTemplateRef| template.char_in_unicode_range(options.character);

        if let Some(font) = self.find(
            font_context,
            &char_in_template,
            &font_has_glyph_and_presentation,
            Some(options.character),
        ) {
            if let Some((bits, bit)) = ascii_bit &&
                !should_look_for_small_caps &&
                self.ascii_font.get_or_init(|| font.clone()) == &font
            {
                bits.fetch_or(bit, Ordering::Release);
            }
            return font_or_synthesized_small_caps(font);
        }

        let fallback_key = FallbackKey::new(&options);
        if let Some(fallback) = self.fallbacks.read().get(&fallback_key) &&
            char_in_template(fallback.template.clone()) &&
            font_has_glyph_and_presentation(fallback)
        {
            return font_or_synthesized_small_caps(fallback.clone());
        }

        if let Some(font) = self.find_fallback_using_system_font_list(
            font_context,
            options.clone(),
            &char_in_template,
            &font_has_glyph_and_presentation,
        ) {
            let fallback = font_or_synthesized_small_caps(font);
            if let Some(fallback) = fallback.clone() {
                self.fallbacks.write().insert(fallback_key, fallback);
            }
            return fallback;
        }

        let first_font = self.first(font_context);
        if let Some(fallback_template) = first_font
            .as_ref()
            .and_then(|font| font.find_fallback_using_system_font_api(font_context, &options)) &&
            let Some(fallback_font) = font_context.font(fallback_template, &self.descriptor) &&
            // An emoji without colors is better than a box.
            fallback_font.has_glyph_for(options.character)
        {
            let fallback_font = font_or_synthesized_small_caps(fallback_font);
            if let Some(fallback_font) = fallback_font.clone() {
                self.fallbacks.write().insert(fallback_key, fallback_font);
            }
            return fallback_font;
        }

        first_font
    }

    /// Find the first available font in the group, or the first available fallback font.
    pub fn first(&self, font_context: &FontContext) -> Option<FontRef> {
        // From https://drafts.csswg.org/css-fonts/#first-available-font:
        // > The first available font, used for example in the definition of font-relative lengths
        // > such as ex or in the definition of the line-height property, is defined to be the first
        // > font for which the character U+0020 (space) is not excluded by a unicode-range, given the
        // > font families in the font-family list (or a user agent’s default font if none are
        // > available).
        // > Note: it does not matter whether that font actually has a glyph for the space character.
        let space_in_template = |template: FontTemplateRef| template.char_in_unicode_range(' ');
        let font_predicate = |_: &FontRef| true;
        self.find(font_context, &space_in_template, &font_predicate, None)
            .or_else(|| {
                self.find_fallback_using_system_font_list(
                    font_context,
                    FallbackFontSelectionOptions::default(),
                    &space_in_template,
                    &font_predicate,
                )
            })
    }

    /// Attempts to find a font which matches the given `template_predicate` and `font_predicate`.
    /// This method mutates because we may need to load new font data in the process of finding
    /// a suitable font.
    ///
    /// Changed for Sanderling: loads the fonts that should be used for `text`, if there is any.
    fn find(
        &self,
        font_context: &FontContext,
        template_predicate: &impl Fn(FontTemplateRef) -> bool,
        font_predicate: &impl Fn(&FontRef) -> bool,
        text: Option<char>,
    ) -> Option<FontRef> {
        self.families.iter().find_map(|family| {
            if let Some(character) = text {
                family.load_fonts_on_demand(font_context, &self.descriptor, character);
            }
            family
                .templates(font_context, &self.descriptor)
                .find_map(|template| {
                    template.font_if_matches(
                        font_context,
                        &self.descriptor,
                        template_predicate,
                        font_predicate,
                    )
                })
        })
    }

    /// Attempts to find a suitable fallback font which matches the given `template_predicate` and
    /// `font_predicate` using the system font list. The default family (i.e. "serif") will be tried
    /// first, followed by platform-specific family names. If a `codepoint` is provided, then its
    /// Unicode block may be used to refine
    /// the list of family names which will be tried.
    fn find_fallback_using_system_font_list(
        &self,
        font_context: &FontContext,
        options: FallbackFontSelectionOptions,
        template_predicate: &impl Fn(FontTemplateRef) -> bool,
        font_predicate: &impl Fn(&FontRef) -> bool,
    ) -> Option<FontRef> {
        iter::once(FontFamilyDescriptor::default())
            .chain(
                fallback_font_families(options)
                    .into_iter()
                    .map(|family_name| {
                        let family = SingleFontFamily::FamilyName(FamilyName {
                            name: family_name.into(),
                            syntax: FontFamilyNameSyntax::Quoted,
                        });
                        FontFamilyDescriptor::new(family, FontSearchScope::Local)
                    }),
            )
            .find_map(|family_descriptor| {
                FontGroupFamily::from(family_descriptor)
                    .templates(font_context, &self.descriptor)
                    .find_map(|template| {
                        template.font_if_matches(
                            font_context,
                            &self.descriptor,
                            template_predicate,
                            font_predicate,
                        )
                    })
            })
    }
}

/// A [`FontGroupFamily`] can have multiple associated `FontTemplate`s if it is a
/// "composite face", meaning that it is defined by multiple `@font-face`
/// declarations which vary only by their `unicode-range` descriptors. In this case,
/// font selection will select a single member that contains the necessary unicode
/// character. Unicode ranges are specified by the [`FontGroupFamilyTemplate::template`]
/// member.
#[derive(MallocSizeOf)]
struct FontGroupFamilyTemplate {
    #[ignore_malloc_size_of = "This measured in the FontContext template cache."]
    template: FontTemplateRef,
    #[ignore_malloc_size_of = "This measured in the FontContext font cache."]
    font: OnceLock<Option<FontRef>>,
}

impl From<FontTemplateRef> for FontGroupFamilyTemplate {
    fn from(template: FontTemplateRef) -> Self {
        Self {
            template,
            font: Default::default(),
        }
    }
}

impl FontGroupFamilyTemplate {
    fn font(
        &self,
        font_context: &FontContext,
        font_descriptor: &FontDescriptor,
    ) -> Option<FontRef> {
        self.font
            .get_or_init(|| font_context.font(self.template.clone(), font_descriptor))
            .clone()
    }

    fn font_if_matches(
        &self,
        font_context: &FontContext,
        font_descriptor: &FontDescriptor,
        template_predicate: &impl Fn(FontTemplateRef) -> bool,
        font_predicate: &impl Fn(&FontRef) -> bool,
    ) -> Option<FontRef> {
        if !template_predicate(self.template.clone()) {
            return None;
        }
        self.font(font_context, font_descriptor)
            .filter(font_predicate)
    }
}

/// A `FontGroupFamily` is a single font family in a `FontGroup`. It corresponds to one of the
/// families listed in the `font-family` CSS property. The corresponding font data is lazy-loaded,
/// only if actually needed. A single `FontGroupFamily` can have multiple fonts, in the case that
/// individual fonts only cover part of the Unicode range.
#[derive(MallocSizeOf)]
struct FontGroupFamily {
    family_descriptor: FontFamilyDescriptor,
    members: OnceLock<Vec<FontGroupFamilyTemplate>>,
    /// Added for Sanderling: the fonts that should be loaded once there is text for them.
    #[ignore_malloc_size_of = "Small, and shared with the FontContext"]
    fonts_on_demand: OnceLock<Vec<Arc<FontOnDemand>>>,
    /// The characters below 256 for which `fonts_on_demand` has been searched, one bit for each.
    #[ignore_malloc_size_of = "No allocation"]
    searched_characters: [AtomicU64; 4],
}

impl From<FontFamilyDescriptor> for FontGroupFamily {
    fn from(family_descriptor: FontFamilyDescriptor) -> Self {
        Self {
            family_descriptor,
            members: Default::default(),
            fonts_on_demand: Default::default(),
            searched_characters: Default::default(),
        }
    }
}

impl FontGroupFamily {
    fn local_or_web(family: &SingleFontFamily) -> FontGroupFamily {
        FontFamilyDescriptor::new(family.clone(), FontSearchScope::Any).into()
    }

    /// Added for Sanderling: starts to load the fonts that this character should be drawn with.
    fn load_fonts_on_demand(
        &self,
        font_context: &FontContext,
        font_descriptor: &FontDescriptor,
        character: char,
    ) {
        let fonts = self.fonts_on_demand.get_or_init(|| {
            font_context.matching_fonts_on_demand(font_descriptor, &self.family_descriptor)
        });
        if fonts.is_empty() {
            return;
        }
        if let Some(bits) = self.searched_characters.get(character as usize / 64) {
            let bit = 1 << (character as usize % 64);
            if bits.load(Ordering::Relaxed) & bit != 0 ||
                bits.fetch_or(bit, Ordering::Relaxed) & bit != 0
            {
                return;
            }
        }
        for font in fonts {
            if font.template.char_in_unicode_range(character) {
                font_context.fonts_on_demand().load(font);
            }
        }
    }

    fn templates(
        &self,
        font_context: &FontContext,
        font_descriptor: &FontDescriptor,
    ) -> impl Iterator<Item = &FontGroupFamilyTemplate> {
        self.members
            .get_or_init(|| {
                font_context
                    .matching_templates(font_descriptor, &self.family_descriptor)
                    .into_iter()
                    .map(Into::into)
                    .collect()
            })
            .iter()
    }
}

/// The scope within which we will look for a font.
#[derive(Clone, Debug, Deserialize, Eq, Hash, MallocSizeOf, PartialEq, Serialize)]
pub enum FontSearchScope {
    /// All fonts will be searched, including those specified via `@font-face` rules.
    Any,

    /// Only local system fonts will be searched.
    Local,
}

/// The font family parameters for font selection.
#[derive(Clone, Debug, Deserialize, Eq, Hash, MallocSizeOf, PartialEq, Serialize)]
pub struct FontFamilyDescriptor {
    pub(crate) family: SingleFontFamily,
    pub(crate) scope: FontSearchScope,
}

impl FontFamilyDescriptor {
    pub fn new(family: SingleFontFamily, scope: FontSearchScope) -> FontFamilyDescriptor {
        FontFamilyDescriptor { family, scope }
    }

    fn default() -> FontFamilyDescriptor {
        FontFamilyDescriptor {
            family: SingleFontFamily::Generic(GenericFontFamily::None),
            scope: FontSearchScope::Local,
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct FontBaseline {
    pub ideographic_baseline: f32,
    pub alphabetic_baseline: f32,
    pub hanging_baseline: f32,
}

/// Given a mapping array `mapping` and a value, map that value onto
/// the value specified by the array. For instance, for FontConfig
/// values of weights, we would map these onto the CSS [0..1000] range
/// by creating an array as below. Values that fall between two mapped
/// values, will be adjusted by the weighted mean.
///
/// ```ignore
/// let mapping = [
///     (0., 0.),
///     (FC_WEIGHT_REGULAR as f64, 400 as f64),
///     (FC_WEIGHT_BOLD as f64, 700 as f64),
///     (FC_WEIGHT_EXTRABLACK as f64, 1000 as f64),
/// ];
/// let mapped_weight = apply_font_config_to_style_mapping(&mapping, weight as f64);
/// ```
#[cfg(all(
    any(target_os = "linux", target_os = "macos", target_os = "freebsd"),
    not(target_env = "ohos")
))]
pub(crate) fn map_platform_values_to_style_values(mapping: &[(f64, f64)], value: f64) -> f64 {
    if value < mapping[0].0 {
        return mapping[0].1;
    }

    for window in mapping.windows(2) {
        let (font_config_value_a, css_value_a) = window[0];
        let (font_config_value_b, css_value_b) = window[1];

        if value >= font_config_value_a && value <= font_config_value_b {
            let ratio = (value - font_config_value_a) / (font_config_value_b - font_config_value_a);
            return css_value_a + ((css_value_b - css_value_a) * ratio);
        }
    }

    mapping[mapping.len() - 1].1
}

/// <https://drafts.csswg.org/css-fonts-4/#apply-font-matching-variations>
fn compute_variations(
    descriptor: &FontDescriptor,
    template: &FontTemplateRef,
    variation_axes: VariationAxes,
) -> Vec<FontVariation> {
    let font_face_rule = template.font_face_rule();

    // The steps in this algorithm are inverted order because they are listed in ascending order of precedence.
    let mut variations: Vec<FontVariation> = vec![];

    let mut add_variation = |variation: FontVariation| {
        if !variations
            .iter()
            .any(|existing_variation| existing_variation.tag == variation.tag)
        {
            variations.push(variation);
        }
    };

    // Step 12. Font variations implied by the value of the font-variation-settings property are applied.
    // These values should be clamped to the values that are supported by the font.
    // NOTE: Clamping happens inside the PlatformFont.
    descriptor
        .variation_settings
        .iter()
        .copied()
        .for_each(&mut add_variation);

    // Step 9. Font variations implied by the value of the font-optical-sizing property are applied.
    // NOTE The precise behaviour of font-optical-sizing:auto is not defined.
    // We choose to set "opsz" to the font size if it's not already set elsewhere. This is the easiest
    // at the end of this function, so we move this step down.

    if let Some(font_face_rule) = &font_face_rule {
        // Step 6. If the font is defined via an @font-face rule, the font variations implied by the font-variation-settings
        // descriptor in the @font-face rule are applied.
        if let Some(variation_settings) =
            font_face_rule.descriptors.font_variation_settings.as_ref()
        {
            variation_settings
                .0
                .iter()
                .map(|variation| FontVariation {
                    tag: variation.tag.0,
                    value: variation.value.get().expect(
                        "The value is enforced to be resolvable at parse time \
                        (see FontVariationSettings::parse_for_font_face_rule).",
                    ),
                })
                .for_each(&mut add_variation);
        }
    }

    // Step 2. Font variations as enabled by the font-weight, font-width, and font-style properties are applied.
    //
    // The application of the value enabled by font-style is affected by font selection, because this property might
    // select an italic or an oblique font. The value applied is the closest matching value as determined by the font
    // matching algorithm. User agents must apply at most one value due to the font-style property; both "ital" and
    // "slnt" values must not be set together.
    //
    // If the selected font is defined in an @font-face rule, then the values applied at this step should be clamped
    // to the value of the font-weight, font-width, and font-style descriptors in that @font-face rule.
    // TODO: Clamp weight/width to the descriptors from the @font-face rule, if any
    add_variation(FontVariation {
        tag: WGHT.to_u32(),
        value: descriptor.weight.value(),
    });

    add_variation(FontVariation {
        tag: WDTH.to_u32(),
        value: descriptor.width.0.to_float(),
    });

    if variation_axes.intersects(VariationAxes::ITAL | VariationAxes::SLNT) {
        let clamped_font_style = font_face_rule
            .as_ref()
            .and_then(|font_face_rule| font_face_rule.descriptors.font_style.as_ref())
            .map(|font_style_range| {
                let computed_font_style_range =
                    font_style_range.compute().expect("never returns None");

                if computed_font_style_range.0 == FontStyle::ITALIC {
                    debug_assert_eq!(computed_font_style_range.1, FontStyle::ITALIC);
                    return FontStyle::ITALIC;
                }
                debug_assert_ne!(computed_font_style_range.1, FontStyle::ITALIC);

                let specified_angle = if descriptor.style == FontStyle::ITALIC {
                    FontStyle::DEFAULT_OBLIQUE_DEGREES as f32
                } else {
                    descriptor.style.oblique_degrees()
                };

                let clamped_angle = specified_angle
                    .min(computed_font_style_range.1.oblique_degrees())
                    .max(computed_font_style_range.0.oblique_degrees());
                FontStyle::oblique(clamped_angle)
            })
            .unwrap_or(descriptor.style);

        // TODO: We should recognize when a font has neither a ital nor a slnt axis and then
        // synthesize an appropriate font face if allowed by font-synthesis.

        // When both a `ital` and a `slnt` axis are available then we prefer `ital` for
        // `font-style: italic` and `slnt` for `font-style: oblique`.
        let use_ital_axis = (variation_axes.contains(VariationAxes::ITAL) &&
            clamped_font_style == FontStyle::ITALIC) ||
            !variation_axes.contains(VariationAxes::SLNT);
        if use_ital_axis {
            add_variation(FontVariation {
                tag: ITAL.to_u32(),
                value: (clamped_font_style != FontStyle::NORMAL) as u32 as f32,
            });
        } else {
            // Note: CSS and OpenType measure slnt in opposite directions, so we need to negate the
            // angles.
            if clamped_font_style == FontStyle::ITALIC {
                add_variation(FontVariation {
                    tag: SLNT.to_u32(),
                    value: (-FontStyle::DEFAULT_OBLIQUE_DEGREES) as f32,
                });
            } else {
                add_variation(FontVariation {
                    tag: SLNT.to_u32(),
                    value: -clamped_font_style.oblique_degrees(),
                });
            }
        }
    }

    // This is the implementation for Step 9. Refer to the note on Step 9 for an explanation of why it's here.
    if descriptor.optical_sizing == FontOpticalSizing::Auto {
        add_variation(FontVariation {
            tag: Tag::new(b"opsz").to_u32(),
            value: descriptor.pt_size.to_f32_px(),
        });
    }

    variations
}

bitflags! {
    #[derive(Clone, Copy, Debug)]
    struct VariationAxes: u8 {
        /// Whether the font has any variation axes at all.
        const IS_VARIABLE = 1;

        /// Whether the font as a `ital` axis.
        ///
        /// Never set without `IS_VARIABLE`.
        const ITAL = 1 << 1;

        /// Whether the font as a `slnt` axis.
        ///
        /// Never set without `IS_VARIABLE`.
        const SLNT = 1 << 2;
    }
}

impl VariationAxes {
    fn from_skrifa_font(font: &SkrifaFont) -> Self {
        let variation_axes = font.axes();
        if variation_axes.is_empty() {
            return VariationAxes::empty();
        }
        let mut result = VariationAxes::IS_VARIABLE;
        for axis in variation_axes.iter() {
            match axis.tag() {
                ITAL => result |= VariationAxes::ITAL,
                SLNT => result |= VariationAxes::SLNT,
                _ => {},
            }
        }

        result
    }
}

#[cfg(test)]
mod ink_tests {
    use super::{InkInBand, PathSink};

    #[test]
    fn ink_between_two_heights() {
        // A triangle that stands on its point, 10 wide at the height 0 and ending at -10.
        let ink = |lower, upper| {
            let mut band = InkInBand::new(lower, upper);
            band.move_to(0.0, 0.0);
            band.line_to(10.0, 0.0);
            band.line_to(5.0, -10.0);
            band.close();
            band.ink
        };
        assert_eq!(ink(-4.0, -2.0), Some((1.0, 9.0)));
        assert_eq!(ink(-14.0, -11.0), None);
        assert_eq!(ink(1.0, 2.0), None);

        // A round letter that only just reaches into the band.
        let mut band = InkInBand::new(-3.0, -1.0);
        band.move_to(0.0, 0.0);
        band.quad_to(5.0, -4.0, 10.0, 0.0);
        band.close();
        let (left, right) = band.ink.unwrap();
        assert!(left > 0.5 && left < 4.0 && right > 6.0 && right < 9.5);
    }
}
