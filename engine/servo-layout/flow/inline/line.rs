/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use app_units::Au;
use bitflags::bitflags;
use fonts::{ShapedTextSlice, TrailingWhiteSpace};
use itertools::Either;
use servo_base::text::Utf32CodeUnits;
use style::Zero;
use style::computed_values::position::T as Position;
use style::properties::ComputedValues;
use style::values::computed::BaselineShift;
use style::values::generics::box_::BaselineShiftKeyword;
use style::values::specified::align::AlignFlags;
use style::values::specified::box_::DisplayOutside;
use unicode_bidi::{BidiInfo, Level};
use unicode_script::Script;

use super::annotations::EmphasisMark;
use super::inline_box::{
    InlineBoxContainerState, InlineBoxIdentifier, InlineBoxTreePathToken, WaitingAbsolutes,
};
use super::{InlineFormattingContextLayout, LineBlockSizes, line_height};
use crate::cell::ArcRefCell;
use crate::containing_block::ContainingBlock;
use crate::flow::inline::text_run::{FontAndScriptInfo, SharedTextRunData};
use crate::fragment_tree::{
    BaseFragment, BaseFragmentInfo, BoxFragment, Fragment, FragmentAndLogicalRect,
    FragmentChildren, FragmentFlags, PhysicalBoxSides, TextFragment, WithLogicalRect,
};
use crate::geom::{LogicalRect, LogicalSides, LogicalVec2, PhysicalRect};
use crate::positioned::{
    AbsolutelyPositionedBox, PositioningContext, PositioningContextLength, StaticPositionRect,
    relative_adjustement,
};

/// Sanderling: on a line, everything is measured from the side that the tops of the letters point to.
fn relative_offset_on_line(
    style: &ComputedValues,
    containing_block: &ContainingBlock<'_>,
) -> LogicalVec2<Au> {
    let mut offset = relative_adjustement(style, containing_block);
    if containing_block.style.writing_mode.is_line_inverted() {
        offset.block = -offset.block;
    }
    offset
}

pub(super) struct LineMetrics {
    /// The block offset of the line start in the containing
    /// [`crate::flow::InlineFormattingContext`].
    pub block_offset: Au,

    /// The block size of this line.
    pub block_size: Au,

    /// The block offset of this line's baseline from [`Self::block_offset`].
    pub baseline_block_offset: Au,
}

bitflags! {
    struct LineLayoutInlineContainerFlags: u8 {
        /// The containing block's inline-start padding, border, and margin of this inline
        /// box were encoutered when processing this piece of the box.
        const HAD_INLINE_START_PBM = 1 << 2;
        /// The containing block's inline-end padding, border, and margin of this inline
        /// box were encoutered when processing this piece of the box.
        const HAD_INLINE_END_PBM = 1 << 3;
        /// Sanderling: nothing of the inline box comes after this line.
        const IS_LAST = 1 << 4;
    }
}

/// The state used when laying out a collection of [`LineItem`]s into a line. This state is stored
/// per-inline container. For instance, when laying out the conents of a `<span>` a fresh
/// [`LineItemLayoutInlineContainerState`] is pushed onto [`LineItemLayout`]'s stack of states.
pub(super) struct LineItemLayoutInlineContainerState {
    /// If this inline container is not the root inline container, the identifier of the [`super::InlineBox`]
    /// that is currently being laid out.
    pub identifier: Option<InlineBoxIdentifier>,

    /// The fragments and their associated logical rectangles
    fragments_and_logical_rect: Vec<FragmentAndLogicalRect>,

    /// The current inline advance of the layout in the coordinates of this inline box.
    pub inline_advance: Au,

    /// Flags which track various features during layout.
    flags: LineLayoutInlineContainerFlags,

    /// The offset of the parent, relative to the start position of the line, including any block
    /// and leading padding, border, and margin (in the writing mode of the containing block).
    pub parent_offset: LogicalVec2<Au>,

    /// The block offset of the parent's baseline relative to the block start of the line. This
    /// is often the same as [`Self::parent_offset`], but can be different for the root
    /// element.
    pub baseline_offset: Au,

    /// The adjustment to this inline container's final position due to relative positioning.
    /// This is used to find the offset from the line start for floats, which are positioned
    /// relative to the inline formatting context itself.
    relative_offset: LogicalVec2<Au>,

    /// If this inline box establishes a containing block for positioned elements, this
    /// is a fresh positioning context to contain them. Otherwise, this holds the starting
    /// offset in the *parent* positioning context so that static positions can be updated
    /// at the end of layout.
    pub positioning_context_or_start_offset_in_parent:
        Either<PositioningContext, PositioningContextLength>,
}

impl LineItemLayoutInlineContainerState {
    fn new(
        identifier: Option<InlineBoxIdentifier>,
        parent_offset: LogicalVec2<Au>,
        relative_offset: LogicalVec2<Au>,
        baseline_offset: Au,
        positioning_context_or_start_offset_in_parent: Either<
            PositioningContext,
            PositioningContextLength,
        >,
        flags: LineLayoutInlineContainerFlags,
    ) -> Self {
        Self {
            identifier,
            fragments_and_logical_rect: Vec::new(),
            inline_advance: Au::zero(),
            flags,
            parent_offset,
            baseline_offset,
            relative_offset,
            positioning_context_or_start_offset_in_parent,
        }
    }

    fn root(starting_inline_advance: Au, baseline_offset: Au) -> Self {
        let mut state = Self::new(
            None,
            LogicalVec2::zero(),
            LogicalVec2::zero(),
            baseline_offset,
            Either::Right(PositioningContextLength::zero()),
            LineLayoutInlineContainerFlags::empty(),
        );
        state.inline_advance = starting_inline_advance;
        state
    }
}

/// The second phase of [`super::InlineFormattingContext`] layout: once items are gathered
/// for a line, we must lay them out and create fragments for them, properly positioning them
/// according to their baselines and also handling absolutely positioned children.
pub(super) struct LineItemLayout<'layout_data, 'layout> {
    /// The state of the overall [`super::InlineFormattingContext`] layout.
    layout: &'layout mut InlineFormattingContextLayout<'layout_data>,

    /// The set of [`LineItemLayoutInlineContainerState`] created while laying out items
    /// on this line. This does not include the current level of recursion.
    pub state_stack: Vec<LineItemLayoutInlineContainerState>,

    /// The current [`LineItemLayoutInlineContainerState`].
    pub current_state: LineItemLayoutInlineContainerState,

    /// The metrics of this line, which should remain constant throughout the
    /// layout process.
    pub line_metrics: LineMetrics,

    /// The amount of space to add to each justification opportunity in order to implement
    /// `text-align: justify`.
    pub justification_adjustment: Au,

    /// Whether this is a phantom line box.
    /// <https://drafts.csswg.org/css-inline-3/#invisible-line-boxes>
    is_phantom_line: bool,

    /// Whether this line contains only a block-level box.
    for_block_level: bool,

    /// Sanderling: where the block-level box on this line ends, in the inline formatting context.
    block_level_end: Option<LogicalVec2<Au>>,

    /// The cumulative relative offset of all the current inline boxes due to relative positioning.
    cumulative_relative_offset: LogicalVec2<Au>,
}

impl LineItemLayout<'_, '_> {
    pub(super) fn layout_line_items(
        layout: &mut InlineFormattingContextLayout,
        line_items: Vec<LineItem>,
        start_position: LogicalVec2<Au>,
        effective_block_advance: &LineBlockSizes,
        justification_adjustment: Au,
        is_phantom_line: bool,
        for_block_level: bool,
    ) -> Vec<FragmentAndLogicalRect> {
        let baseline_offset = effective_block_advance.find_baseline_offset();
        LineItemLayout {
            layout,
            state_stack: Vec::new(),
            current_state: LineItemLayoutInlineContainerState::root(
                start_position.inline,
                baseline_offset,
            ),
            line_metrics: LineMetrics {
                block_offset: start_position.block,
                block_size: effective_block_advance.resolve(),
                baseline_block_offset: baseline_offset,
            },
            justification_adjustment,
            is_phantom_line,
            for_block_level,
            block_level_end: None,
            cumulative_relative_offset: LogicalVec2::zero(),
        }
        .layout(line_items)
    }

    /// Start and end inline boxes in tree order, so that it reflects the given inline box.
    fn prepare_layout_for_inline_box(&mut self, new_inline_box: Option<InlineBoxIdentifier>) {
        // Optimize the case where we are moving to the root of the inline box stack.
        let Some(new_inline_box) = new_inline_box else {
            while !self.state_stack.is_empty() {
                self.end_inline_box();
            }
            return;
        };

        // Otherwise, follow the path given to us by our collection of inline boxes, so we know which
        // inline boxes to start and end.
        let path = self
            .layout
            .ifc
            .inline_boxes
            .get_path(self.current_state.identifier, new_inline_box);
        for token in path {
            match token {
                InlineBoxTreePathToken::Start(ref identifier) => self.start_inline_box(identifier),
                InlineBoxTreePathToken::End(_) => self.end_inline_box(),
            }
        }
    }

    /// If the inline formatting context that this line is being laid out for had
    /// right-to-left content, reorder the line contents according to their pre-calculated
    /// BiDi levels.
    ///
    /// Returns the line contents from inline-start to inline-end.
    fn reorder_line_items_for_bidi(&self, mut line_items: Vec<LineItem>) -> Vec<LineItem> {
        let is_left_to_right = self.containing_block().style.writing_mode.is_bidi_ltr();
        if !self.layout.ifc.has_right_to_left_content && is_left_to_right {
            return line_items;
        }
        reset_level_of_trailing_white_space(&mut line_items, is_left_to_right);

        // Sanderling: the edges of an inline box have no level of their own. They go to where the
        // first and the last piece of its contents are on this line. In the line they stand around
        // these contents, in the order in which the page has them. Edges of boxes without any
        // contents are the contents of the box around them.
        let is_edge = |item: &LineItem| {
            matches!(
                item,
                LineItem::InlineStartBoxPaddingBorderMargin(_) |
                    LineItem::InlineEndBoxPaddingBorderMargin(_)
            )
        };
        let mut contents_before = Vec::with_capacity(line_items.len() + 1);
        contents_before.push(0);
        for item in &line_items {
            contents_before.push(contents_before.last().unwrap() + usize::from(!is_edge(item)));
        }
        // What the box of each edge has on this line.
        let mut boxes: Vec<Option<Range<usize>>> = vec![None; line_items.len()];
        let mut open: Vec<usize> = Vec::new();
        for (index, item) in line_items.iter().enumerate() {
            match item {
                LineItem::InlineStartBoxPaddingBorderMargin(_) => {
                    boxes[index] = Some(index..line_items.len());
                    open.push(index);
                },
                LineItem::InlineEndBoxPaddingBorderMargin(_) => {
                    let start = open.pop();
                    let range = start.unwrap_or(0)..index + 1;
                    if let Some(start) = start {
                        boxes[start] = Some(range.clone());
                    }
                    boxes[index] = Some(range);
                },
                _ => {},
            }
        }
        for range in &mut boxes {
            if range
                .as_ref()
                .is_some_and(|range| contents_before[range.start] == contents_before[range.end])
            {
                *range = None;
            }
        }

        let mut last_level = if is_left_to_right {
            Level::ltr()
        } else {
            Level::rtl()
        };
        let mut levels = Vec::with_capacity(line_items.len());
        let mut indices = Vec::with_capacity(line_items.len());
        for (index, item) in line_items.iter().enumerate() {
            if boxes[index].is_some() {
                continue;
            }
            last_level = match item {
                LineItem::TextRun(_, text_run) => text_run.info.font_info.bidi_level,
                LineItem::Atomic(_, atomic) => atomic.bidi_level,
                LineItem::Tab { bidi_level, .. } => *bidi_level,
                // At this point the float is already positioned, so it doesn't really matter what
                // position it's fragment has in the order of line items.
                LineItem::InlineStartBoxPaddingBorderMargin(_) |
                LineItem::InlineEndBoxPaddingBorderMargin(_) |
                LineItem::AbsolutelyPositioned(..) |
                LineItem::Float(..) |
                LineItem::BlockLevel(..) => last_level,
            };
            levels.push(last_level);
            indices.push(index);
        }
        // Sanderling: a positioned box without a given place goes between the two pieces around it, in
        // the direction that both have in common. The end of the line has that of the container.
        let mut next_level = match is_left_to_right {
            true => Level::ltr(),
            false => Level::rtl(),
        };
        for (place, index) in indices.iter().enumerate().rev() {
            if matches!(line_items[*index], LineItem::AbsolutelyPositioned(..)) {
                levels[place] = levels[place].min(next_level);
            }
            next_level = levels[place];
        }

        // `BidiInfo::reorder_visual` puts the contents of the line in the correct order as if one
        // was looking at the line from left-to-right. During this layout we do not lay out from
        // left to right, but from inline-start to inline-end.
        let mut order = BidiInfo::reorder_visual(&levels);
        if !is_left_to_right {
            order.reverse();
        }
        let mut places = vec![0; line_items.len()];
        for (place, index) in order.into_iter().enumerate() {
            places[indices[index]] = place;
        }

        let mut line_items: Vec<_> = line_items
            .into_iter()
            .enumerate()
            .map(|(index, item)| {
                let Some(range) = &boxes[index] else {
                    return ((places[index], 0), item);
                };
                let is_last_edge = match &item {
                    LineItem::InlineStartBoxPaddingBorderMargin(state) => {
                        state.writing_direction_reversed
                    },
                    LineItem::InlineEndBoxPaddingBorderMargin(state) => {
                        !state.writing_direction_reversed
                    },
                    _ => unreachable!("Only edges have a box"),
                };
                let pieces = range
                    .clone()
                    .filter(|index| boxes[*index].is_none())
                    .map(|index| places[index]);
                // The edges of a box are outside of those of the boxes in it.
                let length = range.len() as isize;
                let key = if is_last_edge {
                    (pieces.max().unwrap_or_default(), length)
                } else {
                    (pieces.min().unwrap_or_default(), -length)
                };
                (key, item)
            })
            .collect();
        line_items.sort_by_key(|(key, _)| *key);
        line_items.into_iter().map(|(_, item)| item).collect()
    }

    pub(super) fn layout(&mut self, line_items: Vec<LineItem>) -> Vec<FragmentAndLogicalRect> {
        let line_items = self.reorder_line_items_for_bidi(line_items);
        for item in line_items {
            // When preparing to lay out a new line item, start and end inline boxes, so that the current
            // inline box state reflects the item's parent. Items in the line are not necessarily in tree
            // order due to BiDi and other reordering so the inline box of the item could potentially be
            // any in the inline formatting context.
            self.prepare_layout_for_inline_box(item.inline_box_identifier());

            match item {
                LineItem::InlineStartBoxPaddingBorderMargin(state) => {
                    if state.writing_direction_reversed {
                        self.current_state
                            .flags
                            .insert(LineLayoutInlineContainerFlags::HAD_INLINE_END_PBM);
                    }
                },
                LineItem::InlineEndBoxPaddingBorderMargin(state) => {
                    self.current_state
                        .flags
                        .insert(LineLayoutInlineContainerFlags::IS_LAST);
                    if !state.writing_direction_reversed {
                        self.current_state
                            .flags
                            .insert(LineLayoutInlineContainerFlags::HAD_INLINE_END_PBM);
                    }
                },
                LineItem::TextRun(_, text_run) => self.layout_text_run(text_run),
                LineItem::Atomic(_, atomic) => self.layout_atomic(atomic),
                LineItem::AbsolutelyPositioned(_, absolute) => self.layout_absolute(absolute),
                LineItem::Float(_, float) => self.layout_float(float),
                LineItem::BlockLevel(_, block_level, positioning_context) => {
                    self.layout_block_level(block_level, positioning_context)
                },
                LineItem::Tab { advance, .. } => self.layout_tab(advance),
            }
        }

        // Move back to the root of the inline box tree, so that all boxes are ended.
        self.prepare_layout_for_inline_box(None);

        std::mem::take(&mut self.current_state.fragments_and_logical_rect)
    }

    fn current_positioning_context_mut(&mut self) -> &mut PositioningContext {
        if let Either::Left(ref mut positioning_context) = self
            .current_state
            .positioning_context_or_start_offset_in_parent
        {
            return positioning_context;
        }
        self.state_stack
            .iter_mut()
            .rev()
            .find_map(
                |state| match state.positioning_context_or_start_offset_in_parent {
                    Either::Left(ref mut positioning_context) => Some(positioning_context),
                    Either::Right(_) => None,
                },
            )
            .unwrap_or(self.layout.positioning_context)
    }

    fn start_inline_box(&mut self, identifier: &InlineBoxIdentifier) {
        let inline_box_state =
            &*self.layout.inline_box_states[identifier.index_in_inline_boxes as usize];
        let inline_box = self.layout.ifc.inline_boxes.get(identifier);
        let inline_box = &*(inline_box.borrow());

        let space_above_baseline = inline_box_state.calculate_space_above_baseline();
        let block_start_offset =
            self.calculate_inline_box_block_start(inline_box_state, space_above_baseline);

        let leading_edge_on_line = inline_box_state.leading_edge_on_current_line.take();
        let flags = if leading_edge_on_line {
            LineLayoutInlineContainerFlags::HAD_INLINE_START_PBM
        } else {
            LineLayoutInlineContainerFlags::empty()
        };

        let apply_leading_edge_pbm =
            !self.for_block_level && (inline_box_state.should_clone_pbm() || leading_edge_on_line);
        let leading_pbm = if apply_leading_edge_pbm {
            inline_box_state.pbm_inline_start()
        } else {
            Au::zero()
        };

        let positioning_context_or_start_offset_in_parent =
            match PositioningContext::new_for_layout_box_base(&inline_box.base) {
                Some(positioning_context) => Either::Left(positioning_context),
                None => Either::Right(self.current_positioning_context_mut().len()),
            };

        let containing_block = self.layout.containing_block();
        let style = &inline_box.base.style;
        let relative_offset = if style.get_box().position == Position::Relative {
            relative_offset_on_line(style, containing_block)
        } else {
            LogicalVec2::zero()
        };

        let parent_offset = LogicalVec2 {
            inline: self.current_state.inline_advance +
                self.current_state.parent_offset.inline +
                leading_pbm,
            block: block_start_offset,
        };

        self.cumulative_relative_offset += relative_offset;
        let outer_state = std::mem::replace(
            &mut self.current_state,
            LineItemLayoutInlineContainerState::new(
                Some(*identifier),
                parent_offset,
                relative_offset,
                block_start_offset + space_above_baseline,
                positioning_context_or_start_offset_in_parent,
                flags,
            ),
        );

        self.state_stack.push(outer_state);
    }

    fn end_inline_box(&mut self) {
        let outer_state = self.state_stack.pop().expect("Ended unknown inline box");
        let inner_state = std::mem::replace(&mut self.current_state, outer_state);
        self.cumulative_relative_offset -= inner_state.relative_offset;

        let identifier = inner_state.identifier.expect("Ended unknown inline box");
        let inline_box_state =
            &*self.layout.inline_box_states[identifier.index_in_inline_boxes as usize];
        let inline_box = self.layout.ifc.inline_boxes.get(&identifier);
        let inline_box = &*(inline_box.borrow());

        let containing_block = self.layout.containing_block();
        let containing_block_writing_mode = containing_block.style.writing_mode;

        let mut padding = inline_box_state.pbm.padding;
        let mut border = inline_box_state.pbm.border;
        let mut margin = inline_box_state.pbm.margin.auto_is(Au::zero);
        // PBM must not be cloned onto lines that exist only to support a block-level box.
        // See https://github.com/w3c/csswg-drafts/issues/14104
        if self.for_block_level {
            padding = LogicalSides::zero();
            border = LogicalSides::zero();
            margin = LogicalSides::zero();
        } else if !inline_box_state.should_clone_pbm() {
            let had_start = inner_state
                .flags
                .contains(LineLayoutInlineContainerFlags::HAD_INLINE_START_PBM);
            let had_end = inner_state
                .flags
                .contains(LineLayoutInlineContainerFlags::HAD_INLINE_END_PBM);

            if !had_start {
                padding.inline_start = Au::zero();
                border.inline_start = Au::zero();
                margin.inline_start = Au::zero();
            }
            if !had_end {
                padding.inline_end = Au::zero();
                border.inline_end = Au::zero();
                margin.inline_end = Au::zero();
            }
        }
        let pbm_sums = padding + border + margin;

        // Make `content_rect` relative to the parent Fragment.
        let content_rect = LogicalRect {
            start_corner: LogicalVec2 {
                inline: self.current_state.inline_advance + pbm_sums.inline_start,
                block: inner_state.parent_offset.block - self.current_state.parent_offset.block,
            } + inner_state.relative_offset,
            size: LogicalVec2 {
                inline: inner_state.inline_advance,
                block: if self.is_phantom_line {
                    Au::zero()
                } else {
                    inline_box_state.base.font_metrics.line_gap
                },
            },
        };

        let mut fragment = BoxFragment::new_with_writing_mode_override(
            inline_box.base.base_fragment_info,
            inline_box.base.style.clone(),
            FragmentChildren::Logical(inner_state.fragments_and_logical_rect),
            // Previously all the fragment's children were positioned relative to the linebox,
            // but they need to be made relative to this fragment.
            content_rect.as_physical_deprecated(containing_block),
            PhysicalBoxSides::from_logical(padding, border, margin, containing_block_writing_mode),
            None, /* specific_layout_info */
            containing_block_writing_mode.of_line_contents(),
        );
        if self.for_block_level {
            fragment.base.flags.insert(FragmentFlags::DO_NOT_PAINT);
        }

        // Sanderling: the containing block of absolutely positioned boxes reaches from the first
        // fragment to the last one, unless there is only one.
        let is_last = inner_state
            .flags
            .contains(LineLayoutInlineContainerFlags::IS_LAST);
        let mut positioning = inner_state.positioning_context_or_start_offset_in_parent;
        if let Some(inline_containing_block) = &inline_box_state.containing_block &&
            let Either::Left(positioning_context) = &mut positioning
        {
            let mut inline_containing_block = inline_containing_block.borrow_mut();
            let fragment_start = LogicalVec2 {
                inline: inner_state.parent_offset.inline,
                block: inner_state.parent_offset.block + self.line_metrics.block_offset,
            };
            let is_first = inline_containing_block.start.is_none();
            if is_first {
                inline_containing_block.start = Some(LogicalVec2 {
                    inline: fragment_start.inline - padding.inline_start,
                    block: fragment_start.block - padding.block_start,
                });
            }
            if self.for_block_level {
                if let Some(end) = self.block_level_end {
                    inline_containing_block.end = end;
                }
            } else if is_first || !self.is_phantom_line {
                inline_containing_block.end = LogicalVec2 {
                    inline: fragment_start.inline +
                        content_rect.size.inline +
                        padding.inline_end,
                    block: fragment_start.block + content_rect.size.block + padding.block_end,
                };
            }
            if !(is_first && is_last) && !positioning_context.is_empty() {
                inline_containing_block.waiting.push(WaitingAbsolutes {
                    positioning_context: std::mem::take(positioning_context),
                    fragment_start,
                    fragment_size: content_rect.size,
                    relative_offset: self.cumulative_relative_offset + inner_state.relative_offset,
                });
            }
        }

        match positioning {
            Either::Left(mut positioning_context) => {
                positioning_context
                    .layout_collected_children(self.layout.layout_context, &mut fragment);
                positioning_context.adjust_static_position_of_hoisted_fragments(
                    &content_rect,
                    containing_block_writing_mode.of_line_contents(),
                    PositioningContextLength::zero(),
                );
                self.current_positioning_context_mut()
                    .append(positioning_context);
            },
            Either::Right(start_offset) => {
                self.current_positioning_context_mut()
                    .adjust_static_position_of_hoisted_fragments(
                        &content_rect,
                        containing_block_writing_mode.of_line_contents(),
                        start_offset,
                    );
            },
        }

        self.current_state.inline_advance += inner_state.inline_advance + pbm_sums.inline_sum();

        let fragment = Fragment::Box(fragment.into_arc());
        inline_box.base.add_fragment(fragment.clone());
        self.current_state
            .fragments_and_logical_rect
            .push(FragmentAndLogicalRect::new(fragment, content_rect));
    }

    fn calculate_inline_box_block_start(
        &self,
        inline_box_state: &InlineBoxContainerState,
        space_above_baseline: Au,
    ) -> Au {
        if self.is_phantom_line {
            return Au::zero();
        };
        let font_metrics = &inline_box_state.base.font_metrics;
        let style = &inline_box_state.base.style;
        let line_gap = font_metrics.line_gap;

        // The baseline offset that we have in `Self::baseline_offset` is relative to the line
        // baseline, so we need to make it relative to the line block start.
        match inline_box_state.base.style.get_baseline_shift() {
            BaselineShift::Keyword(BaselineShiftKeyword::Top) => {
                let line_height = line_height(style, font_metrics, &inline_box_state.base.flags);
                (line_height - line_gap).scale_by(0.5)
            },
            BaselineShift::Keyword(BaselineShiftKeyword::Center) => {
                (self.line_metrics.block_size - line_gap).scale_by(0.5)
            },
            BaselineShift::Keyword(BaselineShiftKeyword::Bottom) => {
                let line_height = line_height(style, font_metrics, &inline_box_state.base.flags);
                let half_leading = (line_height - line_gap).scale_by(0.5);
                self.line_metrics.block_size - line_height + half_leading
            },
            _ => {
                self.line_metrics.baseline_block_offset + inline_box_state.base.baseline_offset -
                    space_above_baseline
            },
        }
    }

    fn layout_text_run(&mut self, text_item: TextRunLineItem) {
        if text_item.text.is_empty() && !text_item.is_empty_for_text_cursor {
            return;
        }

        let mut number_of_justification_opportunities = 0;
        let mut inline_advance = text_item
            .text
            .iter()
            .map(|shaped_text_slice| {
                number_of_justification_opportunities += shaped_text_slice.total_word_separators();
                shaped_text_slice.total_advance()
            })
            .sum();

        if !self.justification_adjustment.is_zero() {
            inline_advance += self
                .justification_adjustment
                .scale_by(number_of_justification_opportunities as f32);
        }

        // The block start of the TextRun is often zero (meaning it has the same font metrics as the
        // inline box's strut), but for children of the inline formatting context root or for
        // fallback fonts that use baseline relative alignment, it might be different.
        let font_metrics = text_item.info.font_info.font.metrics();
        let start_corner = LogicalVec2 {
            inline: self.current_state.inline_advance,
            block: self.current_state.baseline_offset -
                font_metrics.ascent -
                self.current_state.parent_offset.block,
        };
        let content_rect = LogicalRect {
            start_corner,
            size: LogicalVec2 {
                block: font_metrics.line_gap,
                inline: inline_advance,
            },
        };

        let font_key = text_item.info.font_info.font.key(
            self.layout.layout_context.painter_id,
            &self.layout.layout_context.font_context,
        );

        self.current_state.inline_advance += inline_advance;
        self.current_state
            .fragments_and_logical_rect
            .push(FragmentAndLogicalRect::new(
                Fragment::Text(Arc::new(TextFragment {
                    base: BaseFragment::new(text_item.base_fragment_info, PhysicalRect::zero()),
                    run_data: text_item.text_fragment_run_data,
                    font_metrics: font_metrics.clone(),
                    font_key,
                    font: text_item.info.font_info.font.clone(),
                    glyphs: text_item.text,
                    justification_adjustment: self.justification_adjustment,
                    character_range_in_dom_node: text_item.character_range_in_dom_node,
                    is_empty_for_text_cursor: text_item.is_empty_for_text_cursor,
                    emphasis: text_item.emphasis,
                    is_upright: text_item.info.font_info.upright,
                    is_east_asian: matches!(
                        text_item.info.script,
                        Script::Han |
                            Script::Hiragana |
                            Script::Katakana |
                            Script::Hangul |
                            Script::Bopomofo |
                            Script::Yi
                    ),
                })),
                content_rect,
            ));
    }

    fn layout_atomic(&mut self, atomic: AtomicLineItem) {
        // The initial `start_corner` of the Fragment is only the PaddingBorderMargin sum start
        // offset, which is the sum of the start component of the padding, border, and margin.
        // This needs to be added to the calculated block and inline positions.
        // Make the final result relative to the parent box.
        let containing_block = self.containing_block();
        let ifc_writing_mode = containing_block.style.writing_mode;
        let content_rect = {
            let atomic_fragment = &atomic.fragment;
            let block_start = atomic.calculate_block_start(&self.line_metrics);
            let padding_border_margin_sides = LogicalSides::from_physical(
                &atomic_fragment.padding_border_margin(),
                ifc_writing_mode.of_line_contents(),
            );

            let mut atomic_offset = LogicalVec2 {
                inline: self.current_state.inline_advance - atomic.inline_shift +
                    padding_border_margin_sides.inline_start,
                block: block_start - self.current_state.parent_offset.block +
                    padding_border_margin_sides.block_start,
            };

            let style = atomic_fragment.style();
            if style.get_box().position == Position::Relative {
                atomic_offset += relative_offset_on_line(&style, containing_block);
            }

            // Reconstruct a logical rectangle relative to the inline box container that will be used
            // after the inline box is processed to find a final physical rectangle.
            LogicalRect {
                start_corner: atomic_offset,
                size: LogicalVec2::from_physical_size(
                    &atomic_fragment.content_rect().size,
                    ifc_writing_mode,
                ),
            }
        };

        let mut positioning_context = atomic.positioning_context;
        positioning_context.adjust_static_position_of_hoisted_fragments(
            &content_rect,
            containing_block.style.writing_mode.of_line_contents(),
            PositioningContextLength::zero(),
        );
        self.current_positioning_context_mut()
            .append(positioning_context);

        self.current_state.inline_advance += atomic.size.inline;

        self.current_state
            .fragments_and_logical_rect
            .push(FragmentAndLogicalRect::new(
                Fragment::Box(atomic.fragment),
                content_rect,
            ));
    }

    fn layout_absolute(&mut self, absolute: AbsolutelyPositionedLineItem) {
        let absolutely_positioned_box = (*absolute.absolutely_positioned_box).borrow();
        let style = absolutely_positioned_box.context.style();

        // From https://drafts.csswg.org/css2/#abs-non-replaced-width
        // > The static-position containing block is the containing block of a
        // > hypothetical box that would have been the first box of the element if its
        // > specified position value had been static and its specified float had been
        // > none. (Note that due to the rules in section 9.7 this hypothetical
        // > calculation might require also assuming a different computed value for
        // > display.)
        //
        // This box is different based on the original `display` value of the
        // absolutely positioned element. If it's `inline` it would be placed inline
        // at the top of the line, but if it's block it would be placed in a new
        // block position after the linebox established by this line.
        let block_position = self.layout.placement_state.current_margin.solve() -
            self.current_state.parent_offset.block;
        // Sanderling: here, everything is measured from the side that the tops of the letters point to.
        // If that is not where the line starts, its start and end change places.
        let containing_block_writing_mode = self.containing_block().style.writing_mode;
        let is_inverted = containing_block_writing_mode.is_line_inverted();
        let (line_start, line_end) = match is_inverted {
            true => (
                self.line_metrics.block_size -
                    self.current_state.parent_offset.block -
                    self.layout.placement_state.current_margin.solve(),
                -self.current_state.parent_offset.block -
                    self.layout.placement_state.current_margin.solve(),
            ),
            false => (
                block_position,
                block_position + self.line_metrics.block_size,
            ),
        };
        let initial_start_corner =
            if style.get_box().original_display.outside() == DisplayOutside::Inline {
                // Top of the line at the current inline position.
                LogicalVec2 {
                    inline: self.current_state.inline_advance,
                    block: line_start,
                }
            } else {
                // After the bottom of the line at the start of the inline formatting context.
                // Note that phantom lines are treated as being zero-height for this purpose.
                // <https://drafts.csswg.org/css-inline-3/#invisible-line-boxes>
                LogicalVec2 {
                    inline: -self.current_state.parent_offset.inline,
                    block: if absolute.preceding_line_content_would_produce_phantom_line {
                        line_start
                    } else {
                        line_end
                    },
                }
            };

        // Since alignment of absolutes in inlines is currently always `start`, the size of
        // of the static position rectangle does not matter.
        let static_position_rect = LogicalRect {
            start_corner: initial_start_corner,
            size: LogicalVec2::zero(),
        };

        let hoisted_box = AbsolutelyPositionedBox::to_hoisted(
            absolute.absolutely_positioned_box.clone(),
            StaticPositionRect::new(
                static_position_rect,
                containing_block_writing_mode.of_line_contents(),
            ),
            LogicalVec2 {
                inline: AlignFlags::START,
                block: AlignFlags::START,
            },
            containing_block_writing_mode,
        );

        let hoisted_fragment = hoisted_box.fragment.clone();
        self.current_positioning_context_mut().push(hoisted_box);
        self.current_state
            .fragments_and_logical_rect
            .push(FragmentAndLogicalRect::new(
                Fragment::AbsoluteOrFixedPositionedPlaceholder(hoisted_fragment),
                LogicalRect::zero(),
            ));
    }

    fn layout_float(&mut self, mut float: FloatLineItem) {
        // The `BoxFragment` for this float is positioned relative to the IFC, so we need
        // to move it to be positioned relative to our parent InlineBox line item. Float
        // fragments are children of these InlineBoxes and not children of the inline
        // formatting context, so that they are parented properly for StackingContext
        // properties such as opacity & filters.
        let offset = LogicalVec2 {
            inline: Au::zero(),
            block: -self.line_metrics.block_offset,
        } - self.current_state.parent_offset -
            self.cumulative_relative_offset;
        // Sanderling: here, everything is measured from the side that the tops of the letters point to.
        if self
            .containing_block()
            .style
            .writing_mode
            .is_line_inverted()
        {
            let rect = &mut float.fragment.logical_rect;
            rect.start_corner.block = self.line_metrics.block_size + self.line_metrics.block_offset * 2 -
                rect.start_corner.block -
                rect.size.block;
        }
        float.fragment.logical_rect.start_corner += offset;

        self.current_state
            .fragments_and_logical_rect
            .push(float.fragment.map_fragment(Fragment::Float));
    }

    fn layout_block_level(
        &mut self,
        mut block_level: FragmentAndLogicalRect,
        positioning_context: Option<PositioningContext>,
    ) {
        // Sanderling: the boxes that belong to an inline box around the block.
        if let Some(mut positioning_context) = positioning_context {
            let writing_mode = self.containing_block().style.writing_mode;
            if let Some(fragment) = block_level.fragment.retrieve_box_fragment() {
                let sides = LogicalSides::from_physical(
                    &(fragment.padding() + fragment.border()),
                    writing_mode,
                );
                let margin = LogicalSides::from_physical(&fragment.margin(), writing_mode);
                let rect = &block_level.logical_rect;
                let block_size = rect.size.block + sides.block_sum();
                if block_size > Au::zero() {
                    self.block_level_end = Some(LogicalVec2 {
                        inline: rect.start_corner.inline +
                            rect.size.inline +
                            sides.inline_end +
                            margin.inline_end,
                        block: rect.start_corner.block + rect.size.block + sides.block_end,
                    });
                }
            }
            positioning_context.adjust_static_position_of_hoisted_fragments(
                &LogicalRect {
                    start_corner: LogicalVec2 {
                        inline: -self.current_state.parent_offset.inline,
                        block: -self.current_state.parent_offset.block -
                            self.line_metrics.block_offset,
                    },
                    size: LogicalVec2 {
                        inline: self.containing_block().inline_size(),
                        block: Au::zero(),
                    },
                },
                writing_mode,
                PositioningContextLength::zero(),
            );
            self.current_positioning_context_mut()
                .append(positioning_context);
        }

        let content_rect = &mut block_level.logical_rect;
        // Block-level boxes are always placed at the logical origin of the line.
        content_rect.start_corner.inline -= self.current_state.parent_offset.inline;
        content_rect.start_corner.block -= self.line_metrics.block_offset;
        self.current_state
            .fragments_and_logical_rect
            .push(block_level);
    }

    #[inline]
    fn containing_block(&self) -> &ContainingBlock<'_> {
        self.layout.containing_block()
    }

    fn layout_tab(&mut self, advance: Au) {
        self.current_state.inline_advance += advance;
    }
}

pub(super) enum LineItem {
    InlineStartBoxPaddingBorderMargin(Rc<InlineBoxContainerState>),
    InlineEndBoxPaddingBorderMargin(Rc<InlineBoxContainerState>),
    TextRun(Option<InlineBoxIdentifier>, TextRunLineItem),
    Atomic(Option<InlineBoxIdentifier>, AtomicLineItem),
    AbsolutelyPositioned(Option<InlineBoxIdentifier>, AbsolutelyPositionedLineItem),
    Float(Option<InlineBoxIdentifier>, FloatLineItem),
    /// Sanderling: the [`PositioningContext`] is there if an inline box around the block-level box
    /// is a containing block for absolutely positioned boxes.
    BlockLevel(
        Option<InlineBoxIdentifier>,
        FragmentAndLogicalRect,
        Option<PositioningContext>,
    ),
    Tab {
        inline_box_identifier: Option<InlineBoxIdentifier>,
        advance: Au,
        bidi_level: Level,
        conditionally_hangs: bool,
    },
}

impl LineItem {
    pub(crate) fn is_in_flow_content(&self) -> bool {
        matches!(
            self,
            Self::TextRun(..) | Self::Atomic(..) | Self::BlockLevel(..)
        )
    }

    pub(super) fn inline_box_identifier(&self) -> Option<InlineBoxIdentifier> {
        match self {
            LineItem::InlineStartBoxPaddingBorderMargin(state) => Some(state.identifier),
            LineItem::InlineEndBoxPaddingBorderMargin(state) => Some(state.identifier),
            LineItem::TextRun(identifier, _) => *identifier,
            LineItem::Atomic(identifier, _) => *identifier,
            LineItem::AbsolutelyPositioned(identifier, _) => *identifier,
            LineItem::Float(identifier, _) => *identifier,
            LineItem::BlockLevel(identifier, ..) => *identifier,
            LineItem::Tab {
                inline_box_identifier,
                ..
            } => *inline_box_identifier,
        }
    }

    pub(super) fn trim_whitespace_at_start(&mut self, whitespace_trimmed: &mut Au) -> bool {
        match self {
            LineItem::InlineStartBoxPaddingBorderMargin(_) => true,
            LineItem::InlineEndBoxPaddingBorderMargin(_) => true,
            LineItem::TextRun(_, item) => item.trim_whitespace_at_start(whitespace_trimmed),
            LineItem::Atomic(..) => false,
            LineItem::AbsolutelyPositioned(..) => true,
            LineItem::Float(..) => true,
            LineItem::BlockLevel(..) => true,
            LineItem::Tab { .. } => false,
        }
    }
}

/// Sanderling: white space at the end of a line goes to the end of the line, whatever the direction
/// of the text before it.
///
/// <https://www.unicode.org/reports/tr9/#L1>
fn reset_level_of_trailing_white_space(line_items: &mut Vec<LineItem>, is_left_to_right: bool) {
    let level = match is_left_to_right {
        true => Level::ltr(),
        false => Level::rtl(),
    };
    let mut index = line_items.len();
    while index > 0 {
        index -= 1;
        match &mut line_items[index] {
            LineItem::InlineStartBoxPaddingBorderMargin(_) |
            LineItem::InlineEndBoxPaddingBorderMargin(_) |
            LineItem::Float(..) |
            LineItem::AbsolutelyPositioned(..) => {},
            LineItem::Atomic(..) | LineItem::BlockLevel(..) => return,
            LineItem::Tab { bidi_level, .. } => *bidi_level = level,
            LineItem::TextRun(_, text_run) if text_run.is_white_space() => {
                text_run.info = text_run.info.with_bidi_level(level);
            },
            LineItem::TextRun(identifier, text_run) => {
                if text_run.info.font_info.bidi_level == level {
                    return;
                }
                if let Some(mut white_space) = text_run.split_off_trailing_white_space() {
                    white_space.info = white_space.info.with_bidi_level(level);
                    let item = LineItem::TextRun(*identifier, white_space);
                    line_items.insert(index + 1, item);
                }
                return;
            },
        }
    }
}

pub(super) struct TextRunLineItem {
    pub text_fragment_run_data: Arc<SharedTextRunData>,
    pub info: FontAndScriptInfo,
    pub base_fragment_info: BaseFragmentInfo,
    pub text: Vec<Arc<ShapedTextSlice>>,
    /// The range of characters this [`TextRunLineItem`] represents within the text of its
    /// original DOM node (modified by text transformation).
    pub character_range_in_dom_node: Range<Utf32CodeUnits>,
    /// Whether or not this [`TextFragment`] is an empty fragment added for the
    /// benefit of placing a text cursor on an otherwise empty editable line.
    pub is_empty_for_text_cursor: bool,
    /// Sanderling: the marks of `text-emphasis`.
    pub emphasis: Option<Arc<EmphasisMark>>,
}

impl TextRunLineItem {
    /// Sanderling: splits off the white space at the end, if there is any and something else is
    /// before it.
    fn split_off_trailing_white_space(&mut self) -> Option<Self> {
        let mut text = Vec::new();
        while let Some(last) = self.text.last_mut() {
            if !last.has_non_hangable_non_removable_content() {
                text.extend(self.text.pop());
                continue;
            }
            text.extend(last.split_off_trailing_white_space());
            break;
        }
        if text.is_empty() {
            return None;
        }
        text.reverse();
        let mut range = self.character_range_in_dom_node.clone();
        for slice in &text {
            self.character_range_in_dom_node.end -= slice.character_count();
        }
        range.start = self.character_range_in_dom_node.end;
        Some(Self {
            text_fragment_run_data: self.text_fragment_run_data.clone(),
            info: self.info.clone(),
            base_fragment_info: self.base_fragment_info,
            text,
            character_range_in_dom_node: range,
            is_empty_for_text_cursor: false,
            emphasis: None,
        })
    }

    fn is_white_space(&self) -> bool {
        self.text
            .iter()
            .all(|slice| !slice.has_non_hangable_non_removable_content())
    }

    /// Sanderling: coalesce `other` into `self` when both represent adjacent LTR slices of the
    /// same text run with identical fragment metadata, font, and script. RTL runs are left
    /// separate because `BidiInfo::reorder_visual` reverses odd-level runs at the `LineItem`
    /// granularity while `TextFragment::glyphs` is painted left-to-right.
    pub(crate) fn try_merge(&mut self, other: &mut Self) -> bool {
        if self.is_empty_for_text_cursor ||
            other.is_empty_for_text_cursor ||
            self.emphasis.is_some() ||
            other.emphasis.is_some() ||
            !self.info.font_info.bidi_level.is_ltr() ||
            !Arc::ptr_eq(&self.text_fragment_run_data, &other.text_fragment_run_data) ||
            self.base_fragment_info.tag != other.base_fragment_info.tag ||
            self.base_fragment_info.flags.bits() != other.base_fragment_info.flags.bits() ||
            self.info.script != other.info.script ||
            !Arc::ptr_eq(&self.info.font_info, &other.info.font_info) ||
            self.character_range_in_dom_node.end != other.character_range_in_dom_node.start
        {
            return false;
        }

        self.text.append(&mut other.text);
        self.character_range_in_dom_node.end = other.character_range_in_dom_node.end;
        true
    }

    /// Trim the removable white space at the end of this [`TextRunLineItem`].
    pub(crate) fn trim_removable_white_space_at_end(&mut self) {
        while let Some(last) = self.text.last_mut() {
            if last.all_removable() {
                if let Some(popped) = self.text.pop() {
                    // Sanderling: keep `character_range_in_dom_node` synchronized when a merged
                    // all-removable trailing slice is dropped.
                    self.character_range_in_dom_node.end = self
                        .character_range_in_dom_node
                        .end
                        .saturating_sub(popped.character_count());
                }
                continue;
            }
            *last = last.without_removable_white_space();
            break;
        }
    }

    fn trim_whitespace_at_start(&mut self, whitespace_trimmed: &mut Au) -> bool {
        let index_of_first_non_whitespace = self
            .text
            .iter()
            .position(|slice| !slice.all_removable())
            .unwrap_or(self.text.len());

        for slice in self.text.drain(0..index_of_first_non_whitespace) {
            *whitespace_trimmed += slice.total_advance();
            // Sanderling: advance start offset when merged leading whitespace slices are trimmed.
            self.character_range_in_dom_node.start += slice.character_count();
        }

        // Only keep going if we only encountered whitespace.
        self.text.is_empty()
    }

    /// Returns a [`TrailingWhiteSpace`] with the measurement of hanging
    /// and removable white space and boolean saying whether or not there
    /// was preceding content.
    pub(crate) fn trailing_white_space(&self) -> (TrailingWhiteSpace<Au>, bool) {
        let mut hangable = Au::zero();
        let mut removable = Au::zero();
        let mut preceded_by_content = false;

        for slice in self.text.iter().rev() {
            if hangable.is_zero() {
                removable += slice.removable_advance();
            } else {
                hangable += slice.removable_advance();
            }
            hangable += slice.hangable_advance();

            if slice.has_non_hangable_non_removable_content() {
                preceded_by_content = true;
                break;
            }
        }

        (
            TrailingWhiteSpace {
                hangable,
                removable,
            },
            preceded_by_content,
        )
    }
}

pub(super) struct AtomicLineItem {
    pub fragment: Arc<BoxFragment>,
    pub size: LogicalVec2<Au>,
    pub positioning_context: PositioningContext,

    /// The block offset of this items' baseline relative to the baseline of the line.
    /// This will be zero for boxes with `vertical-align: top` and `vertical-align:
    /// bottom` since their baselines are calculated late in layout.
    pub baseline_offset_in_parent: Au,

    /// The offset of the baseline inside this item.
    pub baseline_offset_in_item: Au,

    /// Sanderling: how far an `<rt>` is moved back, to be over its base.
    pub inline_shift: Au,

    /// The BiDi level of this [`AtomicLineItem`] to enable reordering.
    pub bidi_level: Level,
}

impl AtomicLineItem {
    /// Given the metrics for a line, our vertical alignment, and our block size, find a block start
    /// position relative to the top of the line.
    fn calculate_block_start(&self, line_metrics: &LineMetrics) -> Au {
        match self.fragment.style().get_baseline_shift() {
            BaselineShift::Keyword(BaselineShiftKeyword::Top) => Au::zero(),
            BaselineShift::Keyword(BaselineShiftKeyword::Center) => {
                (line_metrics.block_size - self.size.block).scale_by(0.5)
            },
            BaselineShift::Keyword(BaselineShiftKeyword::Bottom) => {
                line_metrics.block_size - self.size.block
            },

            // This covers all baseline-relative vertical alignment.
            _ => {
                let baseline = line_metrics.baseline_block_offset + self.baseline_offset_in_parent;
                baseline - self.baseline_offset_in_item
            },
        }
    }
}

pub(super) struct AbsolutelyPositionedLineItem {
    pub absolutely_positioned_box: ArcRefCell<AbsolutelyPositionedBox>,
    /// Whether the line would be phantom if it were to end before the abspos.
    /// This is used when computing the static position (in the block axis) of
    /// an abspos whose original display had a block outer display type.
    pub preceding_line_content_would_produce_phantom_line: bool,
}

pub(super) struct FloatLineItem {
    pub fragment: WithLogicalRect<Arc<BoxFragment>>,
    /// Whether or not this float Fragment has been placed yet. Fragments that
    /// do not fit on a line need to be placed after the hypothetical block start
    /// of the next line.
    pub needs_placement: bool,
    /// The range of indices of the absolutes that escaped this `FloatBox`.
    /// This is used to adjust their static positioning rect once the final
    /// position of this float is known.
    pub range: Range<PositioningContextLength>,
}
