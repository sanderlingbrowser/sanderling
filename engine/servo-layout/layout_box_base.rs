/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::fmt::{Debug, Formatter};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use app_units::Au;
use atomic_refcell::{AtomicRef, AtomicRefCell};
use euclid::Point2D;
use layout_api::LayoutDamage;
use malloc_size_of_derive::MallocSizeOf;
use servo_arc::Arc as ServoArc;
use style::Zero;
use style::computed_value_flags::ComputedValueFlags;
use style::computed_values::position::T as Position;
use style::logical_geometry::WritingMode;
use style::properties::ComputedValues;
use style::values::computed::Contain;
use style::values::specified::align::AlignFlags;
use style_traits::CSSPixel;

use crate::containing_block::{
    ConstraintSpace, ContainingBlock, ContainingBlockSize, HasQuirkyBlockSize,
};
use crate::context::LayoutContext;
use crate::dom::{LayoutBox, WeakLayoutBox};
use crate::flow::CollapsibleWithParentStartMargin;
use crate::formatting_contexts::Baselines;
use crate::fragment_tree::{
    BaseFragmentInfo, BoxFragment, CollapsedBlockMargins, Fragment, FragmentChildren,
    FragmentFlags, FragmentStatus, SpecificLayoutInfo, WithLogicalRect,
};
use crate::geom::{LogicalRect, LogicalSides1D, LogicalVec2};
use crate::positioned::{PositioningContext, relative_adjustement};
use crate::sizing::{
    ComputeInlineContentSizes, ContentSizes, InlineContentSizesResult, SizeConstraint,
    TransferredInlineSize,
};
use crate::skipping::remembered_size;
use crate::style_ext::ComputedValuesExt;
use crate::traversal::ElementDamageSet;

/// Sanderling: how often finding an inline size has laid out what is in a box. After that, the boxes
/// in there no longer have the places of an earlier layout, so none of the boxes around them may use
/// one that it has kept. What another thread lays out meanwhile counts too, which does no harm.
static LAYOUTS_FOR_SIZES: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn note_layout_for_sizes() {
    LAYOUTS_FOR_SIZES.fetch_add(1, Ordering::Relaxed);
}

/// A box tree node that handles containing information about style and the original DOM
/// node or pseudo-element that it is based on. This also handles caching of layout values
/// such as the inline content sizes to avoid recalculating these values during layout
/// passes.
///
/// In the future, this will hold layout results to support incremental layout.
#[derive(MallocSizeOf)]
pub(crate) struct LayoutBoxBase {
    pub base_fragment_info: BaseFragmentInfo,
    pub style: ServoArc<ComputedValues>,
    pub cached_inline_content_size:
        AtomicRefCell<Option<Box<(SizeConstraint, HasQuirkyBlockSize, InlineContentSizesResult)>>>,
    pub outer_inline_content_sizes_depend_on_content: AtomicBool,

    /// The cached layout results for this [`LayoutBoxBase`]. These are either cached
    /// independent formatting context results or a cached block layout for use within
    /// a block flow.
    cached_layout_result: AtomicRefCell<Option<LayoutResultAndInputs>>,

    /// Whether or not the cached layout result for this [`LayoutBoxBase`] is dirty.
    /// This flag is used to preserve the cache when it can be used to do a faster
    /// layout, but cannot be reused directly.
    cached_layout_result_dirty: AtomicBool,

    /// A count of the number of boxes are in this box's subtree (including itself).
    /// This is used as a heuristic to know when to perform parallel layout.
    subtree_size: AtomicUsize,

    pub fragments: AtomicRefCell<Vec<Fragment>>,
    pub parent_box: Option<WeakLayoutBox>,

    /// Sanderling: whether the lines of the container of this positioned box are perpendicular to
    /// those of its parent.
    pub is_container_turned: AtomicBool,
}

impl LayoutBoxBase {
    pub(crate) fn new(
        base_fragment_info: BaseFragmentInfo,
        style: ServoArc<ComputedValues>,
    ) -> Self {
        Self {
            base_fragment_info,
            style,
            cached_inline_content_size: AtomicRefCell::default(),
            outer_inline_content_sizes_depend_on_content: AtomicBool::new(true),
            cached_layout_result: AtomicRefCell::default(),
            cached_layout_result_dirty: AtomicBool::default(),
            subtree_size: AtomicUsize::default(),
            fragments: AtomicRefCell::default(),
            parent_box: None,
            is_container_turned: AtomicBool::default(),
        }
    }

    /// Sanderling: the containment of this box, now.
    pub(crate) fn containment(&self) -> Contain {
        let contain = self.style.used_containment();
        match self
            .base_fragment_info
            .flags
            .contains(FragmentFlags::SKIPS_CONTENTS)
        {
            true => contain | Contain::SIZE,
            false => contain,
        }
    }

    /// Sanderling: the size that takes the place of that of the contents, if they don't count.
    /// Without one, the box has the size that it has when it is empty.
    pub(crate) fn contained_size(&self) -> LogicalVec2<Option<Au>> {
        let position = self.style.get_position();
        let remembered = self
            .base_fragment_info
            .tag
            .filter(|_| {
                let flags = self.base_fragment_info.flags;
                flags.contains(FragmentFlags::SKIPS_CONTENTS) &&
                    (position.contain_intrinsic_width.is_auto() ||
                        position.contain_intrinsic_height.is_auto())
            })
            .and_then(|tag| remembered_size(tag.node));
        self.style.contain_intrinsic_size(remembered)
    }

    /// Sanderling: whether the lines in this box are perpendicular to those of its container.
    pub(crate) fn is_orthogonal(&self) -> bool {
        self.style
            .flags
            .contains(ComputedValueFlags::IS_ORTHOGONAL_TO_PARENT) !=
            self.is_container_turned.load(Ordering::Relaxed)
    }

    /// Sanderling: a writing mode with the axes of the container, in which a box gets its sizes. It
    /// says nothing about where these axes start.
    pub(crate) fn writing_mode_of_sizes(&self) -> WritingMode {
        if !self.is_orthogonal() {
            self.style.writing_mode
        } else if self.style.writing_mode.is_vertical() {
            WritingMode::horizontal_tb()
        } else {
            WritingMode::WRITING_MODE_VERTICAL_RL
        }
    }

    /// Set the subtree size on this [`LayoutBoxBase`]. This should be done once
    /// box construction knows how many boxes are in this box's subtree.
    pub(crate) fn set_subtree_size(&self, size: usize) {
        self.subtree_size.store(size, Ordering::Relaxed);
    }

    pub(crate) fn subtree_size(&self) -> usize {
        self.subtree_size.load(Ordering::Relaxed)
    }

    /// Get the inline content sizes of a box tree node that extends this [`LayoutBoxBase`], fetch
    /// the result from a cache when possible.
    pub(crate) fn inline_content_sizes(
        &self,
        layout_context: &LayoutContext,
        constraint_space: &ConstraintSpace,
        layout_box: &impl ComputeInlineContentSizes,
    ) -> InlineContentSizesResult {
        // Sanderling: the size of a container does not depend on what is in it.
        if self.containment().contains(Contain::INLINE_SIZE) {
            let mut result = InlineContentSizesResult {
                sizes: self.contained_size().inline.unwrap_or_default().into(),
                depends_on_block_constraints: false,
            };
            self.transfer_block_size(constraint_space, &mut result);
            return result;
        }

        let mut cache = self.cached_inline_content_size.borrow_mut();
        if let Some(cached_inline_content_size) = cache.as_ref() {
            let (previous_cb_maybe_quirky_block_size, had_quirky_block_size, result) =
                **cached_inline_content_size;
            if !result.depends_on_block_constraints ||
                (previous_cb_maybe_quirky_block_size == constraint_space.maybe_quirky_block_size &&
                    had_quirky_block_size == constraint_space.has_quirky_block_size)
            {
                return result;
            }
            // TODO: Should we keep multiple caches for various block sizes?
        }

        let layouts_for_sizes = LAYOUTS_FOR_SIZES.load(Ordering::Relaxed);
        let mut result =
            layout_box.compute_inline_content_sizes_with_fixup(layout_context, constraint_space);
        // Sanderling: see `LAYOUTS_FOR_SIZES`.
        if LAYOUTS_FOR_SIZES.load(Ordering::Relaxed) != layouts_for_sizes {
            self.cached_layout_result_dirty
                .store(true, Ordering::Relaxed);
        }
        self.transfer_block_size(constraint_space, &mut result);
        *cache = Some(Box::new((
            constraint_space.maybe_quirky_block_size,
            constraint_space.has_quirky_block_size,
            result,
        )));
        result
    }

    /// Added for Sanderling: the content sizes of a box with a preferred aspect ratio follow from its
    /// block size, if it has one. Like in other browsers, the box still has room for what is in it,
    /// unless `min-width` or `overflow` say otherwise.
    pub(crate) fn transfer_block_size(
        &self,
        constraint_space: &ConstraintSpace,
        result: &mut InlineContentSizesResult,
    ) {
        let Some(transferred) = TransferredInlineSize::new(
            constraint_space.preferred_aspect_ratio,
            constraint_space.maybe_quirky_block_size,
        ) else {
            return;
        };
        result.depends_on_block_constraints = true;
        if constraint_space.has_quirky_block_size.0 {
            return;
        }
        let style = &self.style;
        let has_automatic_minimum = style
            .min_box_size(style.writing_mode)
            .inline
            .is_initial() &&
            !style.establishes_scroll_container(self.base_fragment_info.flags);
        let sizes = &mut result.sizes;
        let least = if has_automatic_minimum {
            sizes.min_content
        } else {
            Au::zero()
        };
        *sizes = ContentSizes {
            min_content: transferred.apply(sizes.min_content).max(least),
            max_content: transferred.apply(sizes.max_content).max(least),
        };
    }

    pub(crate) fn fragments(&self) -> AtomicRef<'_, Vec<Fragment>> {
        self.fragments.borrow()
    }

    pub(crate) fn add_fragment(&self, fragment: Fragment) {
        self.fragments.borrow_mut().push(fragment);
    }

    pub(crate) fn set_fragment(&self, fragment: Fragment) {
        *self.fragments.borrow_mut() = vec![fragment];
    }

    pub(crate) fn clear_fragments(&self) {
        self.fragments.borrow_mut().clear();
    }

    /// Clear all resulting fragments and dirty and fragment caches. Resulting fragments are
    /// used for layout queries and fragment caches are used for incremental layout.
    pub(crate) fn clear_fragments_and_dirty_fragment_cache(&self) {
        self.clear_fragments();
        self.cached_layout_result_dirty
            .store(true, Ordering::Relaxed);
    }

    /// Sanderling: what was found out about the size and the layout of this box no longer holds,
    /// because something other than its style, its contents and its containing block has changed.
    pub(crate) fn forget_layout(&self) {
        self.cached_layout_result_dirty
            .store(true, Ordering::Relaxed);
        *self.cached_inline_content_size.borrow_mut() = None;
    }

    /// Sanderling: the same for the layout alone, after its fragments have been cut up.
    pub(crate) fn forget_layout_but_not_sizes(&self) {
        self.cached_layout_result_dirty
            .store(true, Ordering::Relaxed);
    }

    pub(crate) fn repair_style(&mut self, new_style: &ServoArc<ComputedValues>) {
        self.style = new_style.clone();
        for fragment in self.fragments.borrow().iter() {
            fragment.repair_style(new_style);
        }
    }

    pub(crate) fn parent_box(&self) -> Option<LayoutBox> {
        self.parent_box.as_ref().and_then(WeakLayoutBox::upgrade)
    }

    /// Clear fragment layout caches on this base, depending on upward flowing damage, but
    /// *do not* clear its resulting fragment. The layout cache itself is always cleared,
    /// but the inline content size cache is cleared conditionally.
    ///
    /// Returns true is this [`LayoutBoxBase`] propagates `RecomputeInlineContentSizes`
    /// and false otherwise.
    pub(crate) fn invalidate_caches(&self, damage_set: &ElementDamageSet) -> bool {
        self.cached_layout_result_dirty
            .store(true, Ordering::Relaxed);
        if !damage_set.on_element.is_empty() ||
            damage_set
                .from_children
                .contains(LayoutDamage::RecomputeInlineContentSizes)
        {
            *self.cached_inline_content_size.borrow_mut() = None;
        }

        // When a block container has a mix of inline-level and block-level contents, the
        // inline-level ones are wrapped inside an anonymous block associated with the
        // block container. The anonymous block has an `auto` size, so its intrinsic
        // contribution depends on content, but it can't affect the intrinsic size of
        // ancestors if the block container is sized extrinsically.
        //
        // If the intrinsic contributions of this node depend on content, we will need to
        // clear the cached intrinsic sizes of the parent. But if the contributions are
        // purely extrinsic, then the intrinsic sizes of the ancestors won't be affected,
        // and we can keep the cache.
        !self.base_fragment_info.is_anonymous() &&
            self.outer_inline_content_sizes_depend_on_content
                .load(Ordering::Relaxed)
    }

    /// Clear fragment layout caches on this base, depending on upward flowing damage, and
    /// also clear its resulting fragment. The layout cache itself is always cleared, but
    /// the inline content size cache is cleared conditionally.
    ///
    /// Returns true is this [`LayoutBoxBase`] propagates `RecomputeInlineContentSizes`
    /// and false otherwise.
    pub(crate) fn invalidate_caches_for_fragment_tree_layout(
        &self,
        damage_set: &ElementDamageSet,
    ) -> bool {
        self.clear_fragments();
        self.invalidate_caches(damage_set)
    }

    pub(crate) fn cached_content_block_size_under_default_constraint_if_applicable(
        &self,
        inline_size: Au,
    ) -> Option<Au> {
        if self.cached_layout_result_dirty.load(Ordering::Relaxed) {
            return None;
        }

        let cache = self.cached_layout_result.borrow();
        let Some(LayoutResultAndInputs::IndependentFormattingContext(cache)) = &*cache else {
            return None;
        };

        let cache = &**cache;
        if !cache.applicable_for_inline_size(inline_size) {
            return None;
        }

        cache.content_block_size_under_default_constraint
    }

    /// Attempts to retrieve the cached layout results. In case of error (the cache is empty,
    /// dirty, or the value isn't suitable) it provides the cached content block size that
    /// we would get under a default constraint, if applicable.
    pub(crate) fn cached_independent_formatting_context_layout_if_applicable(
        &self,
        positioning_context: &mut PositioningContext,
        containing_block_for_children: &ContainingBlock<'_>,
        fixed_block_size: Option<Au>,
    ) -> Result<IndependentFormattingContextLayoutResult, Option<Au>> {
        if self.cached_layout_result_dirty.load(Ordering::Relaxed) {
            return Err(None);
        }

        let cache = self.cached_layout_result.borrow();
        let Some(LayoutResultAndInputs::IndependentFormattingContext(cache)) = &*cache else {
            return Err(None);
        };

        let cache = &**cache;
        if !cache.applicable_for_inline_size(containing_block_for_children.inline_size()) {
            return Err(None);
        }
        if !cache.applicable_for_block_constraints(
            containing_block_for_children.maybe_quirky_block_size(),
            containing_block_for_children.size.has_quirky_block_size,
            fixed_block_size,
        ) {
            return Err(cache.content_block_size_under_default_constraint);
        }

        positioning_context.append(cache.positioning_context.clone());
        let mut result = cache.result.clone();
        if let Some(fixed_block_size) = fixed_block_size &&
            cache.block_size_dependence == BlockSizeDependence::ShrinkingOnly
        {
            // Sanderling: for a single-line column flex container reused at a taller fixed height
            // (where `flex-shrink` does not activate and `flex-grow == 0`), `FlexContainer::layout`
            // reports `container_main_size` as `content_block_size`.
            result.content_block_size = fixed_block_size;
        }
        Ok(result)
    }

    pub(crate) fn cache_independent_formatting_context_layout(
        &self,
        containing_block_for_children: &ContainingBlock<'_>,
        child_positioning_context: &PositioningContext,
        content_block_size_under_default_constraint: Option<Au>,
        fixed_block_size: Option<Au>,
        resolved_block_size: Option<Au>,
        result: &IndependentFormattingContextLayoutResult,
    ) {
        self.cached_layout_result_dirty
            .store(false, Ordering::Relaxed);
        let recorded_dependence = take_last_layout_block_size_dependence(&self.style);
        let block_size_dependence = if !self.containment().intersects(Contain::SIZE) {
            recorded_dependence
        } else {
            BlockSizeDependence::Full
        };
        let mut result_and_inputs = IndependentFormattingContextLayoutResultAndInputs {
            result: result.clone(),
            positioning_context: child_positioning_context.clone(),
            containing_block_for_children_size: containing_block_for_children.size.clone(),
            content_block_size_under_default_constraint,
            has_fixed_block_size: fixed_block_size.is_some(),
            resolved_block_size,
            block_size_dependence,
        };
        if content_block_size_under_default_constraint.is_none() &&
            result_and_inputs.applicable_for_block_constraints(
                SizeConstraint::default(),
                HasQuirkyBlockSize::default(),
                None,
            )
        {
            result_and_inputs.content_block_size_under_default_constraint =
                Some(result.content_block_size);
        }
        *self.cached_layout_result.borrow_mut() = Some(
            LayoutResultAndInputs::IndependentFormattingContext(Box::new(result_and_inputs)),
        );
    }

    /// Sanderling: how the layout that is in the cache depends on the block size. Only says something
    /// else than `Full` right after an independent formatting context was laid out.
    pub(crate) fn block_size_dependence_of_cached_layout(&self) -> BlockSizeDependence {
        match &*self.cached_layout_result.borrow() {
            Some(LayoutResultAndInputs::IndependentFormattingContext(cache)) => {
                cache.block_size_dependence
            },
            _ => BlockSizeDependence::Full,
        }
    }

    pub(crate) fn cached_same_formatting_context_block_if_applicable(
        &self,
        containing_block: &ContainingBlock,
        collapsible_with_parent_start_margin: Option<CollapsibleWithParentStartMargin>,
        ignore_block_margins_for_stretch: LogicalSides1D<bool>,
        has_inline_parent: bool,
    ) -> Option<WithLogicalRect<Arc<BoxFragment>>> {
        if self.cached_layout_result_dirty.load(Ordering::Relaxed) {
            return None;
        }

        let mut cached_layout_result = self.cached_layout_result.borrow_mut();
        let Some(LayoutResultAndInputs::SameFormattingContextBlock(result)) =
            &mut *cached_layout_result
        else {
            return None;
        };

        if result.containing_block_size != containing_block.size ||
            result.containing_block_writing_mode != containing_block.style.writing_mode ||
            result.containing_block_justify_items !=
                containing_block.style.get_justify_items().computed.0.0 ||
            result.collapsible_with_parent_start_margin != collapsible_with_parent_start_margin ||
            result.ignore_block_margins_for_stretch != ignore_block_margins_for_stretch ||
            result.has_inline_parent != has_inline_parent
        {
            return None;
        }

        let fragment = result.result.box_fragment.clone();
        let mut logical_rect = result.result.original_logical_rect;
        let mut physical_origin = result.result.original_physical_offset;
        if self.style.get_box().position == Position::Relative {
            let relative_adjustement = relative_adjustement(&self.style, containing_block);
            logical_rect.start_corner += relative_adjustement;
            physical_origin +=
                relative_adjustement.to_physical_offset(containing_block.style.writing_mode)
        }
        // FIXME: this uses interior mutability through an `Arc` and modifies data
        // shared with the cache. Multiple cache hits probably overwrite each other here.
        fragment.base.set_rect_origin(physical_origin);

        Some(WithLogicalRect::new(fragment, logical_rect))
    }

    pub(crate) fn cache_same_formatting_context_block_layout(
        &self,
        containing_block: &ContainingBlock,
        collapsible_with_parent_start_margin: Option<CollapsibleWithParentStartMargin>,
        ignore_block_margins_for_stretch: LogicalSides1D<bool>,
        has_inline_parent: bool,
        fragment: WithLogicalRect<Arc<BoxFragment>>,
    ) {
        let mut original_logical_rect = fragment.logical_rect;
        let mut original_physical_offset = fragment.fragment.content_rect().origin;
        if self.style.get_box().position == Position::Relative {
            let relative_adjustement = relative_adjustement(&self.style, containing_block);
            original_logical_rect.start_corner -= relative_adjustement;
            original_physical_offset -=
                relative_adjustement.to_physical_offset(containing_block.style.writing_mode)
        }

        self.cached_layout_result_dirty
            .store(false, Ordering::Relaxed);
        *self.cached_layout_result.borrow_mut() =
            Some(LayoutResultAndInputs::SameFormattingContextBlock(Box::new(
                SameFormattingContextBlockLayoutResultAndInputs {
                    result: SameFormattingContextBlockLayoutResult {
                        box_fragment: fragment.fragment,
                        original_logical_rect,
                        original_physical_offset,
                    },
                    containing_block_size: containing_block.size.clone(),
                    containing_block_writing_mode: containing_block.style.writing_mode,
                    containing_block_justify_items: containing_block
                        .style
                        .get_justify_items()
                        .computed
                        .0
                        .0,
                    collapsible_with_parent_start_margin,
                    ignore_block_margins_for_stretch,
                    has_inline_parent,
                },
            )));
    }

    pub(crate) fn clear_scrollable_overflow_all_on_fragments(&self) {
        for fragment in self.fragments.borrow().iter() {
            fragment.clear_scrollable_overflow();
        }
    }

    pub(crate) fn mark_fragments_as_descendants_changed(&self) {
        for fragment in self.fragments.borrow().iter() {
            if let Some(base) = fragment.base() {
                base.set_status(FragmentStatus::OnlyDescendantsChanged);
            }
        }
    }
}

impl Debug for LayoutBoxBase {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result<(), std::fmt::Error> {
        f.debug_struct("LayoutBoxBase").finish()
    }
}

#[derive(MallocSizeOf)]
pub(crate) enum LayoutResultAndInputs {
    IndependentFormattingContext(Box<IndependentFormattingContextLayoutResultAndInputs>),
    SameFormattingContextBlock(Box<SameFormattingContextBlockLayoutResultAndInputs>),
}

#[derive(Clone, MallocSizeOf)]
pub(crate) struct IndependentFormattingContextLayoutResult {
    pub fragments: FragmentChildren,

    /// <https://drafts.csswg.org/css2/visudet.html#root-height>
    pub content_block_size: Au,

    /// If this layout is for a block container, this tracks the collapsable size
    /// of start and end margins and whether or not the block container collapsed through.
    pub collapsible_margins_in_children: CollapsedBlockMargins,

    /// The contents of a table may force it to become wider than what we would expect
    /// from 'width' and 'min-width'. This is the resulting inline content size,
    /// or None for non-table layouts.
    pub content_inline_size_for_table: Option<Au>,

    /// The offset of the last inflow baseline of this layout in the content area, if
    /// there was one. This is used to propagate baselines to the ancestors of `display:
    /// inline-block`.
    pub baselines: Baselines,

    /// Whether or not this layout depends on the containing block size.
    pub depends_on_block_constraints: bool,

    /// Additional information of this layout that could be used by Javascripts and devtools.
    pub specific_layout_info: Option<SpecificLayoutInfo>,
}

/// Sanderling: refines `depends_on_block_constraints == true` so containers whose layout does not
/// depend on `containing_block.block_size()` definiteness (no `%` block sizes, `%` gaps, `%`
/// `flex-basis`, or children with `depends_on_block_constraints`) can still reuse their
/// `ComputeSize` layout during `PerformLayout` when the final fixed block size matches.
#[derive(Clone, Copy, Debug, Default, Eq, MallocSizeOf, PartialEq)]
pub(crate) enum BlockSizeDependence {
    /// May depend on both block size value and whether `containing_block.block_size()` is definite.
    #[default]
    Full,
    /// Independent of `containing_block.block_size()` definiteness; only depends on the final
    /// `fixed_block_size` matching `resolved_block_size`.
    FixedSizeOnly,
    /// Same as [`Self::FixedSizeOnly`], and also invariant when `fixed_block_size >= resolved_block_size`
    /// (for example, a single-line start-aligned column flex container with `flex-grow: 0` and
    /// default `flex-shrink: 1`, which only changes when shrunk below its content height).
    ShrinkingOnly,
}

thread_local! {
    /// Sanderling: side-channel from `FlexContainer::layout` / `TaffyContainer::layout` to the
    /// immediately following `LayoutBoxBase::cache_independent_formatting_context_layout` call on
    /// the same thread, keyed by the `ComputedValues` address so mismatched calls default to `Full`.
    static LAST_LAYOUT_BLOCK_SIZE_DEPENDENCE: Cell<(usize, BlockSizeDependence)> =
        const { Cell::new((0, BlockSizeDependence::Full)) };
}

#[inline]
pub(crate) fn record_last_layout_block_size_dependence(
    style: &ComputedValues,
    dependence: BlockSizeDependence,
) {
    LAST_LAYOUT_BLOCK_SIZE_DEPENDENCE.with(|cell| {
        cell.set((std::ptr::from_ref(style) as usize, dependence));
    });
}

#[inline]
fn take_last_layout_block_size_dependence(style: &ComputedValues) -> BlockSizeDependence {
    LAST_LAYOUT_BLOCK_SIZE_DEPENDENCE.with(|cell| {
        let (recorded_ptr, dependence) = cell.replace((0, BlockSizeDependence::Full));
        if recorded_ptr == std::ptr::from_ref(style) as usize {
            dependence
        } else {
            BlockSizeDependence::Full
        }
    })
}

/// A collection of layout inputs and a cached layout result for an IndependentFormattingContext for
/// use in [`LayoutBoxBase`].
#[derive(MallocSizeOf)]
pub(crate) struct IndependentFormattingContextLayoutResultAndInputs {
    /// The [`IndependentFormattingContextLayoutResult`] for this layout.
    pub result: IndependentFormattingContextLayoutResult,

    /// The [`ContainingBlockSize`] to use for this box's contents, but not
    /// for the box itself.
    pub containing_block_for_children_size: ContainingBlockSize,

    /// A [`PositioningContext`] holding absolutely-positioned descendants
    /// collected during the layout of this box.
    pub positioning_context: PositioningContext,

    /// The [`IndependentFormattingContextLayoutResult::content_block_size`]
    /// that we would get if [`Self::containing_block_for_children_size`] had
    /// a block size of [`SizeConstraint::default()`], if we know that.
    /// This is not an input, but we don't always need it, so it's not a
    /// direct output either. Also note it's not necessarily computed from
    /// the current inputs, can be reused from previous compatible ones.
    content_block_size_under_default_constraint: Option<Au>,

    /// Added for Sanderling: whether the block size of the box was already decided before this
    /// layout, as for an item that a flex container made longer or shorter. The block size in
    /// [`Self::containing_block_for_children_size`] can be indefinite then, so it doesn't say.
    has_fixed_block_size: bool,

    /// Added for Sanderling: the block size of the box after this layout.
    resolved_block_size: Option<Au>,

    /// Added for Sanderling: refined block-size dependence for flex/grid cache reuse across
    /// `Indefinite -> Definite(resolved_block_size)` transitions.
    block_size_dependence: BlockSizeDependence,
}

impl IndependentFormattingContextLayoutResultAndInputs {
    /// Added for Sanderling: whether this is also the result for a box whose block size is already
    /// decided, or is not. A result for a size that came from the contents can be used for a box
    /// that is given that very size, which is what happens to most flex items.
    #[inline]
    fn applicable_for_fixed_block_size(&self, fixed_block_size: Option<Au>) -> bool {
        !self.result.depends_on_block_constraints ||
            match fixed_block_size {
                Some(_) => self.resolved_block_size == fixed_block_size,
                None => !self.has_fixed_block_size,
            }
    }

    #[inline]
    fn applicable_for_inline_size(&self, inline_size: Au) -> bool {
        self.containing_block_for_children_size.inline_size == inline_size
    }

    /// Sanderling: combined block-constraint applicability check supporting `BlockSizeDependence`.
    #[inline]
    fn applicable_for_block_constraints(
        &self,
        maybe_quirky_block_size: SizeConstraint,
        has_quirky_block_size: HasQuirkyBlockSize,
        fixed_block_size: Option<Au>,
    ) -> bool {
        if !self.result.depends_on_block_constraints {
            return true;
        }

        if self
            .containing_block_for_children_size
            .maybe_quirky_block_size ==
            maybe_quirky_block_size &&
            self.containing_block_for_children_size
                .has_quirky_block_size ==
                has_quirky_block_size &&
            self.applicable_for_fixed_block_size(fixed_block_size)
        {
            return true;
        }

        if has_quirky_block_size.0 ||
            self.containing_block_for_children_size
                .has_quirky_block_size
                .0
        {
            return false;
        }

        let Some(resolved) = self.resolved_block_size else {
            return false;
        };

        let Some(fixed) = fixed_block_size else {
            return false;
        };
        // A flex item in a column often has its size from before as the least one.
        let allows_fixed_size = match maybe_quirky_block_size {
            SizeConstraint::Definite(size) => size == fixed,
            SizeConstraint::MinMax(min, max) => {
                min <= fixed && max.is_none_or(|max| fixed <= max)
            },
        };
        allows_fixed_size &&
            match self.block_size_dependence {
                BlockSizeDependence::Full => false,
                BlockSizeDependence::FixedSizeOnly => fixed == resolved,
                BlockSizeDependence::ShrinkingOnly => fixed >= resolved,
            }
    }
}

#[derive(Clone, MallocSizeOf)]
pub(crate) struct SameFormattingContextBlockLayoutResult {
    #[conditional_malloc_size_of]
    box_fragment: Arc<BoxFragment>,
    original_logical_rect: LogicalRect<Au>,
    original_physical_offset: Point2D<Au, CSSPixel>,
}

/// A collection of layout inputs and a cached layout result for a SameFormattingContextBlock for
/// use in [`LayoutBoxBase`].
#[derive(MallocSizeOf)]
pub(crate) struct SameFormattingContextBlockLayoutResultAndInputs {
    pub result: SameFormattingContextBlockLayoutResult,
    /// The [`ContainingBlockSize`] used when this block was laid out.
    pub containing_block_size: ContainingBlockSize,
    /// The containing block's [`WritingMode`]  used when this block was laid out.
    pub containing_block_writing_mode: WritingMode,
    /// The containing block's `justify-items` [`AlignFlags`] used when this block was laid out.
    pub containing_block_justify_items: AlignFlags,
    /// Whether or not the margin in this block was collapsible with the parent's start margin
    /// when this block was laid out.
    collapsible_with_parent_start_margin: Option<CollapsibleWithParentStartMargin>,
    /// Whether or not block margins were ignored for stretch when this block was laid out.
    ignore_block_margins_for_stretch: LogicalSides1D<bool>,
    /// Whether or not this block had an inline parent.
    has_inline_parent: bool,
}
