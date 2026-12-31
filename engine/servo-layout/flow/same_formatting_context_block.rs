/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
#![expect(rustdoc::private_intra_doc_links)]

//! Same-formatting context blocks. This represents a block in block flow that does not
//! establish a new formatting context.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use app_units::Au;
use atomic_refcell::AtomicRefCell;
use malloc_size_of_derive::MallocSizeOf;
use script::layout_dom::ServoLayoutNode;
use servo_arc::Arc as ServoArc;
use style::Zero;
use style::context::SharedStyleContext;
use style::logical_geometry::{LogicalAxis, WritingMode};
use style::properties::ComputedValues;
use style::servo::selector_parser::PseudoElement;

use crate::cell::ArcRefCell;
use crate::containing_block::{ConstraintSpace, ContainingBlock, ContainingBlockSize};
use crate::context::LayoutContext;
use crate::flow::float::{Clear, ContainingBlockPositionInfo, SequentialLayoutState};
use crate::flow::inline::ellipsis::Shortening;
use crate::flow::{
    BlockContainer, CollapsibleWithParentStartMargin, ContainingBlockPaddingAndBorder,
    ResolvedMargins, solve_containing_block_padding_and_border_for_in_flow_box, solve_margins,
};
use crate::formatting_contexts::Baselines;
use crate::fragment_tree::{
    BaseFragmentInfo, BoxFragment, CollapsedBlockMargins, CollapsedMargin, Fragment, FragmentFlags,
    HoistedSharedFragment, PhysicalBoxSides, WithLogicalRect,
};
use crate::geom::{LogicalRect, LogicalSides1D, LogicalVec2};
use crate::layout_box_base::LayoutBoxBase;
use crate::layout_root::{
    CachedInlineContentSizeSnapshot, LayoutRootAttemptResult, commit_in_flow_layout_root_fragment,
};
use crate::positioned::PositioningContext;
use crate::sizing::{
    InlineContentSizesResult, Size, SizeConstraint, Sizes, compute_ratio_dependent_block_size,
};
use crate::style_ext::{AspectRatio, ComputedValuesExt, LayoutStyle};

/// Sanderling: recorded layout inputs and external outputs for an eligible
/// [`SameFormattingContextBlock`] wrapped as an in-flow `Fragment::LayoutRoot`, enabling
/// speculative in-place re-layout with exact margin-collapse, size, and baseline verification.
#[derive(MallocSizeOf)]
pub(crate) struct SameFormattingContextBlockLayoutRootInputs {
    pub containing_block_for_children_size: ContainingBlockSize,
    #[ignore_malloc_size_of = "Primitive value"]
    pub preferred_aspect_ratio: Option<AspectRatio>,
    #[ignore_malloc_size_of = "No heap allocations"]
    pub block_sizes: Sizes,
    #[ignore_malloc_size_of = "Primitive value"]
    pub automatic_block_size: Size<Au>,
    pub block_stretch_size: Option<Au>,
    pub tentative_block_size: SizeConstraint,
    pub pbm_padding_border_block_sum: Au,
    pub start_margin_can_collapse_with_children: bool,
    pub end_margin_has_zero_padding_border: bool,
    pub margin_block_start: Au,
    pub margin_block_end: Au,
    pub child_ignore_block_margins_for_stretch: LogicalSides1D<bool>,
    pub establishes_cb_for_abs: bool,
    pub establishes_cb_for_all: bool,
    #[ignore_malloc_size_of = "Primitive value"]
    pub writing_mode: WritingMode,
    pub old_block_size: Au,
    pub old_baselines: Baselines,
    pub old_collapsed_margins: CollapsedBlockMargins,
    pub old_cached_inline_content_size: Option<CachedInlineContentSizeSnapshot>,
}

impl std::fmt::Debug for SameFormattingContextBlockLayoutRootInputs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SameFormattingContextBlockLayoutRootInputs")
            .field(
                "containing_block_for_children_size",
                &self.containing_block_for_children_size,
            )
            .field("old_block_size", &self.old_block_size)
            .finish()
    }
}

/// A block in block flow that does not establish a new formatting context.
#[derive(Debug, MallocSizeOf)]
pub(crate) struct SameFormattingContextBlock {
    pub base: LayoutBoxBase,
    pub contents: BlockContainer,
    pub contains_floats: bool,
    /// Sanderling: stored when this block was wrapped as an in-flow `Fragment::LayoutRoot`.
    pub layout_root_inputs:
        AtomicRefCell<Option<Box<SameFormattingContextBlockLayoutRootInputs>>>,
}

impl SameFormattingContextBlock {
    pub(crate) fn new(
        base: LayoutBoxBase,
        contents: BlockContainer,
        contains_floats: bool,
    ) -> Self {
        Self {
            base,
            contents,
            contains_floats,
            layout_root_inputs: AtomicRefCell::default(),
        }
    }

    /// Sanderling: whether this [`SameFormattingContextBlock`] is eligible to act as an
    /// in-flow `Fragment::LayoutRoot` (non-anonymous, float-free, non-root/body/replaced,
    /// not in top layer, not abspos, and not a size container).
    pub(crate) fn can_be_in_flow_layout_root(&self) -> bool {
        if self.contains_floats || self.base.base_fragment_info.is_anonymous() {
            return false;
        }
        if self.base.base_fragment_info.flags.intersects(
            FragmentFlags::IS_ROOT_ELEMENT |
                FragmentFlags::IS_BODY_ELEMENT_OF_HTML_ELEMENT_ROOT |
                FragmentFlags::IS_REPLACED |
                FragmentFlags::IS_WIDGET |
                FragmentFlags::DO_NOT_PAINT,
        ) {
            return false;
        }
        let style = &self.base.style;
        !style.in_top_layer() &&
            !style.get_box().position.is_absolutely_positioned() &&
            style.used_container_type().is_empty()
    }

    pub(crate) fn layout_style(&self) -> LayoutStyle<'_> {
        self.contents.layout_style(&self.base)
    }

    pub(crate) fn repair_style(
        &mut self,
        context: &SharedStyleContext,
        node: &ServoLayoutNode,
        new_style: &ServoArc<ComputedValues>,
    ) {
        self.base.repair_style(new_style);
        self.contents.repair_style(context, node, new_style);
    }

    pub(crate) fn inline_content_sizes(
        &self,
        layout_context: &LayoutContext,
        constraint_space: &ConstraintSpace,
    ) -> InlineContentSizesResult {
        self.base
            .inline_content_sizes(layout_context, constraint_space, &self.contents)
    }

    /// Lay out a normal flow non-replaced [`SameFormattingContextBlock`], properly taking
    /// into account relative positioning. This version also handles caching the layout
    /// results and fetching the results from the cache, if they are still valid.
    ///
    /// Sanderling: also returns whether the resulting [`BoxFragment`] should be wrapped as an
    /// in-flow `Fragment::LayoutRoot`.
    ///
    /// - <https://drafts.csswg.org/css2/visudet.html#blockwidth>
    /// - <https://drafts.csswg.org/css2/visudet.html#normal-block>
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn layout_in_flow_non_replaced_block_level_cached(
        &self,
        layout_context: &LayoutContext<'_>,
        positioning_context: &mut PositioningContext,
        containing_block: &ContainingBlock<'_>,
        sequential_layout_state: Option<&mut SequentialLayoutState>,
        collapsible_with_parent_start_margin: Option<CollapsibleWithParentStartMargin>,
        ignore_block_margins_for_stretch: LogicalSides1D<bool>,
        has_inline_parent: bool,
    ) -> (WithLogicalRect<Arc<BoxFragment>>, bool) {
        // Sanderling: the lines of an anonymous block also depend on `overflow` and `text-overflow`
        // of its parent, and a change of those does not reach the cache here.
        let is_shortened_by_parent = matches!(
            self.base.style.pseudo(),
            Some(PseudoElement::ServoAnonymousBox)
        ) && Shortening::new(containing_block.style).shortens_long_lines();
        let mut allows_caching = sequential_layout_state.is_none() && !is_shortened_by_parent;

        if allows_caching &&
            let Some(cached_result) = self
                .base
                .cached_same_formatting_context_block_if_applicable(
                    containing_block,
                    collapsible_with_parent_start_margin,
                    ignore_block_margins_for_stretch,
                    has_inline_parent,
                )
        {
            let is_in_flow_layout_root = if self.base.layout_root_failures() < 2 {
                self.layout_root_inputs.borrow().is_some()
            } else {
                *self.layout_root_inputs.borrow_mut() = None;
                false
            };
            return (cached_result, is_in_flow_layout_root);
        };

        let positioning_context_length = positioning_context.len();
        let mut in_flow_root_inputs = None;
        let fragment = positioning_context
            .layout_maybe_position_relative_fragment(
                layout_context,
                containing_block,
                &self.base,
                |positioning_context| {
                    let (fragment, root_inputs) = self.layout_in_flow_non_replaced_block_level(
                        layout_context,
                        positioning_context,
                        containing_block,
                        sequential_layout_state,
                        collapsible_with_parent_start_margin,
                        ignore_block_margins_for_stretch,
                        has_inline_parent,
                    );
                    in_flow_root_inputs = root_inputs;
                    fragment
                },
            )
            .map_fragment(BoxFragment::into_arc);

        // We currently do not allow caching `SameFormattingContextBlock` box layout results if they
        // contain absolutely positioned children.
        //
        // TODO: It would be good to find a way to allow this, without having to create and store a
        // PositioningContext for every single SameFormattingContextBlock.
        allows_caching = allows_caching && positioning_context_length == positioning_context.len();

        let is_in_flow_layout_root = allows_caching && in_flow_root_inputs.is_some();
        *self.layout_root_inputs.borrow_mut() = if is_in_flow_layout_root {
            in_flow_root_inputs.map(Box::new)
        } else {
            None
        };

        if !allows_caching {
            self.base.clear_fragments_and_dirty_fragment_cache();
        } else {
            self.base.cache_same_formatting_context_block_layout(
                containing_block,
                collapsible_with_parent_start_margin,
                ignore_block_margins_for_stretch,
                has_inline_parent,
                fragment.clone(),
            );
        }

        (fragment, is_in_flow_layout_root)
    }

    /// Sanderling: speculatively re-lay out this [`SameFormattingContextBlock`] as an in-flow
    /// `LayoutRoot` and commit the replacement [`BoxFragment`] only if its block size,
    /// collapsed margins, baselines, intrinsic inline sizes, and positioning context are
    /// bit-identical to the original layout.
    pub(crate) fn layout_as_in_flow_layout_root(
        &self,
        inputs: &SameFormattingContextBlockLayoutRootInputs,
        layout_context: &LayoutContext,
        shared_fragment: &ArcRefCell<HoistedSharedFragment>,
        layout_generation: u64,
        can_reuse_sct: bool,
    ) -> Result<LayoutRootAttemptResult, ()> {
        let old_box = {
            let shared = shared_fragment.borrow();
            match shared.fragment.as_ref() {
                Some(Fragment::Box(old_box)) => old_box.clone(),
                _ => return Err(()),
            }
        };

        if !self.can_be_in_flow_layout_root() {
            return Err(());
        }

        let style = &self.base.style;
        let flags = old_box.base.flags;
        let layout_added_flags = FragmentFlags::IS_FLEX_OR_GRID_ITEM |
            FragmentFlags::SIZE_DEPENDS_ON_BLOCK_CONSTRAINTS_AND_CAN_BE_CHILD_OF_FLEX_ITEM;
        if old_box.base.tag != self.base.base_fragment_info.tag ||
            flags.difference(layout_added_flags).bits() !=
                self.base.base_fragment_info.flags.bits()
        {
            return Err(());
        }

        if style.writing_mode != inputs.writing_mode ||
            style.establishes_containing_block_for_absolute_descendants(flags) !=
                inputs.establishes_cb_for_abs ||
            style.establishes_containing_block_for_all_descendants(flags) !=
                inputs.establishes_cb_for_all
        {
            return Err(());
        }

        // Step 1: Verify intrinsic inline content sizes if previously queried and content-dependent.
        if self
            .base
            .outer_inline_content_sizes_depend_on_content
            .load(Ordering::Relaxed) &&
            let Some(old_ics) = inputs.old_cached_inline_content_size
        {
            if old_ics.result.depends_on_block_constraints {
                return Err(());
            }
            let constraint_space = if old_ics.has_quirky_block_size.0 {
                ConstraintSpace::new_quirky(
                    old_ics.maybe_quirky_block_size,
                    style,
                    inputs.preferred_aspect_ratio,
                )
            } else {
                ConstraintSpace::new(
                    old_ics.maybe_quirky_block_size,
                    style,
                    inputs.preferred_aspect_ratio,
                )
            };
            let new_ics = self.inline_content_sizes(layout_context, &constraint_space);
            if new_ics.depends_on_block_constraints ||
                new_ics.sizes.min_content != old_ics.result.sizes.min_content ||
                new_ics.sizes.max_content != old_ics.result.sizes.max_content
            {
                return Err(());
            }
        }

        // Step 2: Re-lay out children under the exact saved containing block constraints.
        let containing_block_for_children = ContainingBlock {
            size: inputs.containing_block_for_children_size.clone(),
            style,
        };
        let mut child_positioning_context = PositioningContext::default();
        let flow_layout = self.contents.layout(
            layout_context,
            &mut child_positioning_context,
            &containing_block_for_children,
            None, /* sequential_layout_state */
            CollapsibleWithParentStartMargin(inputs.start_margin_can_collapse_with_children),
            inputs.child_ignore_block_margins_for_stretch,
            None, /* anonymous_block_parent */
        );

        // Step 3: Recompute collapsed margins and resolved block size identically to
        // `layout_in_flow_non_replaced_block_level`.
        let mut content_block_size = flow_layout.content_block_size;
        let mut block_margins_collapsed_with_children = CollapsedBlockMargins {
            collapsed_through: false,
            start: CollapsedMargin::new(inputs.margin_block_start),
            end: CollapsedMargin::new(inputs.margin_block_end),
        };
        let mut collapsible_margins_in_children = flow_layout.collapsible_margins_in_children;
        if inputs.start_margin_can_collapse_with_children {
            block_margins_collapsed_with_children
                .start
                .adjoin_assign(&collapsible_margins_in_children.start);
            if collapsible_margins_in_children.collapsed_through {
                block_margins_collapsed_with_children
                    .start
                    .adjoin_assign(&std::mem::replace(
                        &mut collapsible_margins_in_children.end,
                        CollapsedMargin::zero(),
                    ));
            }
        }

        let collapsed_through = collapsible_margins_in_children.collapsed_through &&
            inputs.pbm_padding_border_block_sum.is_zero() &&
            inputs.tentative_block_size.definite_or_min().is_zero();
        block_margins_collapsed_with_children.collapsed_through = collapsed_through;

        if !inputs.end_margin_has_zero_padding_border {
            content_block_size += collapsible_margins_in_children.end.solve();
        }

        let block_size = inputs.block_sizes.resolve(
            LogicalAxis::Block,
            inputs.automatic_block_size,
            Au::zero,
            inputs.block_stretch_size,
            || content_block_size.into(),
            false, /* is_table */
            || {
                compute_ratio_dependent_block_size(
                    inputs.preferred_aspect_ratio,
                    containing_block_for_children.inline_size(),
                )
            },
        );

        let end_margin_can_collapse_with_children = inputs.end_margin_has_zero_padding_border &&
            block_size == content_block_size &&
            (collapsed_through || !inputs.tentative_block_size.is_definite());
        if end_margin_can_collapse_with_children {
            block_margins_collapsed_with_children
                .end
                .adjoin_assign(&collapsible_margins_in_children.end);
        }

        // Step 4: Verify every parent-observable output is bit-identical.
        if block_size != inputs.old_block_size ||
            flow_layout.baselines != inputs.old_baselines ||
            block_margins_collapsed_with_children != inputs.old_collapsed_margins
        {
            return Err(());
        }

        let base_fragment_info = BaseFragmentInfo {
            tag: old_box.base.tag,
            flags,
        };
        let sides = PhysicalBoxSides {
            padding: old_box.padding(),
            border: old_box.border(),
            margin: old_box.margin(),
        };
        let mut new_box_fragment = BoxFragment::new(
            base_fragment_info,
            style.clone(),
            flow_layout.fragments,
            old_box.content_rect(),
            sides,
            flow_layout.specific_layout_info,
        )
        .with_baselines(flow_layout.baselines)
        .with_block_level_layout_info(block_margins_collapsed_with_children, None);
        new_box_fragment.background_mode = old_box.background_mode.clone();

        if inputs.establishes_cb_for_abs {
            child_positioning_context
                .layout_collected_children(layout_context, &mut new_box_fragment);
        }

        if !child_positioning_context.is_empty() {
            return Err(());
        }

        Ok(commit_in_flow_layout_root_fragment(
            &old_box,
            new_box_fragment,
            shared_fragment,
            layout_generation,
            can_reuse_sct,
        ))
    }

    /// Lay out a normal flow non-replaced [`SameFormattingContextBlock`].
    ///
    /// - <https://drafts.csswg.org/css2/visudet.html#blockwidth>
    /// - <https://drafts.csswg.org/css2/visudet.html#normal-block>
    #[expect(clippy::too_many_arguments)]
    fn layout_in_flow_non_replaced_block_level(
        &self,
        layout_context: &LayoutContext,
        positioning_context: &mut PositioningContext,
        containing_block: &ContainingBlock,
        mut sequential_layout_state: Option<&mut SequentialLayoutState>,
        collapsible_with_parent_start_margin: Option<CollapsibleWithParentStartMargin>,
        ignore_block_margins_for_stretch: LogicalSides1D<bool>,
        has_inline_parent: bool,
    ) -> (
        WithLogicalRect<BoxFragment>,
        Option<SameFormattingContextBlockLayoutRootInputs>,
    ) {
        let style = &self.base.style;
        let layout_style = self.contents.layout_style(&self.base);
        let containing_block_writing_mode = containing_block.style.writing_mode;
        let get_inline_content_sizes = |constraint_space: &ConstraintSpace| {
            self.base
                .inline_content_sizes(layout_context, constraint_space, &self.contents)
                .sizes
        };
        let ContainingBlockPaddingAndBorder {
            containing_block: containing_block_for_children,
            pbm,
            block_sizes,
            depends_on_block_constraints,
            tentative_block_size,
            block_stretch_size,
            justify_self,
            preferred_aspect_ratio,
            automatic_block_size,
            ..
        } = solve_containing_block_padding_and_border_for_in_flow_box(
            layout_context,
            containing_block,
            &layout_style,
            get_inline_content_sizes,
            ignore_block_margins_for_stretch,
            &self.base,
            None,
            has_inline_parent,
        );
        let ResolvedMargins {
            margin,
            effective_margin_inline_start,
        } = solve_margins(
            containing_block,
            &pbm,
            containing_block_for_children.inline_size(),
            justify_self,
        );

        let start_margin_can_collapse_with_children =
            pbm.padding.block_start.is_zero() && pbm.border.block_start.is_zero();

        let mut clearance = None;
        let parent_containing_block_position_info = match sequential_layout_state {
            None => None,
            Some(ref mut sequential_layout_state) => {
                let clear = Clear::from_style_and_container_writing_mode(
                    style,
                    containing_block_writing_mode,
                );
                let mut block_start_margin = CollapsedMargin::new(margin.block_start);

                // The block start margin may collapse with content margins,
                // compute the resulting one in order to place floats correctly.
                // Only need to do this if the element isn't also collapsing with its parent,
                // otherwise we should have already included the margin in an ancestor.
                // Note this lookahead stops when finding a descendant whose `clear` isn't `none`
                // (since clearance prevents collapsing margins with the parent).
                // But then we have to decide whether to actually add clearance or not,
                // so look forward again regardless of `collapsible_with_parent_start_margin`.
                // TODO: This isn't completely right: if we don't add actual clearance,
                // the margin should have been included in the parent (or some ancestor).
                // The lookahead should stop for actual clearance, not just for `clear`.
                let collapsible_with_parent_start_margin = collapsible_with_parent_start_margin.expect(
                    "We should know whether we are collapsing the block start margin with the parent \
                    when laying out sequentially",
                ).0 && clear == Clear::None;
                if !collapsible_with_parent_start_margin && start_margin_can_collapse_with_children
                {
                    self.contents.find_block_margin_collapsing_with_parent(
                        layout_context,
                        &mut block_start_margin,
                        &containing_block_for_children,
                    );
                }

                // Introduce clearance if necessary.
                clearance = sequential_layout_state.calculate_clearance(clear, &block_start_margin);
                if clearance.is_some() {
                    sequential_layout_state.commit_margin();
                }
                sequential_layout_state.adjoin_assign(&block_start_margin);
                if !start_margin_can_collapse_with_children {
                    sequential_layout_state.commit_margin();
                }

                // NB: This will be a no-op if we're collapsing margins with our children since that
                // can only happen if we have no block-start padding and border.
                sequential_layout_state.advance_block_position(
                    pbm.padding.block_start +
                        pbm.border.block_start +
                        clearance.unwrap_or_else(Au::zero),
                );

                // We are about to lay out children. Update the offset between the block formatting
                // context and the containing block that we create for them. This offset is used to
                // ajust BFC relative coordinates to coordinates that are relative to our content box.
                // Our content box establishes the containing block for non-abspos children, including
                // floats.
                let inline_start = sequential_layout_state
                    .floats
                    .containing_block_info
                    .inline_start +
                    pbm.padding.inline_start +
                    pbm.border.inline_start +
                    effective_margin_inline_start;
                let new_cb_offsets = ContainingBlockPositionInfo {
                    block_start: sequential_layout_state.bfc_relative_block_position,
                    block_start_margins_not_collapsed: sequential_layout_state.current_margin,
                    inline_start,
                    inline_end: inline_start + containing_block_for_children.inline_size(),
                };
                Some(sequential_layout_state.replace_containing_block_position_info(new_cb_offsets))
            },
        };

        let is_anonymous = matches!(
            self.base.style.pseudo(),
            Some(PseudoElement::ServoAnonymousBox)
        );

        // https://drafts.csswg.org/css-sizing-4/#stretch-fit-sizing
        // > If this is a block axis size, and the element is in a Block Layout formatting context,
        // > and the parent element does not have a block-start border or padding and is not an
        // > independent formatting context, treat the element’s block-start margin as zero
        // > for the purpose of calculating this size. Do the same for the block-end margin.
        //
        // However, as resolved in https://github.com/w3c/csswg-drafts/issues/13260, we should
        // check the containing block instead of the parent. Note that anonymous blocks don't
        // establish a containing block.
        let ignore_block_margins_for_stretch = if is_anonymous {
            ignore_block_margins_for_stretch
        } else {
            LogicalSides1D::new(
                pbm.border.block_start.is_zero() && pbm.padding.block_start.is_zero(),
                pbm.border.block_end.is_zero() && pbm.padding.block_end.is_zero(),
            )
        };

        let flow_layout = self.contents.layout(
            layout_context,
            positioning_context,
            &containing_block_for_children,
            sequential_layout_state.as_deref_mut(),
            CollapsibleWithParentStartMargin(start_margin_can_collapse_with_children),
            ignore_block_margins_for_stretch,
            is_anonymous.then_some(containing_block.style),
        );
        let mut content_block_size = flow_layout.content_block_size;

        // Update margins.
        let mut block_margins_collapsed_with_children = CollapsedBlockMargins::from_margin(&margin);
        let mut collapsible_margins_in_children = flow_layout.collapsible_margins_in_children;
        if start_margin_can_collapse_with_children {
            block_margins_collapsed_with_children
                .start
                .adjoin_assign(&collapsible_margins_in_children.start);
            if collapsible_margins_in_children.collapsed_through {
                block_margins_collapsed_with_children
                    .start
                    .adjoin_assign(&std::mem::replace(
                        &mut collapsible_margins_in_children.end,
                        CollapsedMargin::zero(),
                    ));
            }
        }

        let collapsed_through = collapsible_margins_in_children.collapsed_through &&
            pbm.padding_border_sums.block.is_zero() &&
            tentative_block_size.definite_or_min().is_zero();
        block_margins_collapsed_with_children.collapsed_through = collapsed_through;

        let end_margin_has_zero_padding_border =
            pbm.padding.block_end.is_zero() && pbm.border.block_end.is_zero();
        if !end_margin_has_zero_padding_border {
            content_block_size += collapsible_margins_in_children.end.solve();
        }

        let block_size = block_sizes.resolve(
            LogicalAxis::Block,
            automatic_block_size,
            Au::zero,
            block_stretch_size,
            || content_block_size.into(),
            false, /* is_table */
            || {
                compute_ratio_dependent_block_size(
                    preferred_aspect_ratio,
                    containing_block_for_children.inline_size(),
                )
            },
        );

        // If the final block size is different than the intrinsic size of the contents,
        // then we can't actually collapse the end margins. This can happen due to min
        // or max block sizes, or due to `calc-size()` once we implement it.
        //
        // We also require `block-size` to have an intrinsic value, by checking whether
        // the containing block established for the contents has an indefinite block size.
        // However, even if `block-size: 0px` is extrinsic (so it would normally prevent
        // collapsing the end margin with children), it doesn't prevent the top and end
        // margins from collapsing through. If that happens, allow collapsing end margins.
        //
        // This is being discussed in https://github.com/w3c/csswg-drafts/issues/12218.
        // It would probably make more sense to check the definiteness of the containing
        // block in the logic above (when we check if there is some block-end padding or
        // border), or maybe drop the condition altogether. But for now, we match Blink.
        let end_margin_can_collapse_with_children = end_margin_has_zero_padding_border &&
            block_size == content_block_size &&
            (collapsed_through || !tentative_block_size.is_definite());
        if end_margin_can_collapse_with_children {
            block_margins_collapsed_with_children
                .end
                .adjoin_assign(&collapsible_margins_in_children.end);
        }

        if let Some(ref mut sequential_layout_state) = sequential_layout_state {
            // Now that we're done laying out our children, we can restore the
            // parent's containing block position information.
            sequential_layout_state.replace_containing_block_position_info(
                parent_containing_block_position_info.unwrap(),
            );

            // Account for padding and border. We also might have to readjust the
            // `bfc_relative_block_position` if it was different from the content size (i.e. was
            // non-`auto` and/or was affected by min/max block size).
            //
            // If this adjustment is positive, that means that a block size was specified, but
            // the content inside had a smaller block size. If this adjustment is negative, a
            // block size was specified, but the content inside overflowed this container in
            // the block direction. In that case, the ceiling for floats is effectively raised
            // as long as no floats in the overflowing content lowered it.
            sequential_layout_state.advance_block_position(
                block_size - content_block_size + pbm.padding.block_end + pbm.border.block_end,
            );

            if !end_margin_can_collapse_with_children {
                sequential_layout_state.commit_margin();
            }
            sequential_layout_state.adjoin_assign(&CollapsedMargin::new(margin.block_end));
        }

        let content_rect = LogicalRect {
            start_corner: LogicalVec2 {
                block: (pbm.padding.block_start +
                    pbm.border.block_start +
                    clearance.unwrap_or_else(Au::zero)),
                inline: pbm.padding.inline_start +
                    pbm.border.inline_start +
                    effective_margin_inline_start,
            },
            size: LogicalVec2 {
                block: block_size,
                inline: containing_block_for_children.inline_size(),
            },
        };

        let mut base_fragment_info = self.base.base_fragment_info;

        // An anonymous block doesn't establish a containing block for its contents. Therefore,
        // if its contents depend on block constraints, its block size (which is intrinsic) also
        // depends on block constraints.
        if depends_on_block_constraints ||
            (is_anonymous && flow_layout.depends_on_block_constraints)
        {
            base_fragment_info.flags.insert(
                FragmentFlags::SIZE_DEPENDS_ON_BLOCK_CONSTRAINTS_AND_CAN_BE_CHILD_OF_FLEX_ITEM,
            );
        }

        let flags = base_fragment_info.flags;
        let flow_baselines = flow_layout.baselines;
        let fragment = BoxFragment::new(
            base_fragment_info,
            style.clone(),
            flow_layout.fragments,
            content_rect.as_physical_deprecated(containing_block),
            PhysicalBoxSides::from_pbm(&pbm, margin, containing_block_writing_mode),
            flow_layout.specific_layout_info,
        )
        .with_baselines(flow_baselines)
        .with_block_level_layout_info(block_margins_collapsed_with_children, clearance);

        // Sanderling: only wrap non-float, non-collapsed-through `SameFormattingContextBlock`s
        // whose margin-collapse boundaries have block padding/border or an explicit block size
        // (and with `subtree_size >= 2` and `layout_root_failures < 2` backoff) as in-flow
        // `LayoutRoot`s. Speculative re-layout still verifies exact `CollapsedBlockMargins`.
        let root_inputs = (sequential_layout_state.is_none() &&
            !has_inline_parent &&
            !collapsed_through &&
            (!pbm.padding_border_sums.block.is_zero() || tentative_block_size.is_definite()) &&
            self.base.subtree_size() >= 2 &&
            self.base.layout_root_failures() < 2 &&
            self.can_be_in_flow_layout_root())
        .then(|| SameFormattingContextBlockLayoutRootInputs {
            containing_block_for_children_size: containing_block_for_children.size,
            preferred_aspect_ratio,
            block_sizes,
            automatic_block_size,
            block_stretch_size,
            tentative_block_size,
            pbm_padding_border_block_sum: pbm.padding_border_sums.block,
            start_margin_can_collapse_with_children,
            end_margin_has_zero_padding_border,
            margin_block_start: margin.block_start,
            margin_block_end: margin.block_end,
            child_ignore_block_margins_for_stretch: ignore_block_margins_for_stretch,
            establishes_cb_for_abs: style
                .establishes_containing_block_for_absolute_descendants(flags),
            establishes_cb_for_all: style.establishes_containing_block_for_all_descendants(flags),
            writing_mode: style.writing_mode,
            old_block_size: block_size,
            old_baselines: flow_baselines,
            old_collapsed_margins: block_margins_collapsed_with_children,
            old_cached_inline_content_size: None,
        });

        (WithLogicalRect::new(fragment, content_rect), root_inputs)
    }
}
