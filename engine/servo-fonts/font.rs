/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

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
use fonts_traits::{FontDescriptor, FontFaceRuleInfo, SkrifaFont};
use hashlink::LruCache;
use icu_locale_core::subtags::Language;
use icu_properties::props::{EnumeratedProperty, GeneralCategory};
use log::debug;
use malloc_size_of_derive::MallocSizeOf;
use parking_lot::RwLock;
use read_fonts::TableProvider;
use read_fonts::collections::int_set::Domain;
use read_fonts::model::glyph::outline::{DrawMemory, DrawOptions, PathSink};
use read_fonts::tables::gpos::{
    CursivePos, PairPos, PositionSubtables, ValueFormat, ValueRecord,
};
use read_fonts::tables::gsub::{LigatureSubst, ReverseChainSingleSubst, SubstitutionSubtables};
use read_fonts::tables::kern::SubtableKind as KernSubtableKind;
use read_fonts::tables::layout::{
    ChainedSequenceContext, FeatureList, LookupFlag, ScriptList, SequenceContext,
};
use read_fonts::types::{GlyphId as RfGlyphId, GlyphId16, Tag};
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
use crate::platform::font::{FontTable, PlatformFont};
use crate::platform::font_list::fallback_font_families;
use crate::{
    EmojiPresentationPreference, FallbackFontSelectionOptions, FontContext, FontData,
    FontDataAndIndex, FontDataError, FontIdentifier, FontTemplateRef, FontTemplateRefMethods,
    GlyphId, GlyphShapingResult, LocalFontIdentifier, ShapedGlyph, ShapedText, Shaper,
    compute_used_font_features,
};

pub const LAST_RESORT_GLYPH_ADVANCE: FractionalPixel = 10.0;

/// The maximum byte length of strings to store in the shaping cache. Longer strings
/// increase the cache's memory usage more and rarely lead to cache hits. When strings
/// are longer, it is less likely that they will be shaped twice. Before changing this
/// value, you should be ensure that it does not cause a regression in Speedometer.
const MAXIMUM_SHAPE_CACHE_STRING_BYTE_LENGTH: usize = 4096;

/// The maximum number of entries to keep in the shape cache. Before changing this
/// value you should ensure that the change does not regress Speedometer.
/// Sanderling: increased to 8192 to hold both whole-run and word-level shaping entries
/// on long documents (e.g. Editor-TipTap) without thrashing common words.
const MAXIMUM_SHAPE_CACHE_ENTRIES: usize = 8192;

/// Sanderling: Minimum run length (in bytes) to attempt word-level shaping cache splitting.
const MIN_WORD_SPLIT_BYTE_LENGTH: usize = 48;

/// Sanderling: Maximum byte length of an individual word chunk stored in the shaping cache.
const MAX_WORD_CACHE_BYTE_LENGTH: usize = 128;

/// Sanderling: Sentinel values for the lock-free Latin-1 `glyph_index` cache on [`Font`].
const LATIN1_GLYPH_UNCACHED: u32 = u32::MAX;
const LATIN1_GLYPH_MISSING: u32 = u32::MAX - 1;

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

#[derive(Debug, Default)]
struct CachedShapeData {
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
    /// Sanderling: Lock-free cache for ASCII and Latin-1 `glyph_index` lookups (`codepoint < 256`).
    latin1_glyphs: [AtomicU32; 256],
    /// Sanderling: Lock-free cache for low glyph ID `glyph_h_advance` lookups (`glyph_id < 256`),
    /// stored as `f64::to_bits`.
    low_glyph_advances: [AtomicU64; 256],
    /// Sanderling: Cached OpenType/kern space-barrier analysis telling `shape_text` whether
    /// LTR Latin runs can be split after `' '` into cached words with 100% bit-exact results.
    space_split_policy: OnceLock<SpaceSplitPolicy>,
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
        descriptor: FontDescriptor,
        data: Option<FontData>,
        synthesized_small_caps: Option<FontRef>,
        skrifa_font_cache: &SkrifaFontCache,
    ) -> Result<Font, &'static str> {
        let mut handle =
            PlatformFont::new_from_template(template.clone(), Some(descriptor.pt_size), &data)?;

        let data_and_index = data
            .map(|data| OnceLock::from(FontDataAndIndex { data, index: 0 }))
            .unwrap_or_default();
        let Some(mut skrifa_font) =
            skrifa_font_cache.get(&template.identifier(), || handle.create_skrifa_font())
        else {
            return Err("Could not create Skrifa font for font");
        };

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
            latin1_glyphs: [const { AtomicU32::new(LATIN1_GLYPH_UNCACHED) }; 256],
            low_glyph_advances: [const { AtomicU64::new(LOW_GLYPH_ADVANCE_UNCACHED) }; 256],
            space_split_policy: OnceLock::new(),
            font_instance_key: Default::default(),
            synthesized_small_caps,
            has_color_bitmap_or_colr_table: OnceLock::new(),
            family_name: Default::default(),
        })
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
    #[inline]
    pub(crate) fn letter_spacing_for_character(&self, character: char) -> Au {
        // Sanderling: Avoid the ICU `GeneralCategory` lookup when `letter-spacing` is 0
        // (the overwhelmingly common case) or for ASCII (no ASCII char is in `Cf`).
        if self.letter_spacing == Au::zero() {
            return Au::zero();
        }
        if character.is_ascii() {
            return self.letter_spacing;
        }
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

/// Sanderling: Per-font policy describing whether LTR Latin text runs can be split right
/// after ASCII space `' '` into independently-shaped cached words without altering a single
/// glyph ID, advance, or offset.
#[derive(Clone, Copy)]
enum SpaceSplitPolicy {
    Never,
    /// Bit `c` is `0` iff codepoint `c < 256` is safe to start a new word right after `' '`
    /// (not a mark/control/ignorable, and has zero kerning adjustment after the space glyph).
    Allowed { unsafe_after_space: [u64; 4] },
}

impl SpaceSplitPolicy {
    /// Initial mask where only safe, non-mark, non-ignorable Latin-1 printable codepoints
    /// (`0x21..=0x7E`, `0xA1..=0xBF` minus spacing accents/soft-hyphen, and `0xC0..=0xFF`)
    /// have their bit cleared (`0`).
    fn base_unsafe_mask() -> [u64; 4] {
        let mut mask = [!0u64; 4];
        for cp in 0x21u8..=0x7Eu8 {
            mask[(cp >> 6) as usize] &= !(1u64 << (cp & 63));
        }
        for cp in 0xA1u8..=0xBFu8 {
            if !matches!(cp, 0xA8 | 0xAD | 0xAF | 0xB4 | 0xB8) {
                mask[(cp >> 6) as usize] &= !(1u64 << (cp & 63));
            }
        }
        for cp in 0xC0u8..=0xFFu8 {
            mask[(cp >> 6) as usize] &= !(1u64 << (cp & 63));
        }
        mask
    }

    #[inline]
    fn is_safe_after_space(mask: &[u64; 4], bytes: &[u8], next_idx: usize) -> bool {
        let b1 = bytes[next_idx];
        let cp = if b1 < 0x80 {
            b1
        } else if b1 == 0xC2 && next_idx + 1 < bytes.len() {
            bytes[next_idx + 1]
        } else if b1 == 0xC3 && next_idx + 1 < bytes.len() {
            bytes[next_idx + 1].wrapping_add(0x40)
        } else {
            return false;
        };
        (mask[(cp >> 6) as usize] & (1u64 << (cp & 63))) == 0
    }
}

/// Sanderling: Default-enabled OpenType features for LTR Latin shaping in HarfRust.
fn is_default_latin_ot_feature(tag: Tag) -> bool {
    matches!(
        &tag.to_be_bytes(),
        b"abvm"
            | b"blwm"
            | b"calt"
            | b"ccmp"
            | b"clig"
            | b"curs"
            | b"dist"
            | b"dnom"
            | b"frac"
            | b"Harf"
            | b"HARF"
            | b"Buzz"
            | b"BUZZ"
            | b"kern"
            | b"liga"
            | b"locl"
            | b"ltra"
            | b"ltrm"
            | b"mark"
            | b"mkmk"
            | b"numr"
            | b"rclt"
            | b"rlig"
            | b"rvrn"
    )
}

/// Sanderling: Collects lookup indices reachable from `latn`/`DFLT`/`dflt` default features.
/// Returns `None` if tables cannot be read or if `rand` (index-dependent) is present.
fn collect_latin_default_lookups(
    script_list: &ScriptList<'_>,
    feature_list: &FeatureList<'_>,
    lookup_count: usize,
) -> Option<Vec<bool>> {
    let mut used = vec![false; lookup_count];
    let feature_records = feature_list.feature_records();
    let feature_data = feature_list.offset_data();
    let mut mark_feature = |feat_idx: u16, required: bool| -> Option<()> {
        let rec = feature_records.get(feat_idx as usize)?;
        let tag = rec.feature_tag();
        if tag == Tag::new(b"rand") {
            return None;
        }
        if !required && !is_default_latin_ot_feature(tag) {
            return Some(());
        }
        let feature = rec.feature(feature_data).ok()?;
        for lookup_idx in feature.lookup_list_indices() {
            if let Some(slot) = used.get_mut(lookup_idx.get() as usize) {
                *slot = true;
            }
        }
        Some(())
    };

    let mut visit_lang_sys = |lang_sys: read_fonts::tables::layout::LangSys<'_>| -> Option<()> {
        let req = lang_sys.required_feature_index();
        if req != 0xFFFF {
            mark_feature(req, true)?;
        }
        for feat_idx in lang_sys.feature_indices() {
            mark_feature(feat_idx.get(), false)?;
        }
        Some(())
    };

    for script_tag in [Tag::new(b"latn"), Tag::new(b"DFLT"), Tag::new(b"dflt")] {
        let Some(script_idx) = script_list.index_for_tag(script_tag) else {
            continue;
        };
        let script = script_list.get(script_idx).ok()?.element;
        if let Some(default_lang_sys) = script.default_lang_sys() {
            visit_lang_sys(default_lang_sys.ok()?)?;
        }
        let script_data = script.offset_data();
        for lang_rec in script.lang_sys_records() {
            visit_lang_sys(lang_rec.lang_sys(script_data).ok()?)?;
        }
    }

    Some(used)
}

#[inline]
fn value_record_is_non_zero(rec: &ValueRecord<'_>) -> bool {
    rec.x_placement().unwrap_or(0) != 0 ||
        rec.y_placement().unwrap_or(0) != 0 ||
        rec.x_advance().unwrap_or(0) != 0 ||
        rec.y_advance().unwrap_or(0) != 0 ||
        rec.format().intersects(ValueFormat::ANY_DEVICE_OR_VARIDX)
}

fn seq_context_touches_space(ctx: &SequenceContext<'_>, space_gid: RfGlyphId) -> bool {
    let Ok(space_gid16) = u16::try_from(space_gid.to_u32()).map(GlyphId16::new) else {
        return true;
    };
    match ctx {
        SequenceContext::Format1(f1) => {
            let Ok(cov) = f1.coverage() else {
                return true;
            };
            if cov.get(space_gid).is_some() {
                return true;
            }
            for rule_set in f1.seq_rule_sets().iter().flatten() {
                let Ok(rule_set) = rule_set else {
                    return true;
                };
                for rule in rule_set.seq_rules().iter() {
                    let Ok(rule) = rule else {
                        return true;
                    };
                    if rule.input_sequence().iter().any(|g| g.get() == space_gid16) {
                        return true;
                    }
                }
            }
            false
        },
        SequenceContext::Format2(f2) => {
            let (Ok(cov), Ok(class_def)) = (f2.coverage(), f2.class_def()) else {
                return true;
            };
            if cov.get(space_gid).is_some() {
                return true;
            }
            let space_class = class_def.get(space_gid) as u16;
            for rule_set in f2.class_seq_rule_sets().iter().flatten() {
                let Ok(rule_set) = rule_set else {
                    return true;
                };
                for rule in rule_set.class_seq_rules().iter() {
                    let Ok(rule) = rule else {
                        return true;
                    };
                    if rule.input_sequence().iter().any(|c| c.get() == space_class) {
                        return true;
                    }
                }
            }
            false
        },
        SequenceContext::Format3(f3) => f3
            .coverages()
            .iter()
            .any(|cov| cov.map_or(true, |c| c.get(space_gid).is_some())),
        _ => true,
    }
}

fn chained_seq_context_touches_space(
    ctx: &ChainedSequenceContext<'_>,
    space_gid: RfGlyphId,
) -> bool {
    let Ok(space_gid16) = u16::try_from(space_gid.to_u32()).map(GlyphId16::new) else {
        return true;
    };
    match ctx {
        ChainedSequenceContext::Format1(f1) => {
            let Ok(cov) = f1.coverage() else {
                return true;
            };
            if cov.get(space_gid).is_some() {
                return true;
            }
            for rule_set in f1.chained_seq_rule_sets().iter().flatten() {
                let Ok(rule_set) = rule_set else {
                    return true;
                };
                for rule in rule_set.chained_seq_rules().iter() {
                    let Ok(rule) = rule else {
                        return true;
                    };
                    if rule.backtrack_sequence().iter().any(|g| g.get() == space_gid16) ||
                        rule.input_sequence().iter().any(|g| g.get() == space_gid16) ||
                        rule.lookahead_sequence().iter().any(|g| g.get() == space_gid16)
                    {
                        return true;
                    }
                }
            }
            false
        },
        ChainedSequenceContext::Format2(f2) => {
            let (Ok(cov), Ok(bt_def), Ok(in_def), Ok(la_def)) = (
                f2.coverage(),
                f2.backtrack_class_def(),
                f2.input_class_def(),
                f2.lookahead_class_def(),
            ) else {
                return true;
            };
            if cov.get(space_gid).is_some() {
                return true;
            }
            let space_bt = bt_def.get(space_gid) as u16;
            let space_in = in_def.get(space_gid) as u16;
            let space_la = la_def.get(space_gid) as u16;
            for rule_set in f2.chained_class_seq_rule_sets().iter().flatten() {
                let Ok(rule_set) = rule_set else {
                    return true;
                };
                for rule in rule_set.chained_class_seq_rules().iter() {
                    let Ok(rule) = rule else {
                        return true;
                    };
                    if rule.backtrack_sequence().iter().any(|c| c.get() == space_bt) ||
                        rule.input_sequence().iter().any(|c| c.get() == space_in) ||
                        rule.lookahead_sequence().iter().any(|c| c.get() == space_la)
                    {
                        return true;
                    }
                }
            }
            false
        },
        ChainedSequenceContext::Format3(f3) => {
            f3.backtrack_coverages()
                .iter()
                .any(|cov| cov.map_or(true, |c| c.get(space_gid).is_some())) ||
                f3.input_coverages()
                    .iter()
                    .any(|cov| cov.map_or(true, |c| c.get(space_gid).is_some())) ||
                f3.lookahead_coverages()
                    .iter()
                    .any(|cov| cov.map_or(true, |c| c.get(space_gid).is_some()))
        },
        _ => true,
    }
}

/// Sanderling: Adapter presenting a slice of already-shaped LTR word chunks as a single
/// [`GlyphShapingResult`] so `ShapedText::with_shaped_glyph_data` can reconstruct exact
/// ligature/multi-glyph clusters when any chunk has non-1:1 glyphs.
struct ChunkedGlyphShapingResult<'a> {
    chunks: &'a [&'a str],
    shaped: &'a [Arc<ShapedText>],
    total_glyphs: usize,
}

impl GlyphShapingResult for ChunkedGlyphShapingResult<'_> {
    fn len(&self) -> usize {
        self.total_glyphs
    }

    fn is_rtl(&self) -> bool {
        false
    }

    fn iter(&self) -> impl Iterator<Item = ShapedGlyph> {
        let mut chunk_byte_offset = 0usize;
        self.chunks
            .iter()
            .zip(self.shaped.iter())
            .flat_map(move |(&chunk_str, shaped_chunk)| {
                let base_offset = chunk_byte_offset;
                chunk_byte_offset += chunk_str.len();
                let mut char_indices = chunk_str.char_indices();
                let mut prev_byte_offset = base_offset;
                let chunk_end = chunk_str.len();
                shaped_chunk.glyphs().map(move |glyph| {
                    let cc = glyph.character_count().0 as usize;
                    let string_byte_offset = if cc == 0 {
                        prev_byte_offset
                    } else {
                        let rel = char_indices.next().map_or(chunk_end, |(idx, _)| idx);
                        for _ in 1..cc {
                            char_indices.next();
                        }
                        prev_byte_offset = base_offset + rel;
                        prev_byte_offset
                    };
                    ShapedGlyph {
                        glyph_id: glyph.id(),
                        string_byte_offset,
                        advance: glyph.advance(),
                        offset: glyph.offset(),
                    }
                })
            })
    }
}

/// Sanderling: Assemble independently-shaped LTR word chunks into one [`ShapedText`].
/// Uses a direct `add_glyph` loop for the 99% 1:1 case and falls back to
/// `ShapedText::with_shaped_glyph_data` with zero spacing when ligatures or multi-glyph
/// clusters are present.
fn assemble_shaped_chunks(
    text: &str,
    options: &ShapingOptions,
    chunks: &[&str],
    shaped: &[Arc<ShapedText>],
) -> ShapedText {
    let total_glyphs: usize = shaped.iter().map(|s| s.glyph_count()).sum();
    let all_counts_match = chunks.iter().zip(shaped.iter()).all(|(chunk_str, s)| {
        let count = s.glyph_count();
        count == s.character_count().0 as usize &&
            (!chunk_str.is_ascii() || count == chunk_str.len())
    });

    if all_counts_match {
        let mut store = ShapedText::new(total_glyphs, false);
        let mut ok = true;
        'outer: for (&chunk_str, shaped_chunk) in chunks.iter().zip(shaped.iter()) {
            if chunk_str.is_ascii() {
                for (&byte, glyph) in chunk_str.as_bytes().iter().zip(shaped_chunk.glyphs()) {
                    if glyph.character_count().0 != 1 {
                        ok = false;
                        break 'outer;
                    }
                    let sg = ShapedGlyph {
                        glyph_id: glyph.id(),
                        string_byte_offset: 0,
                        advance: glyph.advance(),
                        offset: glyph.offset(),
                    };
                    store.add_glyph(byte as char, &sg);
                }
            } else {
                for (ch, glyph) in chunk_str.chars().zip(shaped_chunk.glyphs()) {
                    if glyph.character_count().0 != 1 {
                        ok = false;
                        break 'outer;
                    }
                    let sg = ShapedGlyph {
                        glyph_id: glyph.id(),
                        string_byte_offset: 0,
                        advance: glyph.advance(),
                        offset: glyph.offset(),
                    };
                    store.add_glyph(ch, &sg);
                }
            }
        }
        if ok {
            return store;
        }
    }

    // Fallback for chunks containing ligatures (e.g. `fi`/`fl`) or multi-glyph clusters:
    // spacing was already applied when each chunk was shaped, so replay with zero spacing.
    let mut zero_spacing = options.clone();
    zero_spacing.letter_spacing = Au::zero();
    zero_spacing.word_spacing = Au::zero();
    let adapter = ChunkedGlyphShapingResult {
        chunks,
        shaped,
        total_glyphs,
    };
    ShapedText::with_shaped_glyph_data(text, &zero_spacing, &adapter)
}

impl Font {
    /// Sanderling: Inspects the font's `kern`, `GPOS`, `GSUB`, `GDEF`, and AAT tables once
    /// to determine which Latin-1 characters can safely begin a new word right after `' '`.
    fn space_split_policy(&self) -> SpaceSplitPolicy {
        *self
            .space_split_policy
            .get_or_init(|| self.compute_space_split_policy())
    }

    fn compute_space_split_policy(&self) -> SpaceSplitPolicy {
        let Some(space_gid_u32) = self.glyph_index(' ') else {
            return SpaceSplitPolicy::Never;
        };
        let Ok(space_gid16_raw) = u16::try_from(space_gid_u32) else {
            return SpaceSplitPolicy::Never;
        };
        let space_gid = RfGlyphId::new(space_gid_u32);
        let space_gid16 = GlyphId16::new(space_gid16_raw);
        let tables = self.skrifa_font().tables();

        // AAT state machines can span space arbitrarily; keep them on the unsplit path.
        if tables.morx().is_ok() || tables.mort().is_ok() || tables.kerx().is_ok() {
            return SpaceSplitPolicy::Never;
        }

        let mut unsafe_after_space = SpaceSplitPolicy::base_unsafe_mask();

        // Precompute Latin-1 glyph IDs for the candidate characters (at most 185 codepoints).
        let mut candidate_gids = [0u32; 256];
        for cp in 0u8..=255u8 {
            if (unsafe_after_space[(cp >> 6) as usize] & (1u64 << (cp & 63))) == 0 {
                candidate_gids[cp as usize] = self.glyph_index(cp as char).unwrap_or(0);
            }
        }

        // Exclude any glyph classified as a Mark (class 3) in GDEF.
        if let Ok(gdef) = tables.gdef() &&
            let Some(Ok(class_def)) = gdef.glyph_class_def()
        {
            if class_def.get(space_gid) == 3 {
                return SpaceSplitPolicy::Never;
            }
            for cp in 0u8..=255u8 {
                if (unsafe_after_space[(cp >> 6) as usize] & (1u64 << (cp & 63))) == 0 &&
                    class_def.get(RfGlyphId::new(candidate_gids[cp as usize])) == 3
                {
                    unsafe_after_space[(cp >> 6) as usize] |= 1u64 << (cp & 63);
                }
            }
        }

        // Check legacy horizontal `kern` subtables for `(space_gid, right)` pairs.
        if let Ok(kern) = tables.kern() {
            for subtable in kern.subtables() {
                let Ok(subtable) = subtable else {
                    return SpaceSplitPolicy::Never;
                };
                if !subtable.is_horizontal() {
                    continue;
                }
                match subtable.kind() {
                    Ok(KernSubtableKind::Format0(f0)) => {
                        let pairs = f0.pairs();
                        let start = pairs.partition_point(|p| p.left() < space_gid16);
                        if start < pairs.len() && pairs[start].left() == space_gid16 {
                            let end = start +
                                pairs[start..].partition_point(|p| p.left() == space_gid16);
                            let space_pairs = &pairs[start..end];
                            for cp in 0u8..=255u8 {
                                if (unsafe_after_space[(cp >> 6) as usize] & (1u64 << (cp & 63))) !=
                                    0
                                {
                                    continue;
                                }
                                let Ok(gid16) = u16::try_from(candidate_gids[cp as usize]) else {
                                    unsafe_after_space[(cp >> 6) as usize] |= 1u64 << (cp & 63);
                                    continue;
                                };
                                let gid16 = GlyphId16::new(gid16);
                                if let Ok(idx) =
                                    space_pairs.binary_search_by_key(&gid16, |p| p.right()) &&
                                    space_pairs[idx].value() != 0
                                {
                                    unsafe_after_space[(cp >> 6) as usize] |= 1u64 << (cp & 63);
                                }
                            }
                        }
                    },
                    _ => return SpaceSplitPolicy::Never,
                }
            }
        }

        let has_variations = !self.variations().is_empty();

        // Check `GPOS` default Latin lookups for space kerning / cursive / contextual rules.
        if let Ok(gpos) = tables.gpos() {
            if has_variations && gpos.feature_variations().is_some() {
                return SpaceSplitPolicy::Never;
            }
            let (Ok(script_list), Ok(feature_list), Ok(lookup_list)) =
                (gpos.script_list(), gpos.feature_list(), gpos.lookup_list())
            else {
                return SpaceSplitPolicy::Never;
            };
            let Some(used) = collect_latin_default_lookups(
                &script_list,
                &feature_list,
                lookup_list.lookup_count() as usize,
            ) else {
                return SpaceSplitPolicy::Never;
            };
            let lookups = lookup_list.lookups();
            for (idx, is_used) in used.into_iter().enumerate() {
                if !is_used {
                    continue;
                }
                let Ok(lookup) = lookups.get(idx) else {
                    return SpaceSplitPolicy::Never;
                };
                if lookup.lookup_flag().contains(LookupFlag::IGNORE_BASE_GLYPHS) {
                    return SpaceSplitPolicy::Never;
                }
                let Ok(subtables) = lookup.subtables() else {
                    return SpaceSplitPolicy::Never;
                };
                match subtables {
                    PositionSubtables::Single(_) |
                    PositionSubtables::MarkToBase(_) |
                    PositionSubtables::MarkToLig(_) |
                    PositionSubtables::MarkToMark(_) |
                    PositionSubtables::EmptyExtension => {},
                    PositionSubtables::Pair(pair_subtables) => {
                        for subtable in pair_subtables.iter() {
                            let Ok(subtable) = subtable else {
                                return SpaceSplitPolicy::Never;
                            };
                            match subtable {
                                PairPos::Format1(p1) => {
                                    let Ok(cov) = p1.coverage() else {
                                        return SpaceSplitPolicy::Never;
                                    };
                                    if let Some(cov_idx) = cov.get(space_gid) {
                                        let Ok(pair_set) = p1.pair_sets().get(cov_idx as usize)
                                        else {
                                            return SpaceSplitPolicy::Never;
                                        };
                                        for cp in 0u8..=255u8 {
                                            if (unsafe_after_space[(cp >> 6) as usize] &
                                                (1u64 << (cp & 63))) !=
                                                0
                                            {
                                                continue;
                                            }
                                            let Ok(gid16) =
                                                u16::try_from(candidate_gids[cp as usize])
                                            else {
                                                unsafe_after_space[(cp >> 6) as usize] |=
                                                    1u64 << (cp & 63);
                                                continue;
                                            };
                                            if let Some(rec) = pair_set
                                                .find_pair_value_record(GlyphId16::new(gid16)) &&
                                                (value_record_is_non_zero(rec.value_record1()) ||
                                                    value_record_is_non_zero(rec.value_record2()))
                                            {
                                                unsafe_after_space[(cp >> 6) as usize] |=
                                                    1u64 << (cp & 63);
                                            }
                                        }
                                    }
                                },
                                PairPos::Format2(p2) => {
                                    let Ok(cov) = p2.coverage() else {
                                        return SpaceSplitPolicy::Never;
                                    };
                                    if cov.get(space_gid).is_some() {
                                        let (Ok(cd1), Ok(cd2)) = (p2.class_def1(), p2.class_def2())
                                        else {
                                            return SpaceSplitPolicy::Never;
                                        };
                                        let c1 = cd1.get(space_gid) as u16;
                                        let records = p2.class_value_records();
                                        for cp in 0u8..=255u8 {
                                            if (unsafe_after_space[(cp >> 6) as usize] &
                                                (1u64 << (cp & 63))) !=
                                                0
                                            {
                                                continue;
                                            }
                                            let c2 = cd2
                                                .get(RfGlyphId::new(candidate_gids[cp as usize]))
                                                as u16;
                                            if let Some([r1, r2]) = records.get(c1, c2) &&
                                                (value_record_is_non_zero(&r1) ||
                                                    value_record_is_non_zero(&r2))
                                            {
                                                unsafe_after_space[(cp >> 6) as usize] |=
                                                    1u64 << (cp & 63);
                                            }
                                        }
                                    }
                                },
                                _ => return SpaceSplitPolicy::Never,
                            }
                        }
                    },
                    PositionSubtables::Cursive(cursive_subtables) => {
                        for subtable in cursive_subtables.iter() {
                            let Ok(subtable) = subtable else {
                                return SpaceSplitPolicy::Never;
                            };
                            match subtable {
                                CursivePos::Format1(c1) => {
                                    if c1
                                        .coverage()
                                        .map_or(true, |cov| cov.get(space_gid).is_some())
                                    {
                                        return SpaceSplitPolicy::Never;
                                    }
                                },
                                _ => return SpaceSplitPolicy::Never,
                            }
                        }
                    },
                    PositionSubtables::Contextual(ctx_subtables) => {
                        for subtable in ctx_subtables.iter() {
                            let Ok(subtable) = subtable else {
                                return SpaceSplitPolicy::Never;
                            };
                            if seq_context_touches_space(&subtable, space_gid) {
                                return SpaceSplitPolicy::Never;
                            }
                        }
                    },
                    PositionSubtables::ChainContextual(ctx_subtables) => {
                        for subtable in ctx_subtables.iter() {
                            let Ok(subtable) = subtable else {
                                return SpaceSplitPolicy::Never;
                            };
                            if chained_seq_context_touches_space(&subtable, space_gid) {
                                return SpaceSplitPolicy::Never;
                            }
                        }
                    },
                }
            }
        }

        // Check `GSUB` default Latin lookups for ligatures or contextual rules involving space.
        if let Ok(gsub) = tables.gsub() {
            if has_variations && gsub.feature_variations().is_some() {
                return SpaceSplitPolicy::Never;
            }
            let (Ok(script_list), Ok(feature_list), Ok(lookup_list)) =
                (gsub.script_list(), gsub.feature_list(), gsub.lookup_list())
            else {
                return SpaceSplitPolicy::Never;
            };
            let Some(used) = collect_latin_default_lookups(
                &script_list,
                &feature_list,
                lookup_list.lookup_count() as usize,
            ) else {
                return SpaceSplitPolicy::Never;
            };
            let lookups = lookup_list.lookups();
            for (idx, is_used) in used.into_iter().enumerate() {
                if !is_used {
                    continue;
                }
                let Ok(lookup) = lookups.get(idx) else {
                    return SpaceSplitPolicy::Never;
                };
                if lookup.lookup_flag().contains(LookupFlag::IGNORE_BASE_GLYPHS) {
                    return SpaceSplitPolicy::Never;
                }
                let Ok(subtables) = lookup.subtables() else {
                    return SpaceSplitPolicy::Never;
                };
                match subtables {
                    SubstitutionSubtables::Single(_) |
                    SubstitutionSubtables::Multiple(_) |
                    SubstitutionSubtables::Alternate(_) |
                    SubstitutionSubtables::EmptyExtension => {},
                    SubstitutionSubtables::Ligature(lig_subtables) => {
                        for subtable in lig_subtables.iter() {
                            let Ok(subtable) = subtable else {
                                return SpaceSplitPolicy::Never;
                            };
                            match subtable {
                                LigatureSubst::Format1(l1) => {
                                    if l1
                                        .coverage()
                                        .map_or(true, |cov| cov.get(space_gid).is_some())
                                    {
                                        return SpaceSplitPolicy::Never;
                                    }
                                    for lig_set in l1.ligature_sets().iter() {
                                        let Ok(lig_set) = lig_set else {
                                            return SpaceSplitPolicy::Never;
                                        };
                                        for lig in lig_set.ligatures().iter() {
                                            let Ok(lig) = lig else {
                                                return SpaceSplitPolicy::Never;
                                            };
                                            if lig
                                                .component_glyph_ids()
                                                .iter()
                                                .any(|g| g.get() == space_gid16)
                                            {
                                                return SpaceSplitPolicy::Never;
                                            }
                                        }
                                    }
                                },
                                _ => return SpaceSplitPolicy::Never,
                            }
                        }
                    },
                    SubstitutionSubtables::Contextual(ctx_subtables) => {
                        for subtable in ctx_subtables.iter() {
                            let Ok(subtable) = subtable else {
                                return SpaceSplitPolicy::Never;
                            };
                            if seq_context_touches_space(&subtable, space_gid) {
                                return SpaceSplitPolicy::Never;
                            }
                        }
                    },
                    SubstitutionSubtables::ChainContextual(ctx_subtables) => {
                        for subtable in ctx_subtables.iter() {
                            let Ok(subtable) = subtable else {
                                return SpaceSplitPolicy::Never;
                            };
                            if chained_seq_context_touches_space(&subtable, space_gid) {
                                return SpaceSplitPolicy::Never;
                            }
                        }
                    },
                    SubstitutionSubtables::Reverse(rev_subtables) => {
                        for subtable in rev_subtables.iter() {
                            let Ok(subtable) = subtable else {
                                return SpaceSplitPolicy::Never;
                            };
                            match subtable {
                                ReverseChainSingleSubst::Format1(r1) => {
                                    if r1
                                        .coverage()
                                        .map_or(true, |cov| cov.get(space_gid).is_some()) ||
                                        r1.backtrack_coverages().iter().any(|cov| {
                                            cov.map_or(true, |c| c.get(space_gid).is_some())
                                        }) ||
                                        r1.lookahead_coverages().iter().any(|cov| {
                                            cov.map_or(true, |c| c.get(space_gid).is_some())
                                        })
                                    {
                                        return SpaceSplitPolicy::Never;
                                    }
                                },
                                _ => return SpaceSplitPolicy::Never,
                            }
                        }
                    },
                }
            }
        }

        SpaceSplitPolicy::Allowed { unsafe_after_space }
    }

    /// Sanderling: Splits long LTR Latin runs at safe `' '` boundaries, looks up all word
    /// chunks under a single read lock, shapes only unique missing words, assembles the
    /// combined [`ShapedText`], and caches newly shaped words under a single write lock.
    fn shape_text_by_words(
        &self,
        text: &str,
        options: &ShapingOptions,
        font_features: &[(Tag, u32)],
        cache_whole: bool,
    ) -> Option<Arc<ShapedText>> {
        let SpaceSplitPolicy::Allowed { unsafe_after_space } = self.space_split_policy() else {
            return None;
        };

        let bytes = text.as_bytes();
        let mut chunks: SmallVec<[&str; 32]> = SmallVec::new();
        let mut start = 0usize;
        let mut i = 0usize;
        while i + 1 < bytes.len() {
            if bytes[i] == b' ' &&
                SpaceSplitPolicy::is_safe_after_space(&unsafe_after_space, bytes, i + 1)
            {
                chunks.push(&text[start..i + 1]);
                start = i + 1;
            }
            i += 1;
        }
        if chunks.is_empty() {
            return None;
        }
        if start < bytes.len() {
            chunks.push(&text[start..]);
        }

        let mut resolved: Vec<Option<Arc<ShapedText>>> = Vec::with_capacity(chunks.len());
        let mut any_missing = false;
        {
            let cache = self.shaped_text_cache.read();
            for &chunk in &chunks {
                if chunk.len() <= MAX_WORD_CACHE_BYTE_LENGTH {
                    let lookup = ShapeCacheLookup {
                        text: chunk,
                        letter_spacing: options.letter_spacing,
                        word_spacing: options.word_spacing,
                        script: options.script,
                        language: &options.language,
                        language_override: options.language_override,
                        font_features,
                        flags: options.flags,
                    };
                    let hash = FxBuildHasher.hash_one(&lookup);
                    if let Some((_, shaped)) = cache
                        .raw_entry()
                        .from_hash(hash, |entry| entry.as_lookup() == lookup)
                    {
                        resolved.push(Some(shaped.clone()));
                        continue;
                    }
                }
                any_missing = true;
                resolved.push(None);
            }
        }

        let mut to_cache: Vec<(&str, Arc<ShapedText>)> = Vec::new();
        if any_missing {
            let shaper = self.shaper.get_or_init(|| Shaper::new(self));
            let mut newly_shaped: FxHashMap<&str, Arc<ShapedText>> = FxHashMap::default();
            for (&chunk, slot) in chunks.iter().zip(resolved.iter_mut()) {
                if slot.is_some() {
                    continue;
                }
                if chunk.len() <= MAX_WORD_CACHE_BYTE_LENGTH {
                    if let Some(existing) = newly_shaped.get(chunk) {
                        *slot = Some(existing.clone());
                        continue;
                    }
                    let shaped = Arc::new(shaper.shape_text(self, chunk, options, font_features));
                    newly_shaped.insert(chunk, shaped.clone());
                    to_cache.push((chunk, shaped.clone()));
                    *slot = Some(shaped);
                } else {
                    *slot = Some(Arc::new(shaper.shape_text(
                        self,
                        chunk,
                        options,
                        font_features,
                    )));
                }
            }
        }

        let shaped_chunks: Vec<Arc<ShapedText>> = resolved
            .into_iter()
            .map(|slot| slot.expect("all word chunks resolved"))
            .collect();
        let assembled = Arc::new(assemble_shaped_chunks(text, options, &chunks, &shaped_chunks));

        if !to_cache.is_empty() || cache_whole {
            let features_boxed: Box<[(Tag, u32)]> = font_features.into();
            let mut cache = self.shaped_text_cache.write();
            for (word, word_shaped) in to_cache {
                let entry = ShapeCacheEntry {
                    text: word.to_owned(),
                    letter_spacing: options.letter_spacing,
                    word_spacing: options.word_spacing,
                    script: options.script,
                    language: options.language.clone(),
                    language_override: options.language_override,
                    font_features: features_boxed.clone(),
                    flags: options.flags,
                };
                cache.insert(entry, word_shaped);
            }
            if cache_whole {
                let entry = ShapeCacheEntry {
                    text: text.to_owned(),
                    letter_spacing: options.letter_spacing,
                    word_spacing: options.word_spacing,
                    script: options.script,
                    language: options.language.clone(),
                    language_override: options.language_override,
                    font_features: features_boxed,
                    flags: options.flags,
                };
                cache.insert(entry, assembled.clone());
            }
        }

        Some(assembled)
    }

    #[servo_tracing::instrument(name = "Font::shape_text", skip_all)]
    pub fn shape_text(&self, text: &str, options: &ShapingOptions) -> Arc<ShapedText> {
        // Sanderling: Keep small feature lists on the stack and skip the temporary `FxHashMap`
        // in `compute_used_font_features` when no non-default features are active.
        let (is_default_features, font_features): (bool, SmallVec<[(Tag, u32); 8]>) = {
            let template = self.template.borrow();
            let font_face_rule = template.font_face_rule.as_deref();
            if has_default_font_features(options, font_face_rule) {
                (true, SmallVec::from_slice(&[(LIGA, 1), (CLIG, 1)]))
            } else {
                (
                    false,
                    compute_used_font_features(options, font_face_rule).collect(),
                )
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

        // Sanderling: For multi-word LTR Latin runs (including >4096 B paragraphs that bypass
        // whole-string caching), shape and cache at safe `' '` word boundaries so repeated
        // words hit the shaping cache even on first-pass renders.
        if text.len() > MIN_WORD_SPLIT_BYTE_LENGTH &&
            is_default_features &&
            !options.flags.contains(ShapingFlags::RTL_FLAG) &&
            matches!(
                options.script,
                Script::Latin | Script::Common | Script::Inherited
            ) &&
            let Some(shaped_text) =
                self.shape_text_by_words(text, options, &font_features, cacheable)
        {
            return shaped_text;
        }

        let shaped_text = Arc::new(self.shaper.get_or_init(|| Shaper::new(self)).shape_text(
            self,
            text,
            options,
            &font_features,
        ));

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
        // Sanderling: Lock-free fast path for ASCII and Latin-1 codepoints (`< 256`).
        if let Some(slot) = self.latin1_glyphs.get(codepoint as usize) {
            let cached = slot.load(Ordering::Relaxed);
            if cached != LATIN1_GLYPH_UNCACHED {
                return (cached != LATIN1_GLYPH_MISSING).then_some(cached);
            }

            let resolved_codepoint = self.resolve_variant_codepoint(codepoint);
            let glyph_index = self.handle.glyph_index(resolved_codepoint);
            let encoded = match glyph_index {
                Some(glyph) if glyph < LATIN1_GLYPH_MISSING => glyph,
                None => LATIN1_GLYPH_MISSING,
                Some(_) => LATIN1_GLYPH_UNCACHED,
            };
            if encoded != LATIN1_GLYPH_UNCACHED {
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

    #[inline]
    pub fn glyph_h_advance(&self, glyph_id: GlyphId) -> FractionalPixel {
        // Sanderling: Lock-free fast path for low glyph IDs (covers ASCII and common glyphs).
        if let Some(slot) = self.low_glyph_advances.get(glyph_id as usize) {
            let cached = slot.load(Ordering::Relaxed);
            if cached != LOW_GLYPH_ADVANCE_UNCACHED {
                return f64::from_bits(cached);
            }

            let new_width = self
                .handle
                .glyph_h_advance(glyph_id)
                .unwrap_or(LAST_RESORT_GLYPH_ADVANCE as FractionalPixel);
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

        let new_width = self
            .handle
            .glyph_h_advance(glyph_id)
            .unwrap_or(LAST_RESORT_GLYPH_ADVANCE as FractionalPixel);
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
    fallbacks: RwLock<FxHashMap<FallbackKey, FontRef>>,
    /// Sanderling: the primary font of the group, a 256-bit lock-free mask covering ASCII and
    /// Latin-1 codepoints resolved to it, and a 32-slot direct-mapped lock-free cache for
    /// frequent non-Latin-1 codepoints (e.g. typographic quotes/dashes). Fonts of a group
    /// never change once they are loaded.
    #[ignore_malloc_size_of = "This measured in the FontContext font cache."]
    primary_font: OnceLock<FontRef>,
    #[ignore_malloc_size_of = "No allocation"]
    latin1_characters: [AtomicU64; 4],
    #[ignore_malloc_size_of = "No allocation"]
    extra_primary_characters: [AtomicU32; 32],
    /// Sanderling: cached result of [`FontGroup::first`].
    #[ignore_malloc_size_of = "This measured in the FontContext font cache."]
    first_font: OnceLock<Option<FontRef>>,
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
            primary_font: Default::default(),
            latin1_characters: Default::default(),
            extra_primary_characters: [const { AtomicU32::new(0) }; 32],
            first_font: Default::default(),
        }
    }

    /// Finds the first font, or else the first fallback font, which contains a glyph for
    /// `codepoint`. If no such font is found, returns the first available font or fallback font
    /// (which will cause a "glyph not found" character to be rendered). If no font at all can be
    /// found, returns None.
    #[inline]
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
        let codepoint = if codepoint == '\t' { ' ' } else { codepoint };

        // Sanderling: O(1) lock-free fast path outlined from the cold fallback search so
        // callers avoid large prologues/register spills. `next_codepoint` only affects
        // presentation preference when it is VS15 (U+FE0E) or VS16 (U+FE0F).
        let next_is_selector = matches!(next_codepoint, Some('\u{FE0E}' | '\u{FE0F}'));
        if !next_is_selector {
            let cp = codepoint as u32;
            if cp < 256 {
                let bits = &self.latin1_characters[(cp >> 6) as usize];
                if bits.load(Ordering::Acquire) & (1u64 << (cp & 63)) != 0 {
                    return self.primary_font.get().cloned();
                }
            } else {
                let slot = ((cp ^ (cp >> 5)) & 31) as usize;
                if self.extra_primary_characters[slot].load(Ordering::Acquire) == cp {
                    return self.primary_font.get().cloned();
                }
            }
        }

        self.find_by_codepoint_slow(
            font_context,
            codepoint,
            next_codepoint,
            language,
            next_is_selector,
        )
    }

    #[cold]
    #[inline(never)]
    fn find_by_codepoint_slow(
        &self,
        font_context: &FontContext,
        codepoint: char,
        next_codepoint: Option<char>,
        language: Language,
        next_is_selector: bool,
    ) -> Option<FontRef> {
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
            |template: &FontTemplateRef| template.char_in_unicode_range(options.character);

        if let Some(font) = self.find(
            font_context,
            &char_in_template,
            &font_has_glyph_and_presentation,
            Some(options.character),
        ) {
            if !next_is_selector &&
                !should_look_for_small_caps &&
                self.primary_font.get_or_init(|| font.clone()) == &font
            {
                let cp = codepoint as u32;
                if cp < 256 {
                    let bits = &self.latin1_characters[(cp >> 6) as usize];
                    bits.fetch_or(1u64 << (cp & 63), Ordering::Release);
                } else {
                    let slot = ((cp ^ (cp >> 5)) & 31) as usize;
                    self.extra_primary_characters[slot].store(cp, Ordering::Release);
                }
            }
            return font_or_synthesized_small_caps(font);
        }

        let fallback_key = FallbackKey::new(&options);
        if let Some(fallback) = self.fallbacks.read().get(&fallback_key) &&
            char_in_template(&fallback.template) &&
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
    #[inline]
    pub fn first(&self, font_context: &FontContext) -> Option<FontRef> {
        self.first_font
            .get_or_init(|| self.first_uncached(font_context))
            .clone()
    }

    #[cold]
    #[inline(never)]
    fn first_uncached(&self, font_context: &FontContext) -> Option<FontRef> {
        // From https://drafts.csswg.org/css-fonts/#first-available-font:
        // > The first available font, used for example in the definition of font-relative lengths
        // > such as ex or in the definition of the line-height property, is defined to be the first
        // > font for which the character U+0020 (space) is not excluded by a unicode-range, given the
        // > font families in the font-family list (or a user agent’s default font if none are
        // > available).
        // > Note: it does not matter whether that font actually has a glyph for the space character.
        let space_in_template = |template: &FontTemplateRef| template.char_in_unicode_range(' ');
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
        template_predicate: &impl Fn(&FontTemplateRef) -> bool,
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
        template_predicate: &impl Fn(&FontTemplateRef) -> bool,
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
    fn font_if_matches(
        &self,
        font_context: &FontContext,
        font_descriptor: &FontDescriptor,
        template_predicate: &impl Fn(&FontTemplateRef) -> bool,
        font_predicate: &impl Fn(&FontRef) -> bool,
    ) -> Option<FontRef> {
        if !template_predicate(&self.template) {
            return None;
        }
        // Sanderling: test `font_predicate` before cloning `FontRef` to avoid unnecessary
        // atomic refcount traffic on non-matching templates.
        self.font
            .get_or_init(|| font_context.font(self.template.clone(), font_descriptor))
            .as_ref()
            .filter(|font| font_predicate(font))
            .cloned()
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
