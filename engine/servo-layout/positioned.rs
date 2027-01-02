/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::VecDeque;
use std::mem;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use app_units::Au;
use malloc_size_of_derive::MallocSizeOf;
use rayon::iter::IntoParallelRefMutIterator;
use rayon::prelude::{IndexedParallelIterator, ParallelIterator};
use servo_arc::Arc as ServoArc;
use style::Zero;
use style::computed_values::position::T as Position;
use style::logical_geometry::{LogicalAxis, PhysicalSide, WritingMode};
use style::properties::ComputedValues;
use style::values::computed::LengthPercentage;
use style::values::specified::align::AlignFlags;

use crate::PropagatedBoxTreeData;
use crate::anchor_positioning::{
    AnchorIndex, Attempt, BoxToPlace, OriginalContainingBlock, Scroller, uses_anchors,
};
use crate::cell::{ArcRefCell, RefOrAtomicRef};
use crate::containing_block::{
    ConstraintSpace, ContainingBlock, ContainingBlockSize, DefiniteContainingBlock,
};
use crate::context::LayoutContext;
use crate::dom_traversal::{Contents, NodeAndStyleInfo};
use crate::formatting_contexts::IndependentFormattingContext;
use crate::fragment_tree::{
    BoxFragment, Fragment, FragmentFlags, HoistedSharedFragment, LayoutRootFragment,
    PhysicalBoxSides, Tag, WithLogicalRect, reachable_overflow,
};
use crate::geom::{
    AuOrAuto, LengthPercentageOrAuto, LogicalRect, LogicalSides, LogicalSides1D, LogicalVec2,
    PhysicalPoint, PhysicalRect, PhysicalSize, PhysicalVec, starts_at_same_side,
};
use crate::layout_box_base::{IndependentFormattingContextLayoutResult, LayoutBoxBase};
use crate::layout_root::LayoutRootInputs;
use crate::sizing::{
    ContentSizes, LazySize, Size, SizeConstraint, Sizes, TransferredInlineSize,
    compute_ratio_dependent_block_size,
};
use crate::style_ext::{Clamp, ComputedValuesExt, ContentBoxSizesAndPBM, DisplayInside};

#[derive(Debug, MallocSizeOf)]
pub(crate) struct AbsolutelyPositionedBox {
    pub context: IndependentFormattingContext,
}

#[derive(Clone, Copy, MallocSizeOf)]
pub(crate) struct StaticPositionRect {
    rect: LogicalRect<Au>,
    writing_mode: WritingMode,
}

impl Default for StaticPositionRect {
    fn default() -> Self {
        Self {
            rect: Default::default(),
            writing_mode: WritingMode::empty(),
        }
    }
}

impl StaticPositionRect {
    pub(crate) fn new(rect: LogicalRect<Au>, writing_mode: WritingMode) -> Self {
        Self { rect, writing_mode }
    }

    /// Return a version of this [`StaticPositionRect`] in the coordinate space of a parent
    /// box.
    ///  - `parent_writing_mode`: The [`WritingMode`] of the new parent box.
    ///  - `child_container_size`: The child container size used for the translation in the
    ///    writing mode of the new parent box.
    pub(crate) fn in_writing_mode(
        &self,
        child_container_size: LogicalVec2<Au>,
        parent_writing_mode: WritingMode,
    ) -> Self {
        if parent_writing_mode == self.writing_mode {
            return *self;
        }

        let size_in_old_writing_mode = LogicalVec2::from_physical_size(
            &child_container_size.to_physical_size(parent_writing_mode),
            self.writing_mode,
        );
        let physical_rect = self
            .rect
            .as_physical(self.writing_mode, size_in_old_writing_mode);

        Self {
            writing_mode: parent_writing_mode,
            rect: LogicalRect::from_physical(
                physical_rect,
                parent_writing_mode,
                child_container_size,
            ),
        }
    }

    /// Create a new version of this [`StaticPositionRect`] in the coordinate space of
    /// the parent box.
    ///  - `child_rect`: The rectangle of the child in the coordinate space of the parent.
    ///  - `parent_writing_mode`: The writing mode of the parent.
    pub(crate) fn relative_to_parent(
        &self,
        child_rect: &LogicalRect<Au>,
        parent_writing_mode: WritingMode,
    ) -> Self {
        let mut relative = self.in_writing_mode(child_rect.size, parent_writing_mode);
        relative.rect.start_corner += child_rect.start_corner;
        relative
    }
}

#[derive(Clone, MallocSizeOf)]
pub(crate) struct HoistedAbsolutelyPositionedBox {
    absolutely_positioned_box: ArcRefCell<AbsolutelyPositionedBox>,
    /// A reference to a Fragment which is shared between this `HoistedAbsolutelyPositionedBox`
    /// and its placeholder `AbsoluteOrFixedPositionedFragment` in the original tree position.
    /// This will be used later in order to paint this hoisted box in tree order.
    pub fragment: ArcRefCell<HoistedSharedFragment>,
    /// The adjusted "static-position rect" of this absolutely positioned box. This is
    /// defined by the layout mode from which the box originates. This is the
    /// [`HoistedSharedFragment::original_static_position_rect`] adjusted by the offests
    /// of ancestors between the tree position of the absolute and the
    /// [`PostioningContext`] that holds this [`HoistedAbsolutelyPositionedBox`].
    ///
    /// If the value is `None`, the original static position rect has not been adjusted yet.
    ///
    /// See <https://drafts.csswg.org/css-position-3/#staticpos-rect>
    pub adjusted_static_position_rect: Option<StaticPositionRect>,
    /// The resolved alignment values used for aligning this absolutely positioned element
    /// if the "static-position rect" ends up being the "inset-modified containing block".
    /// These values are dependent on the layout mode (currently only interesting for
    /// flexbox).
    pub resolved_alignment: LogicalVec2<AlignFlags>,
    /// This is the [`WritingMode`] of the original parent of the element that created this
    /// hoisted absolutely-positioned fragment. This helps to interpret the offset for
    /// static positioning. If the writing mode is right-to-left or bottom-to-top, the static
    /// offset needs to be adjusted by the absolutely positioned element's inline size.
    pub original_parent_writing_mode: WritingMode,
}

impl AbsolutelyPositionedBox {
    pub fn new(context: IndependentFormattingContext) -> Self {
        Self { context }
    }

    pub fn construct(
        context: &LayoutContext,
        node_info: &NodeAndStyleInfo,
        display_inside: DisplayInside,
        contents: Contents,
    ) -> Self {
        Self {
            context: IndependentFormattingContext::construct(
                context,
                node_info,
                display_inside,
                contents,
                // Text decorations are not propagated to any out-of-flow descendants. In addition,
                // absolutes don't affect the size of ancestors so it is fine to allow descendent
                // tables to resolve percentage columns.
                PropagatedBoxTreeData::default(),
            ),
        }
    }

    pub(crate) fn to_hoisted(
        absolutely_positioned_box: ArcRefCell<Self>,
        static_position_rect: StaticPositionRect,
        resolved_alignment: LogicalVec2<AlignFlags>,
        original_parent_writing_mode: WritingMode,
    ) -> HoistedAbsolutelyPositionedBox {
        HoistedAbsolutelyPositionedBox {
            fragment: ArcRefCell::new(HoistedSharedFragment::new(static_position_rect)),
            adjusted_static_position_rect: None,
            resolved_alignment,
            original_parent_writing_mode,
            absolutely_positioned_box,
        }
    }
}

#[derive(Clone, Default, MallocSizeOf)]
pub(crate) struct PositioningContext {
    absolutes: Vec<HoistedAbsolutelyPositionedBox>,
}

impl PositioningContext {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.absolutes.is_empty()
    }

    #[inline]
    pub(crate) fn new_for_layout_box_base(layout_box_base: &LayoutBoxBase) -> Option<Self> {
        Self::new_for_style_and_fragment_flags(
            &layout_box_base.style,
            &layout_box_base.base_fragment_info.flags,
        )
    }

    fn new_for_style_and_fragment_flags(
        style: &ComputedValues,
        flags: &FragmentFlags,
    ) -> Option<Self> {
        if style.establishes_containing_block_for_absolute_descendants(*flags) {
            Some(Self::default())
        } else {
            None
        }
    }

    /// Absolute and fixed position fragments are hoisted up to their containing blocks
    /// from their tree position. When these fragments have static inset start positions,
    /// that position (relative to the ancestor containing block) needs to be included
    /// with the hoisted fragment so that it can be laid out properly at the containing
    /// block.
    ///
    /// This function is used to update the static position of hoisted boxes added after
    /// the given index at every level of the fragment tree as the hoisted fragments move
    /// up to their containing blocks. Once an ancestor fragment is laid out, this
    /// function can be used to aggregate its offset to any descendent boxes that are
    /// being hoisted. In this case, the appropriate index to use is the result of
    /// [`PositioningContext::len()`] cached before laying out the [`Fragment`].
    ///
    /// - `child_rect`: The logical rectangle of the child in the parent's content box.
    /// - `parent_writing_mode`: The writing mode of the parent that we are adjusting into.
    pub(crate) fn adjust_static_position_of_hoisted_fragments(
        &mut self,
        child_rect: &LogicalRect<Au>,
        parent_writing_mode: WritingMode,
        index: PositioningContextLength,
    ) {
        self.adjust_static_position_of_hoisted_fragments_in_range(
            child_rect,
            parent_writing_mode,
            &(index..self.len()),
        )
    }

    /// Added for Sanderling: tells where the boxes from `index` on would be now that what is around
    /// them has been put into columns.
    pub(crate) fn move_static_positions(
        &mut self,
        index: PositioningContextLength,
        moved: impl Fn(LogicalVec2<Au>) -> LogicalVec2<Au>,
    ) {
        for hoisted_box in &mut self.absolutes[index.0..] {
            let mut rect = hoisted_box.static_position_rect();
            rect.rect.start_corner = moved(rect.rect.start_corner);
            hoisted_box.adjusted_static_position_rect = Some(rect);
        }
    }

    /// See documentation for [PositioningContext::adjust_static_position_of_hoisted_fragments].
    pub(crate) fn adjust_static_position_of_hoisted_fragments_in_range(
        &mut self,
        child_rect: &LogicalRect<Au>,
        parent_writing_mode: WritingMode,
        range: &Range<PositioningContextLength>,
    ) {
        for hoisted_box in &mut self.absolutes[range.start.0..range.end.0] {
            hoisted_box.adjust_static_position_rect(child_rect, parent_writing_mode);
        }
    }

    /// Given `fragment_layout_fn`, a closure which lays out a fragment in a provided
    /// `PositioningContext`, create a new positioning context if necessary for the fragment and
    /// lay out the fragment and all its children. Returns the newly created `BoxFragment`.
    pub(crate) fn layout_maybe_position_relative_fragment(
        &mut self,
        layout_context: &LayoutContext,
        containing_block: &ContainingBlock,
        base: &LayoutBoxBase,
        fragment_layout_fn: impl FnOnce(&mut Self) -> WithLogicalRect<BoxFragment>,
    ) -> WithLogicalRect<BoxFragment> {
        // If a new `PositioningContext` isn't necessary, simply create the fragment using
        // the given closure and the current `PositioningContext`.
        let establishes_containing_block_for_absolutes = base
            .style
            .establishes_containing_block_for_absolute_descendants(base.base_fragment_info.flags);
        if !establishes_containing_block_for_absolutes {
            return fragment_layout_fn(self);
        }

        let mut new_context = PositioningContext::default();
        let mut new_fragment = fragment_layout_fn(&mut new_context);

        // Lay out all of the absolutely positioned children for this fragment, and, if it
        // isn't a containing block for fixed elements, then pass those up to the parent.
        new_context.layout_collected_children(layout_context, &mut new_fragment.fragment);
        self.append(new_context);

        if base.style.get_box().position == Position::Relative {
            let relative_adjustement = relative_adjustement(&base.style, containing_block);
            new_fragment.logical_rect.start_corner += relative_adjustement;
            new_fragment.fragment.base.translate_rect(
                relative_adjustement
                    .to_physical_offset(containing_block.style.writing_mode)
                    .into(),
            );
        }

        new_fragment
    }

    fn forget_unhoisted_boxes(&mut self, fragment: &BoxFragment) {
        let style = fragment.style();
        debug_assert!(
            style.establishes_containing_block_for_absolute_descendants(fragment.base.flags)
        );
        // Retain top layer boxes, so they do not get laid out against this box and instead end up
        // in the initial containing block.
        if style.establishes_containing_block_for_all_descendants(fragment.base.flags) {
            self.absolutes
                .retain(|hoisted_box| hoisted_box.in_top_layer());
        } else {
            self.absolutes.retain(|hoisted_box| {
                hoisted_box.position() == Position::Fixed || hoisted_box.in_top_layer()
            });
        }
    }

    fn take_boxes_for_fragment(
        &mut self,
        style: &ComputedValues,
        flags: FragmentFlags,
        boxes_to_layout_out: &mut Vec<HoistedAbsolutelyPositionedBox>,
        boxes_to_continue_hoisting_out: &mut Vec<HoistedAbsolutelyPositionedBox>,
    ) {
        debug_assert!(style.establishes_containing_block_for_absolute_descendants(flags));

        // Hoist top layer boxes, so they do not get laid out right here.
        let (mut boxes_to_continue_hoisting, mut absolutes) = self
            .absolutes
            .drain(..)
            .partition(|hoisted_box| hoisted_box.in_top_layer());
        boxes_to_continue_hoisting_out.append(&mut boxes_to_continue_hoisting);

        if style.establishes_containing_block_for_all_descendants(flags) {
            boxes_to_layout_out.append(&mut absolutes);
            return;
        }

        // TODO: This could potentially use `extract_if` when that is stabilized.
        let (mut boxes_to_layout, mut boxes_to_continue_hoisting) = absolutes
            .drain(..)
            .partition(|hoisted_box| hoisted_box.position() != Position::Fixed);
        boxes_to_layout_out.append(&mut boxes_to_layout);
        boxes_to_continue_hoisting_out.append(&mut boxes_to_continue_hoisting);
    }

    // Lay out the hoisted boxes collected into this `PositioningContext` and add them
    // to the given `BoxFragment`.
    pub(crate) fn layout_collected_children(
        &mut self,
        layout_context: &LayoutContext,
        new_fragment: &mut BoxFragment,
    ) {
        if self.absolutes.is_empty() {
            return;
        }

        // Sometimes we create temporary PositioningContexts just to collect hoisted absolutes and
        // then these are processed later. In that case and if this fragment doesn't establish a
        // containing block for absolutes at all, we just do nothing. All hoisted fragments will
        // later be passed up to a parent PositioningContext.
        //
        // Handling this case here, when the PositioningContext is completely ineffectual other than
        // as a temporary container for hoisted boxes, means that callers can execute less conditional
        // code.
        let style = new_fragment.style().clone();
        if !style.establishes_containing_block_for_absolute_descendants(new_fragment.base.flags) {
            return;
        }

        // The children are moved out and then replaced later so that it can be borrowed mutably
        // while a reference to the fragment is passed to `layout_many`.
        let mut children = std::mem::take(&mut new_fragment.children);
        self.layout_collected_children_in(
            layout_context,
            &style,
            new_fragment.base.flags,
            &AbsoluteContainingBlock::Fragment(new_fragment),
            &mut children,
        );
        // Replace the children as they were temporarily removed to satisfy the borrow checker.
        new_fragment.children = children;
    }

    /// Added for Sanderling: like [`Self::layout_collected_children`], for an inline box that has
    /// several fragments. `rect` is its containing block, `content_box_size` the size of the
    /// fragment that these boxes are in, and both `rect` and the results are relative to the content
    /// box of that fragment.
    pub(crate) fn layout_collected_children_of_inline_box(
        &mut self,
        layout_context: &LayoutContext,
        base: &LayoutBoxBase,
        rect: PhysicalRect<Au>,
        content_box_size: PhysicalSize<Au>,
    ) -> Vec<Fragment> {
        let mut children = Vec::new();
        self.layout_collected_children_in(
            layout_context,
            &base.style,
            base.base_fragment_info.flags,
            &AbsoluteContainingBlock::InlineBox {
                rect,
                content_box_size,
                style: &base.style,
            },
            &mut children,
        );
        children
    }

    fn layout_collected_children_in(
        &mut self,
        layout_context: &LayoutContext,
        style: &ComputedValues,
        flags: FragmentFlags,
        containing_block: &AbsoluteContainingBlock,
        children: &mut Vec<Fragment>,
    ) {
        let mut fixed_position_boxes_to_hoist = Vec::new();
        let mut boxes_to_layout = Vec::new();
        self.take_boxes_for_fragment(
            style,
            flags,
            &mut boxes_to_layout,
            &mut fixed_position_boxes_to_hoist,
        );

        // Laying out a `position: absolute` child (which only establishes a containing block for
        // `position: absolute` descendants) can result in more `position: fixed` descendants
        // collecting in `self.absolutes`. We need to loop here in order to keep either laying them
        // out or putting them into `fixed_position_boxes_to_hoist`. We know there aren't any more
        // when `self.absolutes` is empty.
        while !boxes_to_layout.is_empty() {
            HoistedAbsolutelyPositionedBox::layout_many(
                layout_context,
                std::mem::take(&mut boxes_to_layout),
                children,
                &mut self.absolutes,
                containing_block,
            );

            self.take_boxes_for_fragment(
                style,
                flags,
                &mut boxes_to_layout,
                &mut fixed_position_boxes_to_hoist,
            );
        }

        // We replace here instead of simply preserving these in `take_boxes_for_fragment`
        // so that we don't have to continually re-iterate over them when laying out in the
        // loop above.
        self.absolutes = fixed_position_boxes_to_hoist;
    }

    pub(crate) fn push(&mut self, hoisted_box: HoistedAbsolutelyPositionedBox) {
        debug_assert!(hoisted_box.position().is_absolutely_positioned());
        self.absolutes.push(hoisted_box);
    }

    pub(crate) fn append(&mut self, mut other: Self) {
        if other.absolutes.is_empty() {
            return;
        }
        if self.absolutes.is_empty() {
            self.absolutes = other.absolutes;
        } else {
            self.absolutes.append(&mut other.absolutes)
        }
    }

    pub(crate) fn layout_initial_containing_block_children(
        &mut self,
        layout_context: &LayoutContext,
        initial_containing_block: &DefiniteContainingBlock,
        fragments: &mut Vec<Fragment>,
    ) {
        // Laying out a `position: absolute` child (which only establishes a containing block for
        // `position: absolute` descendants) can result in more `position: fixed` descendants
        // collecting in `self.absolutes`. We need to loop here in order to keep laying them out. We
        // know there aren't any more when `self.absolutes` is empty.
        while !self.absolutes.is_empty() {
            HoistedAbsolutelyPositionedBox::layout_many(
                layout_context,
                mem::take(&mut self.absolutes),
                fragments,
                &mut self.absolutes,
                &AbsoluteContainingBlock::InitialContainingBlock(
                    initial_containing_block
                        .size
                        .to_physical_size(initial_containing_block.style.writing_mode),
                    initial_containing_block.style,
                ),
            )
        }
    }

    /// Get the length of this [PositioningContext].
    pub(crate) fn len(&self) -> PositioningContextLength {
        PositioningContextLength(self.absolutes.len())
    }

    /// Truncate this [PositioningContext] to the given [PositioningContextLength].  This
    /// is useful for "unhoisting" boxes in this context and returning it to the state at
    /// the time that [`PositioningContext::len()`] was called.
    pub(crate) fn truncate(&mut self, length: &PositioningContextLength) {
        self.absolutes.truncate(length.0)
    }
}

/// A data structure which stores the size of a positioning context.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PositioningContextLength(usize);

impl Zero for PositioningContextLength {
    fn zero() -> Self {
        Self(0)
    }

    fn is_zero(&self) -> bool {
        self.0.is_zero()
    }
}

impl HoistedAbsolutelyPositionedBox {
    fn position(&self) -> Position {
        let position = self
            .absolutely_positioned_box
            .borrow()
            .context
            .style()
            .get_box()
            .position;
        assert!(position.is_absolutely_positioned());
        position
    }

    fn in_top_layer(&self) -> bool {
        self.absolutely_positioned_box
            .borrow()
            .context
            .style()
            .in_top_layer()
    }

    fn layout_many(
        layout_context: &LayoutContext,
        mut boxes: Vec<Self>,
        fragments: &mut Vec<Fragment>,
        for_nearest_containing_block_for_all_descendants: &mut Vec<HoistedAbsolutelyPositionedBox>,
        absolute_containing_block: &AbsoluteContainingBlock,
    ) {
        // Added for Sanderling.
        if boxes.iter().any(Self::uses_anchors) {
            return Self::layout_many_with_anchors(
                layout_context,
                boxes,
                fragments,
                for_nearest_containing_block_for_all_descendants,
                absolute_containing_block,
            );
        }

        let job_sizes = boxes.iter().map(|hoisted_box| {
            hoisted_box
                .absolutely_positioned_box
                .borrow()
                .context
                .subtree_size()
        });
        if layout_context.should_parallelize_layout(job_sizes) {
            let mut new_fragments = Vec::new();
            let mut new_hoisted_boxes = Vec::new();

            boxes
                .par_iter_mut()
                .map(|hoisted_box| {
                    let mut new_hoisted_boxes: Vec<HoistedAbsolutelyPositionedBox> = Vec::new();
                    let new_fragment = hoisted_box.layout(
                        layout_context,
                        &mut new_hoisted_boxes,
                        absolute_containing_block,
                    );
                    (new_fragment, new_hoisted_boxes)
                })
                .unzip_into_vecs(&mut new_fragments, &mut new_hoisted_boxes);

            fragments.extend(new_fragments);
            for_nearest_containing_block_for_all_descendants
                .extend(new_hoisted_boxes.into_iter().flatten());
        } else {
            fragments.extend(boxes.iter_mut().map(|hoisted_box| {
                hoisted_box.layout(
                    layout_context,
                    for_nearest_containing_block_for_all_descendants,
                    absolute_containing_block,
                )
            }))
        }
    }

    /// Added for Sanderling, see [`uses_anchors`].
    fn uses_anchors(&self) -> bool {
        uses_anchors(self.absolutely_positioned_box.borrow().context.style())
    }

    fn tag(&self) -> Option<Tag> {
        self.absolutely_positioned_box
            .borrow()
            .context
            .base
            .base_fragment_info
            .tag
    }

    /// Added for Sanderling: like [`Self::layout_many`], but one after another in the order of the
    /// tree, as boxes can be anchored to those before them. What is in the top layer comes last.
    fn layout_many_with_anchors(
        layout_context: &LayoutContext,
        mut boxes: Vec<Self>,
        fragments: &mut Vec<Fragment>,
        hoisted_absolutes_from_children: &mut Vec<HoistedAbsolutelyPositionedBox>,
        absolute_containing_block: &AbsoluteContainingBlock,
    ) {
        boxes.sort_by_cached_key(|hoisted_box| {
            hoisted_box.in_top_layer().then(|| {
                layout_context
                    .anchoring
                    .place_in_top_layer(hoisted_box.tag())
            })
        });
        let window = match absolute_containing_block {
            AbsoluteContainingBlock::InitialContainingBlock(size, _) => Some(*size),
            _ => None,
        };
        let scroller = match absolute_containing_block {
            AbsoluteContainingBlock::Fragment(fragment)
                if fragment
                    .style()
                    .establishes_scroll_container(fragment.base.flags) =>
            {
                let padding_rect = fragment
                    .padding_rect()
                    .translate(-fragment.content_rect().origin.to_vector());
                fragment.base.tag.map(|tag| Scroller {
                    tag,
                    padding_rect,
                    scrollable_rect: absolute_containing_block
                        .scrollable_rect(padding_rect, fragments),
                })
            },
            _ => None,
        };
        let mut index = AnchorIndex::new(
            &layout_context.anchoring,
            window,
            scroller,
            boxes
                .iter()
                .filter(|hoisted_box| hoisted_box.uses_anchors())
                .filter_map(Self::tag),
        );
        let mut indexed = 0;
        let mut boxes = VecDeque::from(boxes);
        while let Some(mut hoisted_box) = boxes.pop_front() {
            let hoisted_before = hoisted_absolutes_from_children.len();
            let tag = hoisted_box.tag().filter(|_| hoisted_box.uses_anchors());
            let fragment = if let Some(tag) = tag {
                for fragment in &fragments[indexed..] {
                    index.add(fragment);
                }
                indexed = fragments.len();
                hoisted_box.layout_with_anchors(
                    layout_context,
                    hoisted_absolutes_from_children,
                    absolute_containing_block,
                    fragments,
                    &index,
                    tag,
                )
            } else {
                hoisted_box.layout(
                    layout_context,
                    hoisted_absolutes_from_children,
                    absolute_containing_block,
                )
            };
            fragments.push(fragment);

            // What is fixed inside of a box comes next, as boxes after it can be anchored to that.
            if window.is_some() {
                let (at_once, later): (Vec<_>, Vec<_>) = hoisted_absolutes_from_children
                    .drain(hoisted_before..)
                    .partition(|inner| !inner.in_top_layer() && !inner.uses_anchors());
                hoisted_absolutes_from_children.extend(later);
                for inner in at_once.into_iter().rev() {
                    boxes.push_front(inner);
                }
            }
        }
    }

    /// Added for Sanderling: finds the position for a box that is anchored to others.
    fn layout_with_anchors(
        &mut self,
        layout_context: &LayoutContext,
        hoisted_absolutes_from_children: &mut Vec<HoistedAbsolutelyPositionedBox>,
        absolute_containing_block: &AbsoluteContainingBlock,
        fragments: &[Fragment],
        index: &AnchorIndex,
        tag: Tag,
    ) -> Fragment {
        let absolutely_positioned_box = self.absolutely_positioned_box.clone();
        let (base_style, state) = {
            let absolutely_positioned_box = absolutely_positioned_box.borrow();
            let context = &absolutely_positioned_box.context;
            (
                context.base.style.clone(),
                context.anchoring.borrow_mut().take(),
            )
        };
        let mut state = state.unwrap_or_default();
        let rect = absolute_containing_block.rect_for_item(&base_style);
        let place = BoxToPlace::new(
            layout_context,
            index,
            tag,
            base_style.clone(),
            OriginalContainingBlock {
                rect,
                scrollable_rect: absolute_containing_block.scrollable_rect(rect, fragments),
                limits: match absolute_containing_block {
                    AbsoluteContainingBlock::Fragment(fragment) => fragment
                        .padding_rect()
                        .translate(-fragment.content_rect().origin.to_vector()),
                    _ => rect,
                },
                writing_mode: absolute_containing_block.style().writing_mode,
            },
        );
        let (fragment, hoisted) = place.place(&mut state, |attempt| {
            absolutely_positioned_box
                .borrow_mut()
                .context
                .swap_style(attempt.style.clone());
            let mut hoisted = Vec::new();
            let fragment = self.layout_in(
                layout_context,
                &mut hoisted,
                absolute_containing_block,
                attempt.containing_block,
                Some(attempt),
            );
            (fragment, hoisted)
        });
        hoisted_absolutes_from_children.extend(hoisted);

        let context = &mut absolutely_positioned_box.borrow_mut().context;
        context.swap_style(base_style);
        *context.anchoring.borrow_mut() = Some(state);
        fragment
    }

    fn layout(
        &mut self,
        layout_context: &LayoutContext,
        hoisted_absolutes_from_children: &mut Vec<HoistedAbsolutelyPositionedBox>,
        absolute_containing_block: &AbsoluteContainingBlock,
    ) -> Fragment {
        let containing_block_rect = {
            let absolutely_positioned_box = self.absolutely_positioned_box.borrow();
            let context = &absolutely_positioned_box.context;
            *context.anchoring.borrow_mut() = None;
            absolute_containing_block.rect_for_item(context.style())
        };
        self.layout_in(
            layout_context,
            hoisted_absolutes_from_children,
            absolute_containing_block,
            containing_block_rect,
            None,
        )
    }

    /// Changed for Sanderling: `containing_block_rect` can also be only a part of the containing
    /// block, next to an anchor.
    fn layout_in(
        &mut self,
        layout_context: &LayoutContext,
        hoisted_absolutes_from_children: &mut Vec<HoistedAbsolutelyPositionedBox>,
        absolute_containing_block: &AbsoluteContainingBlock,
        containing_block_rect: PhysicalRect<Au>,
        attempt: Option<&Attempt>,
    ) -> Fragment {
        let absolutely_positioned_box = self.absolutely_positioned_box.borrow();
        let independent_formatting_context = &absolutely_positioned_box.context;

        let containing_block_style = absolute_containing_block.style();
        let containing_block = DefiniteContainingBlock {
            size: LogicalVec2::from_physical_size(
                &containing_block_rect.size,
                containing_block_style.writing_mode,
            ),
            style: &containing_block_style,
        };

        // Static position adjustment: content box -> containing block
        //
        // The static position rect is in coordinates relative to the content box of the box that
        // establishes its containing block. Convert it into the writing mode of the containing
        // block and then offset it by the containing block start. The containing block of grid
        // containers is the box's grid area. For all other containers, the containing block is just
        // the padding box of the box that established it.
        let containing_block_writing_mode = containing_block_style.writing_mode;
        let containing_block_size = LogicalVec2::from_physical_size(
            &absolute_containing_block.content_box_size(),
            containing_block_writing_mode,
        );
        // https://drafts.csswg.org/css-position-4/#top-styling
        // > Unless overridden by another specification, its static position for left, right, and top is zero.
        let static_position_rect = if self.in_top_layer() {
            StaticPositionRect::default()
        } else {
            self.static_position_rect()
                .in_writing_mode(containing_block_size, containing_block_writing_mode)
        };
        let logical_containing_block_rect = LogicalRect::from_physical(
            containing_block_rect,
            containing_block_writing_mode,
            containing_block_size,
        );
        let mut fully_adjusted_static_position_rect = static_position_rect.rect;
        fully_adjusted_static_position_rect.start_corner -=
            logical_containing_block_rect.start_corner;

        let containing_block_origin = containing_block_rect.origin.to_vector();
        let (box_fragment, content_rect, mut positioning_context) = independent_formatting_context
            .layout_as_absolute(
                layout_context,
                &fully_adjusted_static_position_rect,
                &containing_block,
                containing_block_origin,
                self.resolved_alignment,
                self.original_parent_writing_mode,
                attempt,
            );

        // An absolutely-positioned box can be a layout root if it does not hoist any
        // fixed positioned boxes out of it. This condition ensures isolation from parent
        // layout meaning that laying out the absolutely positioned box again, will not
        // affect ancestor layout.
        //
        // Sanderling: one that is anchored to something needs to have that at hand.
        let is_layout_root = positioning_context.is_empty() && attempt.is_none();

        // Any hoisted boxes that remain in this positioning context are going to be hoisted
        // up above this absolutely positioned box. These will necessarily be fixed position
        // elements, because absolutely positioned elements form containing blocks for all
        // other elements. If any of them have a static start position though, we need to
        // adjust it to account for the start corner of this absolute.
        let mut adjusted_content_rect = content_rect;
        adjusted_content_rect.start_corner += logical_containing_block_rect.start_corner;
        positioning_context.adjust_static_position_of_hoisted_fragments(
            &adjusted_content_rect,
            containing_block.style.writing_mode,
            PositioningContextLength::zero(),
        );
        hoisted_absolutes_from_children.extend(positioning_context.absolutes);

        let fragment = Fragment::Box(box_fragment);
        self.fragment.borrow_mut().fragment = Some(fragment.clone());

        let fragment = match is_layout_root {
            false => fragment,
            true => Fragment::LayoutRoot(LayoutRootFragment {
                fragment: self.fragment.clone(),
            }),
        };

        independent_formatting_context
            .base
            .set_fragment(fragment.clone());

        *independent_formatting_context
            .layout_root_layout_inputs
            .borrow_mut() = is_layout_root.then(|| {
            Box::new(LayoutRootInputs::AbsPos(LayoutRootLayoutInputs {
                fully_adjusted_static_position_rect,
                resolved_alignment: self.resolved_alignment,
                containing_block_size: containing_block.size,
                containing_block_style: containing_block.style.clone(),
                containing_block_origin,
                original_parent_writing_mode: self.original_parent_writing_mode,
                style: independent_formatting_context.style().clone(),
            }))
        });

        fragment
    }

    fn static_position_rect(&self) -> StaticPositionRect {
        self.adjusted_static_position_rect
            .unwrap_or_else(|| self.fragment.borrow().original_static_position_rect)
    }

    fn adjust_static_position_rect(
        &mut self,
        child_rect: &LogicalRect<Au>,
        parent_writing_mode: WritingMode,
    ) {
        self.adjusted_static_position_rect = Some(
            self.static_position_rect()
                .relative_to_parent(child_rect, parent_writing_mode),
        );
    }
}

impl IndependentFormattingContext {
    pub(crate) fn layout_as_absolute(
        &self,
        layout_context: &LayoutContext,
        static_position_rect: &LogicalRect<Au>,
        containing_block: &DefiniteContainingBlock,
        containing_block_origin: PhysicalVec<Au>,
        resolved_alignment: LogicalVec2<AlignFlags>,
        original_parent_writing_mode: WritingMode,
        attempt: Option<&Attempt>,
    ) -> (Arc<BoxFragment>, LogicalRect<Au>, PositioningContext) {
        let cbis = containing_block.size.inline;
        let cbbs = containing_block.size.block;
        let containing_block_writing_mode = containing_block.style.writing_mode;
        let style = self.style().clone();
        let layout_style = self.layout_style();
        let ContentBoxSizesAndPBM {
            mut content_box_sizes,
            pbm,
            ..
        } = layout_style.content_box_sizes_and_padding_border_margin(&containing_block.into());
        let is_table = layout_style.is_table();
        let is_table_or_replaced = is_table || self.is_replaced();
        // Sanderling: the parent can have other axes than the containing block.
        let parent_axes_are_parallel =
            original_parent_writing_mode.is_vertical() == containing_block_writing_mode.is_vertical();
        self.base
            .is_container_turned
            .store(!parent_axes_are_parallel, Ordering::Relaxed);
        let preferred_aspect_ratio = self.preferred_aspect_ratio(&pbm.padding_border_sums);

        let box_offset = style.box_offsets(containing_block.style.writing_mode);
        let box_size = style.box_size(containing_block_writing_mode);
        reach_next_box(
            &mut content_box_sizes.inline,
            &box_size.inline,
            &box_offset.inline_start,
            cbis,
        );
        reach_next_box(
            &mut content_box_sizes.block,
            &box_size.block,
            &box_offset.block_start,
            cbbs,
        );

        // Sanderling: what is known about the anchor, in both axes.
        let anchoring = attempt.map(|attempt| {
            let size = containing_block.size;
            let to_logical = |rect: PhysicalRect<Au>| {
                LogicalRect::from_physical(
                    rect.translate(-containing_block_origin),
                    containing_block_writing_mode,
                    size,
                )
            };
            let limits = to_logical(attempt.limits);
            let center = to_logical(PhysicalRect::new(
                PhysicalPoint::new(
                    attempt.center[0].unwrap_or_default(),
                    attempt.center[1].unwrap_or_default(),
                ),
                PhysicalSize::zero(),
            ));
            let has_center = match containing_block_writing_mode.is_horizontal() {
                true => [attempt.center[0].is_some(), attempt.center[1].is_some()],
                false => [attempt.center[1].is_some(), attempt.center[0].is_some()],
            };
            LogicalVec2 {
                inline: AxisAnchoring {
                    limits: limits.get_axis(LogicalAxis::Inline),
                    center: has_center[0].then_some(center.start_corner.inline),
                },
                block: AxisAnchoring {
                    limits: limits.get_axis(LogicalAxis::Block),
                    center: has_center[1].then_some(center.start_corner.block),
                },
            }
        });

        // When the "static-position rect" doesn't come into play, we do not do any alignment
        // in the inline axis.
        // Sanderling: the parent that the static position comes from can have other axes, which also
        // can start at other sides.
        let (static_alignment, static_axes) = match parent_axes_are_parallel {
            true => (
                resolved_alignment,
                LogicalVec2 {
                    inline: LogicalAxis::Inline,
                    block: LogicalAxis::Block,
                },
            ),
            false => (
                LogicalVec2 {
                    inline: resolved_alignment.block,
                    block: resolved_alignment.inline,
                },
                LogicalVec2 {
                    inline: LogicalAxis::Block,
                    block: LogicalAxis::Inline,
                },
            ),
        };
        let flip_anchor = |axis| {
            !starts_at_same_side(
                original_parent_writing_mode,
                containing_block_writing_mode,
                axis,
            )
        };
        let inline_box_offsets = box_offset.inline_sides().percentages_relative_to(cbis);
        let inline_alignment = match inline_box_offsets.either_specified() {
            true => style.get_justify_self().0,
            false => static_alignment.inline,
        };

        let inline_axis_solver = AbsoluteAxisSolver {
            axis: LogicalAxis::Inline,
            containing_size: cbis,
            padding_border_sum: pbm.padding_border_sums.inline,
            computed_margin_start: pbm.margin.inline_start,
            computed_margin_end: pbm.margin.inline_end,
            computed_sizes: content_box_sizes.inline,
            avoid_negative_margin_start: true,
            box_offsets: inline_box_offsets,
            static_position_rect_axis: static_position_rect.get_axis(LogicalAxis::Inline),
            alignment: inline_alignment,
            static_axis: static_axes.inline,
            flip_anchor: flip_anchor(LogicalAxis::Inline),
            is_table_or_replaced,
            anchoring: anchoring.as_ref().map(|anchoring| anchoring.inline),
        };

        // When the "static-position rect" doesn't come into play, we re-resolve "align-self"
        // against this containing block.
        let block_box_offsets = box_offset.block_sides().percentages_relative_to(cbbs);
        let block_alignment = match block_box_offsets.either_specified() {
            true => style.get_align_self().0,
            false => static_alignment.block,
        };
        let block_axis_solver = AbsoluteAxisSolver {
            axis: LogicalAxis::Block,
            containing_size: cbbs,
            padding_border_sum: pbm.padding_border_sums.block,
            computed_margin_start: pbm.margin.block_start,
            computed_margin_end: pbm.margin.block_end,
            computed_sizes: content_box_sizes.block,
            avoid_negative_margin_start: false,
            box_offsets: block_box_offsets,
            static_position_rect_axis: static_position_rect.get_axis(LogicalAxis::Block),
            alignment: block_alignment,
            static_axis: static_axes.block,
            flip_anchor: flip_anchor(LogicalAxis::Block),
            is_table_or_replaced,
            anchoring: anchoring.as_ref().map(|anchoring| anchoring.block),
        };

        // The block size can depend on layout results, so we only solve it tentatively,
        // we may have to resolve it properly later on.
        //
        // Sanderling: with a preferred aspect ratio, a size that is only automatic follows from the
        // other one instead of stretching. If both are, the block size does.
        let mut inline_automatic_size = inline_axis_solver.automatic_size();
        let mut block_automatic_size = block_axis_solver.automatic_size();
        if preferred_aspect_ratio.is_some() {
            let may_follow = |solver: &AbsoluteAxisSolver, size: Size<Au>| {
                solver.computed_sizes.preferred.is_initial() &&
                    size == Size::Stretch &&
                    solver.alignment.value() != AlignFlags::STRETCH
            };
            let is_automatic = |solver: &AbsoluteAxisSolver, size: Size<Au>| {
                solver.computed_sizes.preferred.is_initial() && size != Size::Stretch
            };
            if may_follow(&block_axis_solver, block_automatic_size) {
                if !is_automatic(&inline_axis_solver, inline_automatic_size) {
                    block_automatic_size = Size::FitContent;
                }
            } else if may_follow(&inline_axis_solver, inline_automatic_size) &&
                !is_automatic(&block_axis_solver, block_automatic_size)
            {
                inline_automatic_size = Size::FitContent;
            }
        }
        let block_stretch_size = Some(block_axis_solver.stretch_size());
        let mut inline_stretch_size = Some(inline_axis_solver.stretch_size());
        let tentative_block_content_size =
            self.tentative_block_content_size(preferred_aspect_ratio, inline_stretch_size);
        let mut tentative_block_size =
            if let Some(block_content_size) = tentative_block_content_size {
                SizeConstraint::Definite(block_axis_solver.computed_sizes.resolve(
                    LogicalAxis::Block,
                    block_automatic_size,
                    Au::zero,
                    block_stretch_size,
                    || block_content_size,
                    is_table,
                    || None, /* ratio_dependent_block_size */
                ))
            } else {
                block_axis_solver.computed_sizes.resolve_extrinsic(
                    block_automatic_size,
                    Au::zero(),
                    block_stretch_size,
                )
            };

        if inline_automatic_size == Size::Stretch &&
            inline_axis_solver.computed_sizes.preferred.is_initial() &&
            let Some(transferred) =
                TransferredInlineSize::new(preferred_aspect_ratio, tentative_block_size) &&
            !transferred.is_definite()
        {
            inline_stretch_size = inline_stretch_size.map(|size| transferred.apply(size));
        }

        // The inline axis can be fully resolved, computing intrinsic sizes using the
        // extrinsic block size.
        let get_inline_content_size = || {
            let constraint_space =
                ConstraintSpace::new(tentative_block_size, &style, preferred_aspect_ratio)
                    .with_available_block_size(block_stretch_size.into());
            self.inline_content_sizes(layout_context, &constraint_space)
                .sizes
        };
        let inline_size = inline_axis_solver.computed_sizes.resolve(
            LogicalAxis::Inline,
            inline_automatic_size,
            Au::zero,
            inline_stretch_size,
            get_inline_content_size,
            is_table,
            || None, /* ratio_dependent_block_size */
        );

        // Sanderling: the contents can resolve block percentages against a block size that follows
        // from the inline size.
        let ratio_dependent_block_size =
            compute_ratio_dependent_block_size(preferred_aspect_ratio, inline_size);
        if ratio_dependent_block_size.is_some() && !tentative_block_size.is_definite() {
            tentative_block_size =
                SizeConstraint::Definite(block_axis_solver.computed_sizes.resolve(
                    LogicalAxis::Block,
                    block_automatic_size,
                    Au::zero,
                    block_stretch_size,
                    ContentSizes::default,
                    is_table,
                    || ratio_dependent_block_size,
                ));
        }

        let containing_block_for_children = ContainingBlock {
            size: ContainingBlockSize::new(inline_size, tentative_block_size),
            style: &style,
        };
        // TODO: https://drafts.csswg.org/css-writing-modes/#orthogonal-flows

        let mut positioning_context = PositioningContext::default();
        let lazy_block_size = LazySize::new(
            &block_axis_solver.computed_sizes,
            LogicalAxis::Block,
            block_automatic_size,
            Au::zero,
            block_stretch_size,
            is_table,
            ratio_dependent_block_size,
        );

        let mut containing_block = ContainingBlock::from(containing_block);
        // Sanderling: lines that are perpendicular to the container are as long as the space between
        // the offsets.
        if self.is_orthogonal_to_parent() {
            let edges = pbm.padding_border_sums.block +
                pbm.margin.map(|margin| margin.auto_is(Au::zero)).block_sum();
            containing_block.size.maybe_quirky_block_size =
                SizeConstraint::Definite(block_axis_solver.stretch_size() + edges);
        }
        let containing_block = &containing_block;
        let (layout, is_cached) = self.layout_and_is_cached(
            layout_context,
            &mut positioning_context,
            &containing_block_for_children,
            containing_block,
            preferred_aspect_ratio,
            &lazy_block_size,
        );
        let IndependentFormattingContextLayoutResult {
            content_inline_size_for_table,
            content_block_size,
            fragments,
            specific_layout_info,
            ..
        } = layout;

        let content_size = LogicalVec2 {
            // Tables can become narrower than predicted due to collapsed columns.
            inline: content_inline_size_for_table.unwrap_or(inline_size),

            // Now we can properly solve the block size.
            block: lazy_block_size.resolve(|| content_block_size),
        };

        let inline_margins = inline_axis_solver.solve_margins(content_size.inline);
        let block_margins = block_axis_solver.solve_margins(content_size.block);
        let margin = LogicalSides {
            inline_start: inline_margins.start,
            inline_end: inline_margins.end,
            block_start: block_margins.start,
            block_end: block_margins.end,
        };

        let pb = pbm.padding + pbm.border;
        let margin_rect_size = content_size + pbm.padding_border_sums + margin.sum();
        let inline_origin = inline_axis_solver.origin_for_margin_box(
            margin_rect_size.inline,
            style.writing_mode,
            original_parent_writing_mode,
            containing_block_writing_mode,
        );
        let block_origin = block_axis_solver.origin_for_margin_box(
            margin_rect_size.block,
            style.writing_mode,
            original_parent_writing_mode,
            containing_block_writing_mode,
        );
        let content_rect = LogicalRect {
            start_corner: LogicalVec2 {
                inline: inline_origin + margin.inline_start + pb.inline_start,
                block: block_origin + margin.block_start + pb.block_start,
            },
            size: content_size,
        };

        let physical_adjusted_content_rect = content_rect
            .as_physical(
                containing_block_writing_mode,
                LogicalVec2 {
                    inline: cbis,
                    block: cbbs,
                },
            )
            .translate(containing_block_origin);

        let mut base_fragment_info = self.base_fragment_info();
        if let Some(attempt) = attempt {
            let fits = inline_axis_solver.fits(inline_origin, margin_rect_size.inline) &&
                block_axis_solver.fits(block_origin, margin_rect_size.block);
            attempt.fits.set(fits);
            base_fragment_info.flags.set(
                FragmentFlags::HIDDEN_FOR_ANCHORS,
                attempt.is_hidden || (attempt.is_hidden_without_space && !fits),
            );
        }

        if is_cached &&
            attempt.is_none() &&
            let Some(old_fragment) = self.base.fragments().first() &&
            let Some(old_box_fragment) = old_fragment
                .retrieve_box_fragment()
                .map(|fragment| fragment.clone()) &&
            physical_adjusted_content_rect == old_box_fragment.content_rect()
        {
            // Drain the nested absolutes for which we are a containing block.
            // However, we are reusing the fragment, so no need to lay them out again.
            positioning_context.forget_unhoisted_boxes(&old_box_fragment);
            return (old_box_fragment, content_rect, positioning_context);
        }

        let mut new_box_fragment = BoxFragment::new(
            base_fragment_info,
            style,
            fragments,
            physical_adjusted_content_rect,
            PhysicalBoxSides::from_pbm(&pbm, margin, containing_block_writing_mode),
            specific_layout_info,
        );

        // This is an absolutely positioned element, which means it also establishes a
        // containing block for absolutes. We lay out any absolutely positioned children
        // here and pass the rest to `hoisted_absolutes_from_children.`
        positioning_context.layout_collected_children(layout_context, &mut new_box_fragment);
        (new_box_fragment.into_arc(), content_rect, positioning_context)
    }
}

/// Sanderling: for a box with, say, `left: 33.3333%; width: 33.3333%`. Both are cut to 1/60 of a pixel,
/// so together they can be 1/60 less than the `left: 66.6666%` of the next box, which it is meant to
/// touch. On an enlarged display, that can become a gap of a whole pixel. So the size grows by what
/// was cut off too much.
fn reach_next_box(
    sizes: &mut Sizes,
    size: &Size<LengthPercentage>,
    start: &LengthPercentageOrAuto<'_>,
    containing_size: Au,
) {
    if let Size::Numeric(used) = &mut sizes.preferred &&
        let Size::Numeric(size) = size &&
        let Some(size) = size.to_percentage() &&
        let Some(start) = start.non_auto().and_then(|start| start.to_percentage())
    {
        let part =
            |percentage: f32| Au::from_f32_px_trunc(containing_size.to_f32_px() * percentage);
        let missing = part(start.0 + size.0) - part(start.0) - part(size.0);
        *used += missing.clamp(Au::zero(), Au(1));
    }
}

#[derive(Clone, Copy, Debug)]
struct RectAxis {
    origin: Au,
    length: Au,
}

impl LogicalRect<Au> {
    fn get_axis(&self, axis: LogicalAxis) -> RectAxis {
        match axis {
            LogicalAxis::Block => RectAxis {
                origin: self.start_corner.block,
                length: self.size.block,
            },
            LogicalAxis::Inline => RectAxis {
                origin: self.start_corner.inline,
                length: self.size.inline,
            },
        }
    }
}

struct AbsoluteAxisSolver {
    axis: LogicalAxis,
    containing_size: Au,
    padding_border_sum: Au,
    computed_margin_start: AuOrAuto,
    computed_margin_end: AuOrAuto,
    computed_sizes: Sizes,
    avoid_negative_margin_start: bool,
    box_offsets: LogicalSides1D<AuOrAuto>,
    static_position_rect_axis: RectAxis,
    alignment: AlignFlags,
    /// Sanderling: the axis of the original parent that is parallel to this one.
    static_axis: LogicalAxis,
    flip_anchor: bool,
    is_table_or_replaced: bool,
    anchoring: Option<AxisAnchoring>,
}

/// Added for Sanderling: what matters for one axis of a box that has an anchor. This is relative to
/// the start of its containing block.
#[derive(Clone, Copy)]
struct AxisAnchoring {
    /// See [`Attempt::limits`].
    limits: RectAxis,
    /// The centre of the anchor, for `anchor-center`.
    center: Option<Au>,
}

impl AbsoluteAxisSolver {
    /// Returns the amount that we need to subtract from the containing block size in order to
    /// obtain the inset-modified containing block that we will use for sizing purposes.
    /// (Note that for alignment purposes, we may re-resolve auto insets to a different value.)
    /// <https://drafts.csswg.org/css-position/#resolving-insets>
    fn inset_sum(&self) -> Au {
        match (
            self.box_offsets.start.non_auto(),
            self.box_offsets.end.non_auto(),
        ) {
            (None, None) => {
                if self.flip_anchor {
                    self.containing_size -
                        self.static_position_rect_axis.origin -
                        self.static_position_rect_axis.length
                } else {
                    self.static_position_rect_axis.origin
                }
            },
            (Some(start), None) => start,
            (None, Some(end)) => end,
            (Some(start), Some(end)) => start + end,
        }
    }

    /// Added for Sanderling: whether a margin box is in its inset-modified containing block.
    fn fits(&self, origin: Au, size: Au) -> bool {
        // Lengths were rounded on the way to here.
        const TOLERANCE: Au = Au(2);
        let (start, end) = (
            self.box_offsets.start.non_auto(),
            self.box_offsets.end.non_auto(),
        );
        let start = match (start, end) {
            (None, None) if !self.flip_anchor => self.static_position_rect_axis.origin,
            (start, _) => start.unwrap_or_default(),
        };
        origin >= start - TOLERANCE &&
            origin + size <= self.containing_size - end.unwrap_or_default() + TOLERANCE
    }

    /// Returns the size of the inset-modified containing block.
    /// <https://drafts.csswg.org/css-position-3/#inset-modified-containing-block>
    #[inline]
    fn available_space(&self) -> Au {
        Au::zero().max(self.containing_size - self.inset_sum())
    }

    #[inline]
    fn automatic_size(&self) -> Size<Au> {
        match self.alignment.value() {
            _ if self.box_offsets.either_auto() => Size::FitContent,
            AlignFlags::NORMAL | AlignFlags::AUTO if !self.is_table_or_replaced => Size::Stretch,
            AlignFlags::STRETCH => Size::Stretch,
            _ => Size::FitContent,
        }
    }

    #[inline]
    fn stretch_size(&self) -> Au {
        Au::zero().max(
            self.available_space() -
                self.padding_border_sum -
                self.computed_margin_start.auto_is(Au::zero) -
                self.computed_margin_end.auto_is(Au::zero),
        )
    }

    fn solve_margins(&self, size: Au) -> LogicalSides1D<Au> {
        if self.box_offsets.either_auto() {
            LogicalSides1D::new(
                self.computed_margin_start.auto_is(Au::zero),
                self.computed_margin_end.auto_is(Au::zero),
            )
        } else {
            let free_space = self.available_space() - self.padding_border_sum - size;
            match (self.computed_margin_start, self.computed_margin_end) {
                (AuOrAuto::Auto, AuOrAuto::Auto) => {
                    if self.avoid_negative_margin_start && free_space < Au::zero() {
                        LogicalSides1D::new(Au::zero(), free_space)
                    } else {
                        let margin_start = free_space / 2;
                        LogicalSides1D::new(margin_start, free_space - margin_start)
                    }
                },
                (AuOrAuto::Auto, AuOrAuto::LengthPercentage(end)) => {
                    LogicalSides1D::new(free_space - end, end)
                },
                (AuOrAuto::LengthPercentage(start), AuOrAuto::Auto) => {
                    LogicalSides1D::new(start, free_space - start)
                },
                (AuOrAuto::LengthPercentage(start), AuOrAuto::LengthPercentage(end)) => {
                    LogicalSides1D::new(start, end)
                },
            }
        }
    }

    fn origin_for_margin_box(
        &self,
        size: Au,
        self_writing_mode: WritingMode,
        original_parent_writing_mode: WritingMode,
        containing_block_writing_mode: WritingMode,
    ) -> Au {
        let (alignment_container, alignment_container_writing_mode, axis, flip_anchor, offsets) =
            match (
                self.box_offsets.start.non_auto(),
                self.box_offsets.end.non_auto(),
            ) {
                (None, None) => (
                    self.static_position_rect_axis,
                    original_parent_writing_mode,
                    self.static_axis,
                    self.flip_anchor,
                    None,
                ),
                (Some(start), Some(end)) => {
                    let alignment_container = RectAxis {
                        origin: start,
                        length: self.available_space(),
                    };
                    (
                        alignment_container,
                        containing_block_writing_mode,
                        self.axis,
                        false,
                        Some(LogicalSides1D { start, end }),
                    )
                },
                // If a single offset is auto, for alignment purposes it resolves to the amount
                // that makes the inset-modified containing block be exactly as big as the abspos.
                // Therefore the free space is zero and the alignment value is irrelevant.
                (Some(start), None) => return start,
                (None, Some(end)) => {
                    return self.containing_size - size - end;
                },
            };

        let self_value_matches_container =
            || starts_at_same_side(self_writing_mode, alignment_container_writing_mode, axis);

        // Here we resolve the alignment to either start, center, or end.
        // Note we need to handle both self-alignment values (when some inset isn't auto)
        // and distributed alignment values (when both insets are auto).
        // The latter are treated as their fallback alignment.
        let alignment = match self.alignment.value() {
            // https://drafts.csswg.org/css-align/#valdef-self-position-center
            // https://drafts.csswg.org/css-align/#valdef-align-content-space-around
            // https://drafts.csswg.org/css-align/#valdef-align-content-space-evenly
            AlignFlags::CENTER |
            AlignFlags::SPACE_AROUND |
            AlignFlags::SPACE_EVENLY |
            AlignFlags::ANCHOR_CENTER => AlignFlags::CENTER,
            // https://drafts.csswg.org/css-align/#valdef-self-position-self-start
            AlignFlags::SELF_START if self_value_matches_container() => AlignFlags::START,
            AlignFlags::SELF_START => AlignFlags::END,
            // https://drafts.csswg.org/css-align/#valdef-self-position-self-end
            AlignFlags::SELF_END if self_value_matches_container() => AlignFlags::END,
            AlignFlags::SELF_END => AlignFlags::START,
            // - Horizontal writing mode (block axis vertical): the keywords are
            //   perpendicular to the axis, so they behave as `start`.
            // - Vertical writing mode (block axis horizontal): align to the
            //   physical edge. `left` is the block-start edge in `vertical-lr`
            //   and the block-end edge in `vertical-rl`; `right` is the reverse.
            // https://drafts.csswg.org/css-align/#valdef-justify-content-left
            AlignFlags::LEFT if axis == LogicalAxis::Block => {
                if alignment_container_writing_mode.is_horizontal() ||
                    alignment_container_writing_mode.block_start_physical_side() ==
                        PhysicalSide::Left
                {
                    AlignFlags::START
                } else {
                    AlignFlags::END
                }
            },
            // https://drafts.csswg.org/css-align/#valdef-justify-content-right
            AlignFlags::RIGHT if axis == LogicalAxis::Block => {
                if alignment_container_writing_mode.is_horizontal() ||
                    alignment_container_writing_mode.block_start_physical_side() ==
                        PhysicalSide::Right
                {
                    AlignFlags::START
                } else {
                    AlignFlags::END
                }
            },
            // On the inline axis these keywords are line-left / line-right.
            AlignFlags::LEFT if alignment_container_writing_mode.line_left_is_inline_start() => {
                AlignFlags::START
            },
            AlignFlags::LEFT => AlignFlags::END,
            AlignFlags::RIGHT if alignment_container_writing_mode.line_left_is_inline_start() => {
                AlignFlags::END
            },
            AlignFlags::RIGHT => AlignFlags::START,
            // https://drafts.csswg.org/css-align/#valdef-self-position-end
            // https://drafts.csswg.org/css-align/#valdef-self-position-flex-end
            // https://drafts.csswg.org/css-align/#valdef-justify-self-last-baseline
            AlignFlags::END | AlignFlags::FLEX_END | AlignFlags::LAST_BASELINE => AlignFlags::END,
            // https://drafts.csswg.org/css-align/#valdef-self-position-start
            // https://drafts.csswg.org/css-align/#valdef-self-position-flex-start
            // https://drafts.csswg.org/css-align/#valdef-justify-self-first-baseline
            _ => AlignFlags::START,
        };

        let alignment = match alignment {
            AlignFlags::START if flip_anchor => AlignFlags::END,
            AlignFlags::END if flip_anchor => AlignFlags::START,
            alignment => alignment,
        };

        let free_space = alignment_container.length - size;
        let flags = self.alignment.flags();
        let alignment = if flags == AlignFlags::SAFE && free_space < Au::zero() {
            AlignFlags::START
        } else {
            alignment
        };

        let anchor_center = self.anchoring.and_then(|anchoring| anchoring.center);
        let origin = match alignment {
            AlignFlags::START => alignment_container.origin,
            AlignFlags::CENTER if let Some(center) = anchor_center => {
                let origin = center - size / 2;
                if free_space >= Au::zero() && flags != AlignFlags::UNSAFE {
                    let start = alignment_container.origin;
                    return origin.clamp(start, start + free_space);
                }
                origin
            },
            AlignFlags::CENTER => alignment_container.origin + free_space / 2,
            AlignFlags::END => alignment_container.origin + free_space,
            _ => unreachable!(),
        };
        if matches!(flags, AlignFlags::SAFE | AlignFlags::UNSAFE) ||
            matches!(
                self.alignment,
                AlignFlags::NORMAL | AlignFlags::AUTO | AlignFlags::STRETCH
            )
        {
            return origin;
        }
        let Some(offsets) = offsets else {
            return origin;
        };

        // Handle default overflow alignment.
        // https://drafts.csswg.org/css-align/#auto-safety-position
        let limits = self.anchoring.map_or(
            RectAxis {
                origin: Au::zero(),
                length: self.containing_size,
            },
            |anchoring| anchoring.limits,
        );
        let min = limits.origin.min(offsets.start);
        let max = (limits.origin + limits.length).max(self.containing_size - offsets.end) - size;
        origin.clamp_between_extremums(min, Some(max))
    }
}

/// <https://drafts.csswg.org/css2/visuren.html#relative-positioning>
pub(crate) fn relative_adjustement(
    style: &ComputedValues,
    containing_block: &ContainingBlock,
) -> LogicalVec2<Au> {
    // It's not completely clear what to do with indefinite percentages
    // (https://github.com/w3c/csswg-drafts/issues/9353), so we match
    // other browsers and treat them as 'auto' offsets.
    let cbis = containing_block.inline_size();
    let cbbs = containing_block.block_size();
    let box_offsets = style
        .box_offsets(containing_block.style.writing_mode)
        .map_inline_and_block_axes(
            |value| value.map(|value| value.to_used_value(cbis)),
            |value| match cbbs {
                Some(cbbs) => value.map(|value| value.to_used_value(cbbs)),
                None => match value.non_auto().and_then(|value| value.to_length()) {
                    Some(value) => AuOrAuto::LengthPercentage(value.into()),
                    None => AuOrAuto::Auto,
                },
            },
        );
    fn adjust(start: AuOrAuto, end: AuOrAuto) -> Au {
        match (start, end) {
            (AuOrAuto::Auto, AuOrAuto::Auto) => Au::zero(),
            (AuOrAuto::Auto, AuOrAuto::LengthPercentage(end)) => -end,
            (AuOrAuto::LengthPercentage(start), _) => start,
        }
    }
    LogicalVec2 {
        inline: adjust(box_offsets.inline_start, box_offsets.inline_end),
        block: adjust(box_offsets.block_start, box_offsets.block_end),
    }
}

/// These are the recorded layout inputs that were used when laying out an
/// absolutely-positioned element. They can be re-used when the absolutely-positioned
/// element is a viable layout root (no escaping fixed position elements, currently). The
/// information here is enough to re-run layout for an absolute.
#[derive(MallocSizeOf)]
pub(crate) struct LayoutRootLayoutInputs {
    /// The fully adjusted static position rectangle used to lay out the absolute. This is
    /// adjusted by the containing blocks of all of the boxes that come between an
    /// absolute's tree position and its layout containing block.
    fully_adjusted_static_position_rect: LogicalRect<Au>,
    /// The resolved alignment to use when laying out the absolute. This comes from the
    /// original box.
    resolved_alignment: LogicalVec2<AlignFlags>,
    /// This is the containing block size of the absolute's containing block. This is
    /// stored here because it's easier to access than the parent box.
    containing_block_size: LogicalVec2<Au>,
    /// This is the containing block origin of the absolute's containing block (relative
    /// to the containing block element's content box). This is stored here because it's
    /// easier to access than the parent box.
    containing_block_origin: PhysicalVec<Au>,
    /// This is the style of the containing block. This is stored here because it's easier
    /// to access than the parent box.
    #[conditional_malloc_size_of]
    containing_block_style: ServoArc<ComputedValues>,
    /// This is the writing mode of the absolute's tree parent.
    original_parent_writing_mode: WritingMode,
    /// Sanderling: the style of the absolute itself, when all of the above was found.
    #[conditional_malloc_size_of]
    style: ServoArc<ComputedValues>,
}

impl std::fmt::Debug for LayoutRootLayoutInputs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LayoutRootLayoutInputs")
            .field("containing_block_size", &self.containing_block_size)
            .finish()
    }
}

impl LayoutRootLayoutInputs {
    /// Re-run layout for the given inputs. This is used to run layout again at layout
    /// roots.
    pub(crate) fn layout(
        &self,
        layout_context: &LayoutContext,
        context: &IndependentFormattingContext,
        shared_fragment: &ArcRefCell<HoistedSharedFragment>,
    ) -> Result<(), ()> {
        let style = context.style();
        if style.in_top_layer() || !style.get_box().position.is_absolutely_positioned() {
            return Err(());
        }
        // Sanderling: a flexbox or a grid has worked out the alignment and the cells from these.
        let old_position = self.style.get_position();
        let new_position = style.get_position();
        if old_position.align_self != new_position.align_self ||
            old_position.justify_self != new_position.justify_self ||
            old_position.grid_row_start != new_position.grid_row_start ||
            old_position.grid_row_end != new_position.grid_row_end ||
            old_position.grid_column_start != new_position.grid_column_start ||
            old_position.grid_column_end != new_position.grid_column_end
        {
            return Err(());
        }
        let containing_block = DefiniteContainingBlock {
            size: self.containing_block_size,
            style: &self.containing_block_style,
        };
        let (box_fragment, _, positioning_context) = context.layout_as_absolute(
            layout_context,
            &self.fully_adjusted_static_position_rect,
            &containing_block,
            self.containing_block_origin,
            self.resolved_alignment,
            self.original_parent_writing_mode,
            None,
        );

        if !positioning_context.is_empty() {
            return Err(());
        }

        let mut shared = shared_fragment.borrow_mut();
        if let Some(Fragment::Box(old_box)) = shared.fragment.as_ref() {
            box_fragment.set_parent(old_box.parent());
        }
        shared.fragment = Some(Fragment::Box(box_fragment));
        Ok(())
    }
}

enum AbsoluteContainingBlock<'a> {
    Fragment(&'a BoxFragment),
    InitialContainingBlock(PhysicalSize<Au>, &'a ServoArc<ComputedValues>),
    /// Sanderling: see [`PositioningContext::layout_collected_children_of_inline_box`].
    InlineBox {
        rect: PhysicalRect<Au>,
        content_box_size: PhysicalSize<Au>,
        style: &'a ServoArc<ComputedValues>,
    },
}

impl<'a> AbsoluteContainingBlock<'a> {
    fn rect_for_item(&self, item_style: &ComputedValues) -> PhysicalRect<Au> {
        match self {
            AbsoluteContainingBlock::Fragment(box_fragment) => {
                box_fragment.containing_block_rect_for_absolute(item_style)
            },
            AbsoluteContainingBlock::InitialContainingBlock(size, _) => {
                PhysicalRect::new(PhysicalPoint::zero(), *size)
            },
            AbsoluteContainingBlock::InlineBox { rect, .. } => *rect,
        }
    }

    /// Added for Sanderling, see [`OriginalContainingBlock::scrollable_rect`]. `fragments` is what is
    /// in the containing block already.
    fn scrollable_rect(&self, rect: PhysicalRect<Au>, fragments: &[Fragment]) -> PhysicalRect<Au> {
        // Only what is in the flow counts, and where it is without relative positioning.
        let in_flow = |containing_block: Option<&ContainingBlock>| {
            fragments
                .iter()
                .filter_map(|fragment| {
                    let Some(fragment) = fragment.retrieve_box_fragment() else {
                        return Some(fragment.base()?.rect());
                    };
                    let style = fragment.style();
                    let rect = fragment.margin_rect();
                    match (style.get_box().position, containing_block) {
                        (Position::Absolute | Position::Fixed, _) => None,
                        (Position::Relative, Some(containing_block)) => {
                            let shift = relative_adjustement(&style, containing_block)
                                .to_physical_offset(containing_block.style.writing_mode);
                            Some(rect.translate(-shift))
                        },
                        _ => Some(rect),
                    }
                })
                .reduce(|all, rect| all.union(&rect))
        };
        match self {
            AbsoluteContainingBlock::Fragment(fragment) => {
                let style = fragment.style();
                // In a grid, it can also be only some of its cells.
                if !style.establishes_scroll_container(fragment.base.flags) ||
                    rect.size != fragment.padding_rect().size
                {
                    return rect;
                }
                let containing_block = DefiniteContainingBlock {
                    size: LogicalVec2::from_physical_size(
                        &fragment.content_rect().size,
                        style.writing_mode,
                    ),
                    style: &style,
                };
                in_flow(Some(&(&containing_block).into())).map_or(rect, |bounds| {
                    let bounds = bounds.outer_rect(fragment.padding());
                    rect.union(&reachable_overflow(&style, bounds, rect))
                })
            },
            AbsoluteContainingBlock::InitialContainingBlock(..) => {
                let root = fragments
                    .iter()
                    .find_map(|fragment| fragment.retrieve_box_fragment());
                let (Some(root), Some(bounds)) = (root, in_flow(None)) else {
                    return rect;
                };
                rect.union(&reachable_overflow(&root.style(), bounds, rect))
            },
            AbsoluteContainingBlock::InlineBox { .. } => rect,
        }
    }

    fn content_box_size(&self) -> PhysicalSize<Au> {
        match self {
            AbsoluteContainingBlock::Fragment(box_fragment) => box_fragment.content_rect().size,
            AbsoluteContainingBlock::InitialContainingBlock(size, ..) => *size,
            AbsoluteContainingBlock::InlineBox {
                content_box_size, ..
            } => *content_box_size,
        }
    }

    fn style(&self) -> RefOrAtomicRef<'_, ServoArc<ComputedValues>> {
        match self {
            AbsoluteContainingBlock::Fragment(box_fragment) => {
                RefOrAtomicRef::AtomicRef(box_fragment.style())
            },
            AbsoluteContainingBlock::InitialContainingBlock(_, style) |
            AbsoluteContainingBlock::InlineBox { style, .. } => RefOrAtomicRef::Ref(*style),
        }
    }
}
