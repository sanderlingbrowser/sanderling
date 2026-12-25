/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: `text-overflow: ellipsis`, `line-clamp` and `text-wrap: balance`.
//!
//! `line-clamp` counts the lines that are directly in its element, as almost all uses of it need.
//! Lines of blocks further inside are not counted.

use app_units::Au;
use atomic_refcell::AtomicRefCell;
use fonts::{ShapedTextSlicer, TrailingWhiteSpace};
use servo_base::text::Utf32CodeUnits;
use style::Zero;
use style::properties::ComputedValues;
use style::values::computed::Overflow;
use style::values::specified::box_::DisplayInside;
use style::values::specified::text::{TextOverflowSide, TextWrapStyle};
use unicode_bidi::Level;

use super::line::{LineItem, TextRunLineItem};
use super::text_run::{FontAndScriptInfo, SharedTextRunData};
use super::{InlineFormattingContext, InlineFormattingContextLayout, InlineItem};
use crate::fragment_tree::{
    BaseFragmentInfo, Fragment, FragmentChildren, PositioningFragment, WithLogicalRect,
};
use crate::geom::{LogicalRect, LogicalVec2};

/// Text with more lines than this is not balanced, as in Chromium. It hardly shows there, and
/// takes time.
const MAX_BALANCED_LINES: usize = 6;

/// How a block shortens its lines.
#[derive(Clone, Copy, Default)]
pub(super) struct Shortening {
    /// Whether each line that is too long ends with an ellipsis.
    long_lines: bool,
    /// The number of the last line.
    max_lines: Option<usize>,
}

impl Shortening {
    pub(super) fn new(style: &ComputedValues) -> Self {
        if style.get_box().overflow_x == Overflow::Visible {
            return Self::default();
        }
        let clamp = &style.get_box().line_clamp;
        // The older `-webkit-line-clamp` needs the older `display` as well.
        let is_clamped = !clamp.webkit_legacy ||
            style.get_box().display.inside() == DisplayInside::WebkitBox;
        let max_lines = clamp
            .max_lines
            .lines
            .as_ref()
            .filter(|_| is_clamped)
            .map(|lines| lines.0.max(1) as usize);
        Self {
            long_lines: matches!(
                style.get_text().text_overflow.second,
                TextOverflowSide::Ellipsis
            ),
            max_lines,
        }
    }

    /// The smallest space for which text needs as few lines as with `space`, for
    /// `text-wrap: balance`. `count` tells how many lines the text needs.
    pub(super) fn balanced_space(self, space: Au, count: impl Fn(Au) -> usize) -> Option<Au> {
        let lines = count(space);
        if !(2..=MAX_BALANCED_LINES).contains(&lines) ||
            self.max_lines.is_some_and(|max_lines| lines > max_lines)
        {
            return None;
        }
        let (mut too_small, mut enough) = (space.scale_by(0.5 / lines as f32), space);
        while enough - too_small > Au::from_px(2) {
            let middle = (too_small + enough).scale_by(0.5);
            if count(middle) > lines {
                too_small = middle;
            } else {
                enough = middle;
            }
        }
        Some(enough)
    }
}

/// A line that ends with an ellipsis.
#[derive(Clone, Copy)]
pub(super) struct ShortenedLine {
    /// Where the whole text would have ended.
    pub inline_end_before: Au,
    /// Whether `line-clamp` makes it the last one.
    pub is_clamped: bool,
}

impl InlineFormattingContextLayout<'_> {
    /// Called before a line is laid out. Shortens the line if the style of the block says so.
    pub(super) fn shorten_current_line(&mut self, is_last: bool) -> Option<ShortenedLine> {
        if self.current_line.for_block_level || self.current_line.is_phantom() {
            return None;
        }
        self.line_count += 1;
        let is_clamped = !is_last && self.shortening.max_lines == Some(self.line_count);
        let is_too_long = self.shortening.long_lines &&
            // Rounding can make text that fits exactly a tiny bit longer.
            self.current_line.inline_position > self.available_line_space() + Au(2);
        let inline_end_before = self.current_line.inline_position;
        ((is_clamped || is_too_long) && self.end_line_with_ellipsis()).then_some(ShortenedLine {
            inline_end_before,
            is_clamped,
        })
    }

    /// An empty line box as large as the whole text, so that `scrollWidth` tells how long that is,
    /// as in other browsers.
    pub(super) fn line_before_shortening(
        &self,
        inline: Au,
        block: Au,
    ) -> WithLogicalRect<Fragment> {
        let rect = LogicalRect {
            start_corner: LogicalVec2::zero(),
            size: LogicalVec2 { inline, block },
        };
        let fragment = PositioningFragment::new_anonymous(
            self.root_nesting_level.style.clone(),
            rect.as_physical_deprecated(self.containing_block()),
            FragmentChildren::Logical(Vec::new()),
            true, /* is_line_box */
        );
        WithLogicalRect::new(Fragment::Positioning(fragment), rect)
    }

    fn end_line_with_ellipsis(&mut self) -> bool {
        let Some(font) = self.root_nesting_level.default_font.clone() else {
            return false;
        };
        let text = if font.has_glyph_for('…') {
            "…"
        } else {
            "..."
        };
        let is_ltr = self.containing_block().style.writing_mode.is_bidi_ltr();
        let bidi_level = if is_ltr { Level::ltr() } else { Level::rtl() };
        let info = FontAndScriptInfo::for_ellipsis(font.clone(), bidi_level);
        let shaped_text = font.shape_text(text, &(&info).into());
        let length = Utf32CodeUnits(text.chars().count() as u32);
        let Some(ellipsis) = ShapedTextSlicer::new(shaped_text).slice_until_character_offset(
            length,
            TrailingWhiteSpace {
                hangable: Utf32CodeUnits(0),
                removable: Utf32CodeUnits(0),
            },
            false,
        ) else {
            return false;
        };

        // Of the boxes on the line, only the start and end of inline ones count for the space.
        // They stay, so that their backgrounds end where the text does.
        let limit = self.available_line_space() - ellipsis.total_advance();
        let content: Au = self
            .current_line
            .line_items
            .iter()
            .map(content_advance)
            .sum();
        let mut position = self.current_line.inline_position - content;
        let mut is_first = true;
        let mut is_full = false;
        self.current_line.line_items.retain_mut(|item| {
            let advance = content_advance(item);
            if !is_content(item) {
                return true;
            }
            if is_full {
                return false;
            }
            if position + advance <= limit {
                position += advance;
                is_first = false;
                return true;
            }
            is_full = true;
            match item {
                LineItem::TextRun(_, run) => {
                    run.shorten_to(limit - position, is_first);
                    position += content_advance(item);
                    true
                },
                // Something has to be there.
                _ if is_first => {
                    position += advance;
                    true
                },
                _ => false,
            }
        });

        position += ellipsis.total_advance();
        self.current_line.inline_position = position;
        self.current_line.trailing_hangable_white_space = Au::zero();
        self.current_line.trailing_removable_white_space = Au::zero();
        self.current_line.line_items.push(LineItem::TextRun(
            None,
            TextRunLineItem {
                text_fragment_run_data: SharedTextRunData {
                    text_content: self.ifc.text_content.clone(),
                    inline_styles: self.ifc.shared_inline_styles.clone(),
                    character_range_in_ifc_text: Utf32CodeUnits(0)..Utf32CodeUnits(0),
                    original_offset: Utf32CodeUnits(0),
                    selection: AtomicRefCell::new(None),
                    needs_caret_placeholder: false,
                    paints_caret: false.into(),
                    offset_map: Default::default(),
                }
                .into(),
                info,
                base_fragment_info: BaseFragmentInfo::anonymous(),
                text: vec![ellipsis],
                character_range_in_dom_node: Utf32CodeUnits(0)..Utf32CodeUnits(0),
                is_empty_for_text_cursor: false,
            },
        ));
        true
    }
}

fn is_content(item: &LineItem) -> bool {
    matches!(
        item,
        LineItem::TextRun(..) | LineItem::Atomic(..) | LineItem::Tab { .. }
    )
}

fn content_advance(item: &LineItem) -> Au {
    match item {
        LineItem::TextRun(_, run) => run.text.iter().map(|slice| slice.total_advance()).sum(),
        LineItem::Atomic(_, atomic) => atomic.size.inline,
        LineItem::Tab { advance, .. } => *advance,
        _ => Au::zero(),
    }
}

impl TextRunLineItem {
    fn shorten_to(&mut self, space: Au, keep_something: bool) {
        let mut used = Au::zero();
        let mut kept = 0;
        for slice in &mut self.text {
            if used + slice.total_advance() > space {
                if let Some(shorter) = slice.shorter_than(space - used, keep_something && kept == 0)
                {
                    *slice = shorter;
                    kept += 1;
                }
                break;
            }
            used += slice.total_advance();
            kept += 1;
        }
        self.text.truncate(kept);
        self.trim_removable_white_space_at_end();
    }
}

impl InlineFormattingContext {
    /// Whether `text-wrap: balance` applies and can be done by laying out the lines again.
    pub(super) fn can_balance(&self, style: &ComputedValues) -> bool {
        style.get_inherited_text().text_wrap_style == TextWrapStyle::Balance &&
            self.inline_items.iter().all(|item| {
                matches!(
                    item,
                    InlineItem::StartInlineBox(..) |
                        InlineItem::EndInlineBox(..) |
                        InlineItem::TextRun(..)
                )
            })
    }
}
