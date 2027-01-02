/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: `text-overflow: ellipsis`, `line-clamp` and `text-wrap: balance`.
//!
//! `line-clamp` counts the lines of all blocks in its block formatting context. Boxes that have a
//! formatting context of their own, such as flex containers and floats, are not counted.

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
pub(crate) struct Shortening {
    /// Whether each line that is too long ends with an ellipsis.
    long_lines: bool,
    /// The number of the last line.
    max_lines: Option<usize>,
}

/// Counts the lines of the blocks in a block formatting context with `line-clamp`.
#[derive(Clone)]
pub(crate) struct LineClamp {
    /// The number of the last line that shows.
    max_lines: usize,
    line_count: usize,
    /// Whether anything is known to follow the last one that shows, in whatever block.
    more_follows: bool,
    /// Whether the last line that shows has no ellipsis yet, though it needs one.
    lacks_ellipsis: bool,
    contains_floats: bool,
}

impl LineClamp {
    pub(crate) fn new(max_lines: usize, more_follows: bool, contains_floats: bool) -> Self {
        Self {
            max_lines,
            line_count: 0,
            more_follows,
            lacks_ellipsis: false,
            contains_floats,
        }
    }

    /// Whether the last line that shows has been laid out.
    pub(crate) fn is_reached(&self) -> bool {
        self.line_count >= self.max_lines
    }

    /// Whether there are floats in the block formatting context.
    pub(super) fn contains_floats(&self) -> bool {
        self.contains_floats
    }

    /// The last line of a block only gets an ellipsis if something is in the blocks after it.
    /// Once that is found, the layout has to be done again.
    pub(crate) fn lacks_ellipsis(&self) -> bool {
        self.lacks_ellipsis
    }

    /// Called for a line, or a block with a height, after the last line that shows.
    pub(crate) fn more_follows(&mut self) {
        if !self.more_follows {
            self.more_follows = true;
            self.lacks_ellipsis = true;
        }
    }

    /// Counts a line. The result says whether it is the last one that shows, and whether it is
    /// known that something follows.
    fn count_line(&mut self, is_last_in_block: bool) -> (bool, bool) {
        self.line_count += 1;
        let more_follows = self.more_follows || !is_last_in_block;
        if self.line_count == self.max_lines {
            self.more_follows = more_follows;
        } else if self.line_count > self.max_lines {
            self.more_follows();
        }
        (self.line_count == self.max_lines, more_follows)
    }
}

impl Shortening {
    pub(crate) fn new(style: &ComputedValues) -> Self {
        let is_visible = style.get_box().overflow_x == Overflow::Visible;
        let clamp = &style.get_box().line_clamp;
        // The older `-webkit-line-clamp` needs the older `display` as well.
        let is_clamped = if clamp.webkit_legacy {
            style.get_box().display.inside() == DisplayInside::WebkitBox
        } else {
            !is_visible
        };
        let max_lines = clamp
            .max_lines
            .lines
            .as_ref()
            .filter(|_| is_clamped)
            .map(|lines| lines.0.max(1) as usize);
        Self {
            long_lines: !is_visible &&
                matches!(
                    style.get_text().text_overflow.second,
                    TextOverflowSide::Ellipsis
                ),
            max_lines,
        }
    }

    /// For the lines of an anonymous block, whose parent says what happens to long ones. Text gets
    /// such a block next to other blocks, and also when a float comes before it.
    pub(super) fn in_anonymous_block(parent_style: &ComputedValues) -> Self {
        Self {
            max_lines: None,
            ..Self::new(parent_style)
        }
    }

    /// The number of the last line that shows.
    pub(crate) fn max_lines(self) -> Option<usize> {
        self.max_lines
    }

    /// The lines are counted together with those of other blocks.
    pub(super) fn with_line_clamp(self, line_clamp: &LineClamp) -> Self {
        Self {
            max_lines: Some(line_clamp.max_lines.saturating_sub(line_clamp.line_count)),
            ..self
        }
    }

    /// Whether lines that are too long are shortened.
    pub(crate) fn shortens_long_lines(self) -> bool {
        self.long_lines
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
}

impl InlineFormattingContextLayout<'_> {
    /// Called before a line is laid out. Shortens the line if the style of the block says so.
    pub(super) fn shorten_current_line(&mut self, is_last: bool) -> Option<ShortenedLine> {
        if self.current_line.for_block_level || self.current_line.is_phantom() {
            return None;
        }
        self.line_count += 1;
        let line_clamp = self
            .sequential_layout_state
            .as_mut()
            .and_then(|state| state.line_clamp.as_mut());
        let (is_last_to_show, more_follows) = match line_clamp {
            Some(line_clamp) => line_clamp.count_line(is_last),
            None => (
                self.shortening.max_lines == Some(self.line_count),
                !is_last,
            ),
        };
        self.ends_at_current_line = is_last_to_show;
        let is_clamped = is_last_to_show && more_follows;
        let is_too_long = self.shortening.long_lines &&
            // Rounding can make text that fits exactly a tiny bit longer.
            self.current_line.inline_position > self.available_line_space() + Au(2);
        let inline_end_before = self.current_line.inline_position;
        ((is_clamped || is_too_long) && self.end_line_with_ellipsis()).then_some(ShortenedLine {
            inline_end_before,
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
                    has_selection: false.into(),
                    misspellings: AtomicRefCell::new(None),
                    has_misspellings: false.into(),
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
                emphasis: None,
            },
        ));
        true
    }
}

pub(super) fn is_content(item: &LineItem) -> bool {
    matches!(
        item,
        LineItem::TextRun(..) | LineItem::Atomic(..) | LineItem::Tab { .. }
    )
}

pub(super) fn content_advance(item: &LineItem) -> Au {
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
    /// Whether there are blocks among the text, as in `<span>text<div>block</div></span>`.
    pub(crate) fn contains_blocks(&self) -> bool {
        self.inline_items
            .iter()
            .any(|item| matches!(item, InlineItem::BlockLevel(..)))
    }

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
