/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: what stands above or below the text of a line, which is ruby and the marks of
//! `text-emphasis`.
//!
//! The base of a ruby is ordinary text of the line. Its `<rt>` is an atomic box that takes no space
//! of its own in the line and is centered over what came since the last one. Emphasis marks are
//! painted with the text that they belong to. Both make a line taller only as far as they do not
//! fit into its leading.

use std::sync::Arc;

use app_units::Au;
use fonts::{FontMetrics, ShapedTextSlice, ShapedTextSlicer, TrailingWhiteSpace};
use icu_locale_core::LanguageIdentifier;
use icu_properties::props::{EnumeratedProperty, GeneralCategory};
use malloc_size_of_derive::MallocSizeOf;
use servo_base::text::Utf32CodeUnits;
use style::Zero;
use style::properties::ComputedValues;
use style::values::computed::text::TextEmphasisStyle;
use style::values::specified::Display;
use style::values::specified::text::{
    RubyPosition, TextEmphasisFillMode, TextEmphasisPosition, TextEmphasisShapeKeyword,
};
use unicode_bidi::Level;
use webrender_api::FontInstanceKey;
use webrender_api::units::LayoutPoint;

use super::line::LineItem;
use super::text_run::{FontAndScriptInfo, TextRun};
use super::{
    BaselineRelativeSize, InlineContainerState, InlineFormattingContextLayout, LineBlockSizes,
    SegmentContentFlags,
};
use crate::fragment_tree::TextFragment;
use crate::geom::{LogicalVec2, PhysicalPoint};

/// The mark that stands beside every character of a text.
#[derive(MallocSizeOf)]
pub(crate) struct EmphasisMark {
    #[conditional_malloc_size_of]
    glyphs: Arc<ShapedTextSlice>,
    pub font_key: FontInstanceKey,
    /// Where the baseline of the marks is, seen from that of the text.
    baseline_offset: Au,
}

/// The marks of a text run in the line that is being made.
pub(super) struct Emphasis {
    pub mark: Arc<EmphasisMark>,
    pub block_sizes: LineBlockSizes,
}

/// The part of a `<ruby>` that has not got its `<rt>` yet: the number of the first item of its base
/// in the current segment, and how long the segment was before. `None` before the base begins.
#[derive(Default)]
pub(super) struct RubyColumn {
    base_start: Option<(usize, Au)>,
}

/// Where the `<rt>` of a ruby goes.
pub(super) struct RubyTextPlace {
    pub baseline_offset_in_parent: Au,
    pub baseline_offset_in_item: Au,
    /// How far it is moved back from the end of its base.
    pub inline_shift: Au,
    space_after: Au,
}

/// The room that something of this height needs beside the text of a box.
fn block_sizes_beside(container: &InlineContainerState, height: Au, is_under: bool) -> LineBlockSizes {
    let metrics = &container.font_metrics;
    let (ascent, descent) = if is_under {
        (-metrics.descent, metrics.descent + height)
    } else {
        (metrics.ascent + height, -metrics.ascent)
    };
    let mut sizes = LineBlockSizes {
        line_height: height,
        baseline_relative_size_for_line_height: Some(BaselineRelativeSize { ascent, descent }),
        size_for_baseline_positioning: BaselineRelativeSize::zero(),
    };
    sizes.adjust_for_baseline_offset(container.baseline_offset);
    sizes
}

/// The ascent and descent of a line of its own with `line-height: normal`.
fn normal_ascent_and_descent(metrics: &FontMetrics) -> (Au, Au) {
    let half_leading = (metrics.line_gap - metrics.descent - metrics.ascent).scale_by(0.5);
    (metrics.ascent + half_leading, metrics.descent + half_leading)
}

fn mark_text(style: &TextEmphasisStyle) -> Option<String> {
    let (fill, shape) = match style {
        TextEmphasisStyle::None => return None,
        TextEmphasisStyle::String(string) => return Some(string.to_string()),
        TextEmphasisStyle::Keyword { fill, shape } => (*fill == TextEmphasisFillMode::Filled, shape),
    };
    let mark = match (shape, fill) {
        (TextEmphasisShapeKeyword::Dot, true) => '\u{2022}',
        (TextEmphasisShapeKeyword::Dot, false) => '\u{25E6}',
        (TextEmphasisShapeKeyword::Circle, true) => '\u{25CF}',
        (TextEmphasisShapeKeyword::Circle, false) => '\u{25CB}',
        (TextEmphasisShapeKeyword::DoubleCircle, true) => '\u{25C9}',
        (TextEmphasisShapeKeyword::DoubleCircle, false) => '\u{25CE}',
        (TextEmphasisShapeKeyword::Triangle, true) => '\u{25B2}',
        (TextEmphasisShapeKeyword::Triangle, false) => '\u{25B3}',
        (TextEmphasisShapeKeyword::Sesame, true) => '\u{FE45}',
        (TextEmphasisShapeKeyword::Sesame, false) => '\u{FE46}',
    };
    Some(mark.into())
}

/// Chinese has the marks below the text, other languages above it.
fn marks_are_under(style: &ComputedValues) -> bool {
    let position = style.get_inherited_text().text_emphasis_position;
    if !style.writing_mode.is_horizontal() {
        return position.contains(TextEmphasisPosition::LEFT);
    }
    if position.contains(TextEmphasisPosition::AUTO) {
        let language = &style.get_font()._x_lang.0;
        return language
            .get(..2)
            .is_some_and(|language| language.eq_ignore_ascii_case("zh")) &&
            language.as_bytes().get(2).is_none_or(|next| *next == b'-');
    }
    position.contains(TextEmphasisPosition::UNDER)
}

/// <https://drafts.csswg.org/css-text-decor/#text-emphasis-style-property>
fn has_mark(character: char) -> bool {
    match GeneralCategory::for_char(character) {
        GeneralCategory::SpaceSeparator |
        GeneralCategory::LineSeparator |
        GeneralCategory::ParagraphSeparator |
        GeneralCategory::Control |
        GeneralCategory::Format |
        GeneralCategory::Unassigned => false,
        GeneralCategory::ConnectorPunctuation |
        GeneralCategory::DashPunctuation |
        GeneralCategory::OpenPunctuation |
        GeneralCategory::ClosePunctuation |
        GeneralCategory::InitialPunctuation |
        GeneralCategory::FinalPunctuation |
        GeneralCategory::OtherPunctuation => matches!(
            character,
            '#' | '%' |
                '&' |
                '@' |
                '§' |
                '¶' |
                '\u{609}' |
                '\u{60A}' |
                '\u{66A}' |
                '\u{2030}' |
                '\u{2031}' |
                '\u{204A}' |
                '\u{204B}' |
                '\u{2053}' |
                '\u{303D}' |
                '\u{FE5F}' |
                '\u{FE60}' |
                '\u{FE6A}' |
                '\u{FE6B}' |
                '\u{FF03}' |
                '\u{FF05}' |
                '\u{FF06}' |
                '\u{FF20}'
        ),
        _ => true,
    }
}

/// Accents and the like, which belong to the character before them.
fn is_combining(character: char) -> bool {
    matches!(
        GeneralCategory::for_char(character),
        GeneralCategory::NonspacingMark |
            GeneralCategory::SpacingMark |
            GeneralCategory::EnclosingMark
    )
}

impl TextRun {
    /// The marks of this text, if it has any.
    pub(super) fn emphasis(&self, layout: &InlineFormattingContextLayout) -> Option<Emphasis> {
        let style = self.inline_styles().style.borrow();
        let text = mark_text(&style.get_inherited_text().text_emphasis_style)?;
        let mut characters = text.chars();
        let character = characters.next()?;

        let font_style = style.clone_font();
        let font_size = (font_style.font_size.computed_size() * 0.5).into();
        let language = font_style._x_lang.0.clone();
        let language_for_fallback = LanguageIdentifier::try_from_locale_bytes(language.as_bytes())
            .unwrap_or(LanguageIdentifier::UNKNOWN)
            .language;
        let font_context = &layout.layout_context.font_context;
        let font_group = font_context.font_group_with_size(font_style, font_size);
        let first_font = font_group.first(font_context)?;
        let font = font_group
            .find_by_codepoint(
                font_context,
                character,
                characters.next(),
                language_for_fallback,
            )
            .unwrap_or_else(|| first_font.clone());

        let info = FontAndScriptInfo::for_emphasis_mark(font.clone(), language);
        let shaped_text = font.shape_text(&text, &(&info).into());
        let glyphs = ShapedTextSlicer::new(shaped_text).slice_until_character_offset(
            Utf32CodeUnits(text.chars().count() as u32),
            TrailingWhiteSpace {
                hangable: Utf32CodeUnits(0),
                removable: Utf32CodeUnits(0),
            },
            false,
        )?;

        // The marks are a line of their own, as if they were in an `<rt>`.
        let (first_ascent, first_descent) = normal_ascent_and_descent(first_font.metrics());
        let (ascent, descent) = normal_ascent_and_descent(font.metrics());
        let (ascent, descent) = (ascent.max(first_ascent), descent.max(first_descent));

        let is_under = marks_are_under(&style);
        let container = layout.current_inline_container_state();
        let baseline_offset = if is_under {
            container.font_metrics.descent + ascent
        } else {
            -(container.font_metrics.ascent + descent)
        };
        Some(Emphasis {
            mark: Arc::new(EmphasisMark {
                glyphs,
                font_key: font.key(layout.layout_context.painter_id, font_context),
                baseline_offset,
            }),
            block_sizes: block_sizes_beside(container, ascent + descent, is_under),
        })
    }
}

impl EmphasisMark {
    /// Calls `push` with each glyph of the marks of a text that begins at `baseline_origin`.
    pub(crate) fn for_each_glyph(
        &self,
        fragment: &TextFragment,
        baseline_origin: PhysicalPoint<Au>,
        mut push: impl FnMut(u32, LayoutPoint),
    ) {
        let Some(text) = fragment.run_data.text_content.get() else {
            return;
        };
        let range = &fragment.character_range_in_dom_node;
        let first = fragment.run_data.character_range_in_ifc_text.start + range.start;
        let length = (range.end - range.start).0 as usize;
        let mut characters: Vec<char> = text
            .chars()
            .skip(first.0 as usize)
            .take(length)
            .collect();
        // White space that was removed from the start of a line has no glyphs any more.
        let shown: usize = fragment
            .glyphs
            .iter()
            .map(|slice| slice.character_count().0 as usize)
            .sum();
        if fragment
            .glyphs
            .first()
            .is_some_and(|slice| !slice.all_white_space())
        {
            let removed = characters
                .iter()
                .take(characters.len().saturating_sub(shown))
                .take_while(|character| character.is_whitespace())
                .count();
            characters.drain(..removed);
        }

        let baseline = baseline_origin.y + self.baseline_offset;
        let half_mark = self.glyphs.total_advance().scale_by(0.5);
        let mut push_mark = |start: Au, advance: Au| {
            let mut position = start + advance.scale_by(0.5) - half_mark;
            for glyph in self.glyphs.glyphs() {
                let offset = glyph.offset().unwrap_or_default();
                push(
                    glyph.id(),
                    LayoutPoint::new(
                        (position + offset.x).to_f32_px(),
                        (baseline + offset.y).to_f32_px(),
                    ),
                );
                position += glyph.advance();
            }
        };

        let mut characters = characters.into_iter();
        let mut slice_start = baseline_origin.x;
        for slice in &fragment.glyphs {
            // The place, length and number of characters of what cannot be told apart. Glyphs
            // without characters belong to the ones before them.
            let mut clusters: Vec<(Au, Au, usize)> = Vec::with_capacity(slice.glyph_count());
            let mut position = slice_start;
            for glyph in slice.glyphs() {
                let count = glyph.character_count().0 as usize;
                match clusters.last_mut() {
                    Some(last) if count == 0 => last.1 += glyph.advance(),
                    _ => clusters.push((position, glyph.advance(), count)),
                }
                position += glyph.advance();
                if glyph.char_is_word_separator() {
                    position += fragment.justification_adjustment;
                }
            }
            slice_start = position;
            if slice.is_rtl() {
                clusters.reverse();
            }

            for (start, advance, count) in clusters {
                let bases: Vec<char> = characters
                    .by_ref()
                    .take(count)
                    .filter(|character| !is_combining(*character))
                    .collect();
                let part = advance.scale_by(1.0 / bases.len().max(1) as f32);
                for (index, base) in bases.iter().enumerate() {
                    let index = match slice.is_rtl() {
                        true => bases.len() - 1 - index,
                        false => index,
                    };
                    if has_mark(*base) {
                        push_mark(start + part.scale_by(index as f32), part);
                    }
                }
            }
        }
    }
}

impl InlineFormattingContextLayout<'_> {
    pub(super) fn is_in_ruby(&self) -> bool {
        !self.ruby.is_empty()
    }

    /// Whether the current segment has a part of a base, which is not taken apart.
    pub(super) fn is_in_ruby_base(&self) -> bool {
        self.ruby.iter().any(|column| column.base_start.is_some())
    }

    /// Called before something is added to the current segment.
    pub(super) fn note_ruby_base(&mut self) {
        let start = (
            self.current_line_segment.line_items.len(),
            self.current_line_segment.inline_size,
        );
        for column in &mut self.ruby {
            column.base_start.get_or_insert(start);
        }
    }

    /// Called when the current segment has gone to a line, after which no `<rt>` reaches it.
    pub(super) fn forget_ruby_base(&mut self) {
        for column in &mut self.ruby {
            column.base_start = None;
        }
    }

    /// Makes room for an `<rt>`, which is centered over its base.
    pub(super) fn prepare_ruby_text(
        &mut self,
        style: &ComputedValues,
        size: LogicalVec2<Au>,
        bidi_level: Level,
    ) -> RubyTextPlace {
        self.note_ruby_base();
        let white_space = self.current_line_segment.trailing_removable_white_space;
        let (index, size_before) = self
            .ruby
            .last_mut()
            .and_then(|column| column.base_start.take())
            .unwrap_or_default();
        let base_size =
            self.current_line_segment.inline_size - size_before - white_space;
        let missing = size.inline - base_size;
        let half_missing = missing.scale_by(0.5);

        let position = style.get_inherited_text().ruby_position;
        let is_under = matches!(position, RubyPosition::Under | RubyPosition::AlternateUnder);
        let container = self.current_inline_container_state();
        let block_sizes = block_sizes_beside(container, size.block, is_under);
        let (baseline_offset_in_parent, baseline_offset_in_item) = if is_under {
            (
                container.baseline_offset + container.font_metrics.descent,
                Au::zero(),
            )
        } else {
            (
                container.baseline_offset - container.font_metrics.ascent,
                size.block,
            )
        };

        self.update_unbreakable_segment_for_new_content(
            &block_sizes,
            missing.max(Au::zero()),
            Au::zero(),
            Au::zero(),
            SegmentContentFlags::Contentful | SegmentContentFlags::IncorporateTrailingWhiteSpace,
        );
        if let Some(column) = self.ruby.last_mut() {
            column.base_start = None;
        }

        // An `<rt>` that is longer than its base has the same space on both sides of the base.
        let mut space_after = Au::zero();
        if missing > Au::zero() {
            let items = &mut self.current_line_segment.line_items;
            let index = index.min(items.len());
            let inline_box_identifier = match items.get(index) {
                Some(item) => item.inline_box_identifier(),
                None => self
                    .inline_box_state_stack
                    .last()
                    .map(|state| state.identifier),
            };
            items.insert(
                index,
                LineItem::Tab {
                    inline_box_identifier,
                    advance: half_missing,
                    bidi_level,
                    conditionally_hangs: false,
                },
            );
            space_after = missing - half_missing;
        }

        RubyTextPlace {
            baseline_offset_in_parent,
            baseline_offset_in_item,
            inline_shift: base_size + white_space + half_missing,
            space_after,
        }
    }

    /// Called after the `<rt>` was added to the segment.
    pub(super) fn finish_ruby_text(&mut self, place: &RubyTextPlace, bidi_level: Level) {
        if place.space_after.is_zero() {
            return;
        }
        let inline_box_identifier = self.current_inline_box_identifier();
        self.push_line_item_to_unbreakable_segment(LineItem::Tab {
            inline_box_identifier,
            advance: place.space_after,
            bidi_level,
            conditionally_hangs: false,
        });
    }
}

pub(super) fn is_ruby(style: &ComputedValues) -> bool {
    style.get_box().display == Display::Ruby
}

pub(super) fn is_ruby_text(style: &ComputedValues) -> bool {
    style.get_box().display == Display::RubyText
}
