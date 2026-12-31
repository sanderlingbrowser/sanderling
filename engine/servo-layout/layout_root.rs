/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::Arc;
use std::sync::atomic::Ordering;

use app_units::Au;
use layout_api::LayoutDamage;
use malloc_size_of_derive::MallocSizeOf;
use script::layout_dom::ServoLayoutNode;
use servo_arc::Arc as ServoArc;
use servo_base::id::ScrollTreeNodeId;
use style::Zero;
use style::logical_geometry::{LogicalAxis, WritingMode};
use style::properties::ComputedValues;

use crate::cell::ArcRefCell;
use crate::containing_block::{
    ConstraintSpace, ContainingBlock, ContainingBlockSize, HasQuirkyBlockSize,
};
use crate::context::LayoutContext;
use crate::dom::{LayoutBox, NodeExt};
use crate::flexbox::FlexLevelBox;
use crate::flow::BlockLevelBox;
use crate::flow::inline::InlineItem;
use crate::formatting_contexts::{Baselines, IndependentFormattingContext};
use crate::fragment_tree::{
    BaseFragmentInfo, BoxFragment, BoxStyleFlags, Fragment, FragmentFlags, FragmentStatus,
    HoistedSharedFragment, PhysicalBoxSides,
};
use crate::geom::{LogicalVec2, PhysicalPoint};
use crate::layout_box_base::LayoutBoxBase;
use crate::positioned::{LayoutRootLayoutInputs, PositioningContext};
use crate::sizing::{InlineContentSizesResult, LazySize, Size, SizeConstraint, Sizes};
use crate::style_ext::{AspectRatio, ComputedValuesExt};
use crate::taffy::TaffyItemBoxInner;

/// Sanderling: outcome of attempting to speculatively re-lay out a [`LayoutRoot`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LayoutRootAttemptResult {
    Failed,
    Succeeded {
        /// Whether the existing `StackingContextTree` remains completely valid after installing
        /// the replacement fragment (no stacking context, spatial node, clip, or overflow
        /// topology changes occurred inside this root).
        sct_clean: bool,
        /// Whether `scrollable_overflow_for_parent()` did not change.
        overflow_for_parent_unchanged: bool,
    },
}

/// Sanderling: stored on `IndependentFormattingContext::layout_root_layout_inputs` whenever
/// the box produced a `Fragment::LayoutRoot` (either out-of-flow abspos/fixed or in-flow).
#[derive(Debug, MallocSizeOf)]
pub(crate) enum LayoutRootInputs {
    AbsPos(LayoutRootLayoutInputs),
    InFlow(InFlowLayoutRootInputs),
}

/// Sanderling: how an in-flow layout root's block size was constructed and whether its parent
/// depends on the raw intrinsic `content_block_size` or only the resolved block size.
#[derive(Clone, Debug)]
pub(crate) enum InFlowBlockSizePolicy {
    /// Block size was extrinsically fixed (`height: 120px` or fixed grid track) and the parent
    /// never measured intrinsic `content_block_size`. Internal `content_block_size` changes
    /// (for example inside `overflow: hidden`) do not invalidate the parent.
    ExtrinsicFixed(Au),
    /// Block size was fixed during final layout (e.g. stretched grid/flex item), but the parent
    /// also measured intrinsic `content_block_size`, so `new_layout.content_block_size` must match
    /// `old_content_block_size`.
    StretchedFixed {
        fixed: Au,
        old_content_block_size: Au,
    },
    /// Block size was resolved via `LazySize::new(...)` from `layout.content_block_size`.
    /// When `must_match_raw_content_block_size` is true (e.g. grid/flex item),
    /// `new_layout.content_block_size` must also match `old_content_block_size`.
    Deferred {
        sizes: Sizes,
        automatic_size: Size<Au>,
        stretch_size: Option<Au>,
        ratio_dependent_block_size: Option<Au>,
        old_content_block_size: Au,
        must_match_raw_content_block_size: bool,
    },
}

/// Sanderling: snapshot of `LayoutBoxBase::cached_inline_content_size` captured before damage
/// propagation clears it, used to verify intrinsic inline sizes did not change during
/// speculative in-flow `LayoutRoot` re-layout.
#[derive(Clone, Copy, Debug, MallocSizeOf)]
pub(crate) struct CachedInlineContentSizeSnapshot {
    pub maybe_quirky_block_size: SizeConstraint,
    pub has_quirky_block_size: HasQuirkyBlockSize,
    pub result: InlineContentSizesResult,
}

/// Sanderling: recorded inputs and external outputs for an in-flow
/// [`IndependentFormattingContext`] wrapped in `Fragment::LayoutRoot`, enabling speculative
/// in-place re-layout with exact output verification and clean fallback to full layout whenever
/// any parent-observable output changes.
#[derive(MallocSizeOf)]
pub(crate) struct InFlowLayoutRootInputs {
    pub containing_block_for_children_size: ContainingBlockSize,
    pub containing_block_size: ContainingBlockSize,
    #[conditional_malloc_size_of]
    pub containing_block_style: Option<ServoArc<ComputedValues>>,
    #[ignore_malloc_size_of = "Primitive value"]
    pub preferred_aspect_ratio: Option<AspectRatio>,
    #[ignore_malloc_size_of = "No heap allocations"]
    pub block_size_policy: InFlowBlockSizePolicy,
    pub establishes_cb_for_abs: bool,
    pub establishes_cb_for_all: bool,
    pub establishes_scroll_container: bool,
    #[ignore_malloc_size_of = "Primitive value"]
    pub writing_mode: WritingMode,
    pub store_baselines_on_fragment: bool,
    pub old_content_size: LogicalVec2<Au>,
    pub old_baselines: Baselines,
    pub old_depends_on_block_constraints: bool,
    pub old_cached_inline_content_size: Option<CachedInlineContentSizeSnapshot>,
}

impl std::fmt::Debug for InFlowLayoutRootInputs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InFlowLayoutRootInputs")
            .field(
                "containing_block_for_children_size",
                &self.containing_block_for_children_size,
            )
            .field("old_content_size", &self.old_content_size)
            .finish()
    }
}

impl InFlowLayoutRootInputs {
    /// Sanderling: speculatively re-lay out an in-flow [`IndependentFormattingContext`] and
    /// commit the replacement [`BoxFragment`] only if every parent-observable output is
    /// bit-identical to the original layout.
    pub(crate) fn layout(
        &self,
        layout_context: &LayoutContext,
        context: &IndependentFormattingContext,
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

        if !context.can_be_in_flow_layout_root() {
            return Err(());
        }
        if context.is_grid() && self.containing_block_style.is_none() {
            return Err(());
        }

        let style = context.style();
        let flags = old_box.base.flags;
        let layout_added_flags = FragmentFlags::IS_FLEX_OR_GRID_ITEM |
            FragmentFlags::SIZE_DEPENDS_ON_BLOCK_CONSTRAINTS_AND_CAN_BE_CHILD_OF_FLEX_ITEM;
        if old_box.base.tag != context.base.base_fragment_info.tag ||
            flags.difference(layout_added_flags).bits() !=
                context.base.base_fragment_info.flags.bits()
        {
            return Err(());
        }

        if style.writing_mode != self.writing_mode ||
            style.establishes_containing_block_for_absolute_descendants(flags) !=
                self.establishes_cb_for_abs ||
            style.establishes_containing_block_for_all_descendants(flags) !=
                self.establishes_cb_for_all ||
            style.establishes_scroll_container(flags) != self.establishes_scroll_container
        {
            return Err(());
        }

        // Step 1: If the previous layout queried intrinsic inline content sizes on this IFC
        // and its outer inline content sizes depend on its contents, recompute and verify
        // they are unchanged.
        // Sanderling: skip when `outer_inline_content_sizes_depend_on_content` is false
        // (e.g. extrinsic/fixed width), where content changes cannot alter outer inline sizes.
        if context
            .base
            .outer_inline_content_sizes_depend_on_content
            .load(Ordering::Relaxed) &&
            let Some(old_ics) = self.old_cached_inline_content_size
        {
            if old_ics.result.depends_on_block_constraints {
                return Err(());
            }
            let constraint_space = if old_ics.has_quirky_block_size.0 {
                ConstraintSpace::new_quirky(
                    old_ics.maybe_quirky_block_size,
                    style,
                    self.preferred_aspect_ratio,
                )
            } else {
                ConstraintSpace::new(
                    old_ics.maybe_quirky_block_size,
                    style,
                    self.preferred_aspect_ratio,
                )
            };
            let new_ics = context.inline_content_sizes(layout_context, &constraint_space);
            if new_ics.depends_on_block_constraints ||
                new_ics.sizes.min_content != old_ics.result.sizes.min_content ||
                new_ics.sizes.max_content != old_ics.result.sizes.max_content
            {
                return Err(());
            }
        }

        // Step 2: Re-lay out the IFC's contents under the exact saved constraints.
        let containing_block_for_children = ContainingBlock {
            size: self.containing_block_for_children_size.clone(),
            style,
        };
        let containing_block = ContainingBlock {
            size: self.containing_block_size.clone(),
            style: self.containing_block_style.as_deref().unwrap_or(&**style),
        };
        let lazy_block_size = match &self.block_size_policy {
            InFlowBlockSizePolicy::ExtrinsicFixed(fixed) |
            InFlowBlockSizePolicy::StretchedFixed { fixed, .. } => LazySize::from(*fixed),
            InFlowBlockSizePolicy::Deferred {
                sizes,
                automatic_size,
                stretch_size,
                ratio_dependent_block_size,
                ..
            } => LazySize::new(
                sizes,
                LogicalAxis::Block,
                *automatic_size,
                Au::zero,
                *stretch_size,
                false, /* is_table */
                *ratio_dependent_block_size,
            ),
        };

        let mut child_positioning_context = PositioningContext::default();
        let new_layout = context.layout(
            layout_context,
            &mut child_positioning_context,
            &containing_block_for_children,
            &containing_block,
            self.preferred_aspect_ratio,
            &lazy_block_size,
        );

        // Step 3: Verify every parent-observable output matches the original layout.
        let new_inline_size = new_layout
            .content_inline_size_for_table
            .unwrap_or(self.containing_block_for_children_size.inline_size);
        let new_block_size = lazy_block_size.resolve(|| new_layout.content_block_size);
        let new_content_size = LogicalVec2 {
            inline: new_inline_size,
            block: new_block_size,
        };

        if new_content_size != self.old_content_size {
            return Err(());
        }
        if new_layout.baselines != self.old_baselines {
            return Err(());
        }
        if new_layout.depends_on_block_constraints != self.old_depends_on_block_constraints {
            return Err(());
        }

        match &self.block_size_policy {
            InFlowBlockSizePolicy::ExtrinsicFixed(_) => {},
            InFlowBlockSizePolicy::StretchedFixed {
                old_content_block_size,
                ..
            } => {
                // Sanderling: speculative layout already ran with the exact saved
                // `Definite(fixed)` block constraint and verified content size, baselines,
                // and block-constraint dependence match.
                if new_layout.content_block_size != *old_content_block_size {
                    return Err(());
                }
            },
            InFlowBlockSizePolicy::Deferred {
                old_content_block_size,
                must_match_raw_content_block_size,
                ..
            } => {
                if *must_match_raw_content_block_size &&
                    new_layout.content_block_size != *old_content_block_size
                {
                    return Err(());
                }
            },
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
            new_layout.fragments,
            old_box.content_rect(),
            sides,
            new_layout.specific_layout_info,
        );
        if self.store_baselines_on_fragment {
            new_box_fragment = new_box_fragment.with_baselines(new_layout.baselines);
        }
        new_box_fragment.background_mode = old_box.background_mode.clone();
        new_box_fragment.block_level_layout_info = old_box.block_level_layout_info.clone();

        if self.establishes_cb_for_abs {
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
}

/// Sanderling: install a verified replacement in-flow `LayoutRoot` [`BoxFragment`] into its
/// shared handle. When `can_reuse_sct` is true and neither the old nor new subtree alters the
/// `StackingContextTree` topology (no stacking contexts/containers, reference frames, clips,
/// scroll/sticky nodes, placeholders, or parent-observable overflow changes), copies the
/// existing spatial/clip metadata and pre-warms cumulative origins on the new subtree so the
/// caller can skip rebuilding the full-page `StackingContextTree`.
pub(crate) fn commit_in_flow_layout_root_fragment(
    old_box: &Arc<BoxFragment>,
    new_box_fragment: BoxFragment,
    shared_fragment: &ArcRefCell<HoistedSharedFragment>,
    layout_generation: u64,
    can_reuse_sct: bool,
) -> LayoutRootAttemptResult {
    let new_box_fragment = new_box_fragment.into_arc();
    new_box_fragment.set_parent(old_box.parent());

    let sct_clean = can_reuse_sct &&
        try_reuse_sct_metadata(old_box, &new_box_fragment, layout_generation);
    if !sct_clean {
        clear_origin_generations_recursive(&new_box_fragment.children);
    }

    shared_fragment.borrow_mut().fragment = Some(Fragment::Box(new_box_fragment));
    LayoutRootAttemptResult::Succeeded {
        sct_clean,
        overflow_for_parent_unchanged: sct_clean,
    }
}

/// Sanderling: verify that replacing `old_box` with `new_box` leaves the existing
/// `StackingContextTree` completely valid, and if so, propagate spatial node IDs, clip/scroll
/// IDs, and cumulative parent content origins onto `new_box` and its descendants.
fn try_reuse_sct_metadata(
    old_box: &Arc<BoxFragment>,
    new_box: &Arc<BoxFragment>,
    layout_generation: u64,
) -> bool {
    let self_disqualifying = BoxStyleFlags::ESTABLISHES_SC |
        BoxStyleFlags::IS_STACKING_CONTAINER |
        BoxStyleFlags::IS_ABS_POS |
        BoxStyleFlags::IS_FIXED_POS |
        BoxStyleFlags::HAS_EFFECTIVE_TRANSFORM |
        BoxStyleFlags::HAS_PERSPECTIVE |
        BoxStyleFlags::IN_TOP_LAYER;

    if old_box.base.flags.contains(FragmentFlags::IS_COLLAPSED) ||
        new_box.base.flags.contains(FragmentFlags::IS_COLLAPSED)
    {
        return false;
    }

    let old_sf = old_box.ensure_style_flags();
    let new_sf = new_box.ensure_style_flags();
    if old_sf.intersects(self_disqualifying) || new_sf.intersects(self_disqualifying) {
        return false;
    }

    let Some(parent_spatial_node) = old_box.spatial_tree_node() else {
        return false;
    };
    if old_box.cumulative_origin_generation() != layout_generation {
        return false;
    }

    let old_has_non_vis_overflow = old_sf.contains(BoxStyleFlags::HAS_NON_VIS_OVERFLOW);
    let new_has_non_vis_overflow = new_sf.contains(BoxStyleFlags::HAS_NON_VIS_OVERFLOW);
    if old_has_non_vis_overflow != new_has_non_vis_overflow {
        return false;
    }

    let old_is_scroll_container = old_sf.contains(BoxStyleFlags::ESTABLISHES_SCROLL_CONTAINER);
    let new_is_scroll_container = new_sf.contains(BoxStyleFlags::ESTABLISHES_SCROLL_CONTAINER);
    if old_is_scroll_container != new_is_scroll_container {
        return false;
    }

    let (child_spatial_node, copied_clip_id, copied_scroll_id) = if !old_has_non_vis_overflow {
        if old_box.generated_clip_id().is_some() ||
            old_box.generated_scroll_tree_node_id().is_some()
        {
            return false;
        }
        if new_box.scrollable_overflow_for_parent() != old_box.scrollable_overflow_for_parent() {
            return false;
        }
        (parent_spatial_node, None, None)
    } else {
        // Sanderling: if the LayoutRoot's own style was repaired (for example `border-radius`
        // or `overflow-clip-margin`), rebuild SCT so `ClipStore` reflects any clip change.
        if old_box.base.status() == FragmentStatus::StyleChanged {
            return false;
        }
        let Some(clip_id) = old_box.generated_clip_id() else {
            return false;
        };
        if old_is_scroll_container {
            let Some(scroll_id) = old_box.generated_scroll_tree_node_id() else {
                return false;
            };
            if new_box.with_style().scrollable_overflow() !=
                old_box.with_style().scrollable_overflow()
            {
                return false;
            }
            (scroll_id, Some(clip_id), Some(scroll_id))
        } else {
            if old_box.generated_scroll_tree_node_id().is_some() {
                return false;
            }
            if new_box.scrollable_overflow_for_parent() != old_box.scrollable_overflow_for_parent()
            {
                return false;
            }
            (parent_spatial_node, Some(clip_id), None)
        }
    };

    if !fragments_are_sct_clean(&old_box.children) || !fragments_are_sct_clean(&new_box.children) {
        return false;
    }

    let old_cumulative_origin = old_box.cached_cumulative_parent_content_origin();
    new_box.spatial_tree_node.set(Some(parent_spatial_node));
    if let Some(clip_id) = copied_clip_id {
        new_box.set_generated_clip_id(clip_id);
    }
    if let Some(scroll_id) = copied_scroll_id {
        new_box.set_generated_scroll_tree_node_id(scroll_id);
    }
    new_box.set_cumulative_parent_content_origin(old_cumulative_origin, layout_generation);

    let child_origin = old_cumulative_origin + new_box.content_rect().origin.to_vector();
    propagate_sct_metadata(
        &new_box.children,
        child_origin,
        child_spatial_node,
        layout_generation,
    );
    true
}

/// Sanderling: verify that no fragment in `children` creates or references a stacking context,
/// stacking container, reference frame, clip, scroll/sticky node, or hoisted placeholder.
fn fragments_are_sct_clean(children: &[Fragment]) -> bool {
    let disqualifying = BoxStyleFlags::ESTABLISHES_SC |
        BoxStyleFlags::IS_STACKING_CONTAINER |
        BoxStyleFlags::IS_ABS_POS |
        BoxStyleFlags::IS_FIXED_POS |
        BoxStyleFlags::HAS_EFFECTIVE_TRANSFORM |
        BoxStyleFlags::HAS_PERSPECTIVE |
        BoxStyleFlags::HAS_NON_VIS_OVERFLOW |
        BoxStyleFlags::IN_TOP_LAYER;

    for child in children {
        match child {
            Fragment::Box(box_fragment) | Fragment::Float(box_fragment) => {
                if box_fragment.base.flags.contains(FragmentFlags::IS_COLLAPSED) ||
                    box_fragment.ensure_style_flags().intersects(disqualifying) ||
                    box_fragment.generated_clip_id().is_some() ||
                    box_fragment.generated_scroll_tree_node_id().is_some() ||
                    box_fragment.resolved_sticky_insets().is_some()
                {
                    return false;
                }
                if !fragments_are_sct_clean(&box_fragment.children) {
                    return false;
                }
            },
            Fragment::LayoutRoot(layout_root_fragment) => {
                let inner = layout_root_fragment.inner_box_fragment();
                if inner.base.flags.contains(FragmentFlags::IS_COLLAPSED) ||
                    inner.ensure_style_flags().intersects(disqualifying) ||
                    inner.generated_clip_id().is_some() ||
                    inner.generated_scroll_tree_node_id().is_some() ||
                    inner.resolved_sticky_insets().is_some()
                {
                    return false;
                }
                if !fragments_are_sct_clean(&inner.children) {
                    return false;
                }
            },
            Fragment::Positioning(positioning_fragment) => {
                if !fragments_are_sct_clean(&positioning_fragment.children) {
                    return false;
                }
            },
            Fragment::AbsoluteOrFixedPositionedPlaceholder(..) => return false,
            Fragment::Text(..) | Fragment::Image(..) | Fragment::IFrame(..) => {},
        }
    }
    true
}

/// Sanderling: populate `spatial_tree_node` and `cumulative_parent_content_origin` on a
/// clean-topology `LayoutRoot` replacement subtree, matching `StackingContextTree::new`.
fn propagate_sct_metadata(
    children: &[Fragment],
    parent_origin: PhysicalPoint<Au>,
    spatial_node: ScrollTreeNodeId,
    layout_generation: u64,
) {
    for child in children {
        match child {
            Fragment::Box(box_fragment) | Fragment::Float(box_fragment) => {
                box_fragment.spatial_tree_node.set(Some(spatial_node));
                box_fragment.set_cumulative_parent_content_origin(parent_origin, layout_generation);
                if !box_fragment.children.is_empty() {
                    let next_origin =
                        parent_origin + box_fragment.content_rect().origin.to_vector();
                    propagate_sct_metadata(
                        &box_fragment.children,
                        next_origin,
                        spatial_node,
                        layout_generation,
                    );
                }
            },
            Fragment::Positioning(positioning_fragment) => {
                positioning_fragment
                    .spatial_tree_node
                    .set(Some(spatial_node));
                positioning_fragment
                    .set_cumulative_parent_content_origin(parent_origin, layout_generation);
                if !positioning_fragment.children.is_empty() {
                    let next_origin =
                        parent_origin + positioning_fragment.base.rect().origin.to_vector();
                    propagate_sct_metadata(
                        &positioning_fragment.children,
                        next_origin,
                        spatial_node,
                        layout_generation,
                    );
                }
            },
            Fragment::LayoutRoot(layout_root_fragment) => {
                let inner = layout_root_fragment.inner_box_fragment();
                inner.spatial_tree_node.set(Some(spatial_node));
                inner.set_cumulative_parent_content_origin(parent_origin, layout_generation);
                if !inner.children.is_empty() {
                    let next_origin = parent_origin + inner.content_rect().origin.to_vector();
                    propagate_sct_metadata(
                        &inner.children,
                        next_origin,
                        spatial_node,
                        layout_generation,
                    );
                }
            },
            Fragment::AbsoluteOrFixedPositionedPlaceholder(..) |
            Fragment::Text(..) |
            Fragment::Image(..) |
            Fragment::IFrame(..) => {},
        }
    }
}

/// Sanderling: clear memoized `cumulative_origin_generation` on a newly installed `LayoutRoot`
/// fragment subtree so any reused cached child/grandchild whose position shifted inside the
/// `LayoutRoot` recomputes its cumulative origin lazily without bumping the page-wide
/// `layout_generation` (preserving cached origins on all clean fragments outside the root).
fn clear_origin_generations_recursive(children: &[Fragment]) {
    for child in children {
        match child {
            Fragment::Box(box_fragment) | Fragment::Float(box_fragment) => {
                if box_fragment.cumulative_origin_generation() != 0 {
                    box_fragment.set_cumulative_parent_content_origin(PhysicalPoint::zero(), 0);
                }
                clear_origin_generations_recursive(&box_fragment.children);
            },
            Fragment::Positioning(positioning_fragment) => {
                positioning_fragment
                    .set_cumulative_parent_content_origin(PhysicalPoint::zero(), 0);
                clear_origin_generations_recursive(&positioning_fragment.children);
            },
            Fragment::LayoutRoot(layout_root_fragment) => {
                let inner = layout_root_fragment.inner_box_fragment();
                if inner.cumulative_origin_generation() != 0 {
                    inner.set_cumulative_parent_content_origin(PhysicalPoint::zero(), 0);
                }
                clear_origin_generations_recursive(&inner.children);
            },
            Fragment::AbsoluteOrFixedPositionedPlaceholder(..) |
            Fragment::Text(..) |
            Fragment::Image(..) |
            Fragment::IFrame(..) => {},
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LayoutRootKind {
    AbsPos,
    InFlow,
    SameFormattingContextBlock,
}

fn with_in_flow_layout_root_ifc<T>(
    layout_box: &LayoutBox,
    callback: impl FnOnce(&IndependentFormattingContext) -> T,
) -> Option<T> {
    match layout_box {
        LayoutBox::BlockLevel(block_level) => match &*block_level.borrow() {
            BlockLevelBox::Independent(ifc) => Some(callback(ifc)),
            _ => None,
        },
        LayoutBox::FlexLevel(flex_level) => match &*flex_level.borrow() {
            FlexLevelBox::FlexItem(flex_item) => {
                Some(callback(&flex_item.independent_formatting_context))
            },
            _ => None,
        },
        LayoutBox::TaffyItemBox(taffy_item) => match &taffy_item.borrow().taffy_level_box {
            TaffyItemBoxInner::InFlowBox(ifc) => Some(callback(ifc)),
            _ => None,
        },
        _ => None,
    }
}

/// A data structure to track a layout root.
///
/// Layout roots are places in the fragment tree where fragment tree layout can start.
/// These are fragments that isolate fragment damage from their ancestors sufficiently
/// that their ancestors can be preserved from one fragment tree layout to the next.
/// Sanderling: includes both out-of-flow (abspos/fixed) layout roots without escaping
/// fixed-position fragments and in-flow `IndependentFormattingContext`s verified
/// speculatively against their previous external outputs.
///
/// During damage propagation, upward flowing fragment tree `Relayout` damage can be
/// converted into `DescendantCollectedAsLayoutRoot` damage. When an ancestor of a layout
/// root has fragment tree layout damage, `DescendantCollectedAsLayoutRoot` damage is
/// converted back into `Relayout` and propagated up to the next layout root or the root
/// of the DOM.
///
/// It's possible that upon laying out a layout root again, a new fixed position element
/// has started to escape from the layout root or an in-flow layout root's external size,
/// baselines, or intrinsic inline sizes changed. In that case, a full fragment tree layout
/// becomes necessary to rebuild the fragment properly.
pub(crate) struct LayoutRoot<'dom> {
    node: ServoLayoutNode<'dom>,
    kind: LayoutRootKind,
}

impl<'dom> TryFrom<ServoLayoutNode<'dom>> for LayoutRoot<'dom> {
    type Error = ();

    fn try_from(node: ServoLayoutNode<'dom>) -> Result<Self, Self::Error> {
        let Some(inner_layout_data) = node.inner_layout_data() else {
            return Err(());
        };
        let self_box = inner_layout_data.self_box.borrow();
        let Some(layout_box) = &*self_box else {
            return Err(());
        };

        if node.is_absolutely_positioned() {
            // Only accept previously known layout roots without fragmentation as compatible
            // layout roots.
            let is_abspos_layout_root = match layout_box {
                LayoutBox::BlockLevel(block_level) => match &*block_level.borrow() {
                    BlockLevelBox::OutOfFlowAbsolutelyPositionedBox(positioned_box) => {
                        let context = &positioned_box.borrow().context;
                        let fragments = context.base.fragments();
                        fragments.len() == 1 &&
                            matches!(fragments.first(), Some(Fragment::LayoutRoot(..))) &&
                            matches!(
                                context.layout_root_layout_inputs.borrow().as_deref(),
                                Some(LayoutRootInputs::AbsPos(_))
                            )
                    },
                    _ => false,
                },
                LayoutBox::InlineLevel(InlineItem::OutOfFlowAbsolutelyPositionedBox(
                    positioned_box,
                    _,
                )) => {
                    let context = &positioned_box.borrow().context;
                    let fragments = context.base.fragments();
                    fragments.len() == 1 &&
                        matches!(fragments.first(), Some(Fragment::LayoutRoot(..))) &&
                        matches!(
                            context.layout_root_layout_inputs.borrow().as_deref(),
                            Some(LayoutRootInputs::AbsPos(_))
                        )
                },
                LayoutBox::FlexLevel(flex_level_box) => match &*flex_level_box.borrow() {
                    FlexLevelBox::OutOfFlowAbsolutelyPositionedBox(positioned_box) => {
                        let context = &positioned_box.borrow().context;
                        let fragments = context.base.fragments();
                        fragments.len() == 1 &&
                            matches!(fragments.first(), Some(Fragment::LayoutRoot(..))) &&
                            matches!(
                                context.layout_root_layout_inputs.borrow().as_deref(),
                                Some(LayoutRootInputs::AbsPos(_))
                            )
                    },
                    _ => false,
                },
                LayoutBox::TaffyItemBox(taffy_item_box) => {
                    match &taffy_item_box.borrow().taffy_level_box {
                        TaffyItemBoxInner::OutOfFlowAbsolutelyPositionedBox(positioned_box) => {
                            let context = &positioned_box.borrow().context;
                            let fragments = context.base.fragments();
                            fragments.len() == 1 &&
                                matches!(fragments.first(), Some(Fragment::LayoutRoot(..))) &&
                                matches!(
                                    context.layout_root_layout_inputs.borrow().as_deref(),
                                    Some(LayoutRootInputs::AbsPos(_))
                                )
                        },
                        _ => false,
                    }
                },
                _ => false,
            };

            if !is_abspos_layout_root {
                return Err(());
            }

            return Ok(Self {
                node,
                kind: LayoutRootKind::AbsPos,
            });
        }

        // Sanderling: accept in-flow IndependentFormattingContext layout roots, unless
        // repeated recent speculative failures (`>= 2`) indicate this element mutates size often.
        let is_in_flow_layout_root = with_in_flow_layout_root_ifc(layout_box, |ifc| {
            if ifc.base.layout_root_failures() >= 2 {
                return false;
            }
            let fragments = ifc.base.fragments();
            fragments.len() == 1 &&
                matches!(fragments.first(), Some(Fragment::LayoutRoot(..))) &&
                matches!(
                    ifc.layout_root_layout_inputs.borrow().as_deref(),
                    Some(LayoutRootInputs::InFlow(_))
                )
        })
        .unwrap_or(false);

        if is_in_flow_layout_root {
            return Ok(Self {
                node,
                kind: LayoutRootKind::InFlow,
            });
        }

        // Sanderling: accept eligible in-flow `SameFormattingContextBlock` layout roots
        // with `layout_root_failures() < 2` backoff.
        let is_sfcb_layout_root = match layout_box {
            LayoutBox::BlockLevel(block_level) => match &*block_level.borrow() {
                BlockLevelBox::SameFormattingContextBlock(block) => {
                    if block.base.layout_root_failures() >= 2 {
                        false
                    } else {
                        let fragments = block.base.fragments();
                        fragments.len() == 1 &&
                            matches!(fragments.first(), Some(Fragment::LayoutRoot(..))) &&
                            block.layout_root_inputs.borrow().is_some()
                    }
                },
                _ => false,
            },
            _ => false,
        };

        if !is_sfcb_layout_root {
            return Err(());
        }

        Ok(Self {
            node,
            kind: LayoutRootKind::SameFormattingContextBlock,
        })
    }
}

impl<'dom> LayoutRoot<'dom> {
    /// Sanderling: whether this layout root can absorb `on_element` damage (without parent
    /// relayout) rather than propagating `Relayout` to ancestors.
    pub(crate) fn can_collect_with_element_damage(&self, on_element: LayoutDamage) -> bool {
        match self.kind {
            LayoutRootKind::AbsPos => !on_element.contains(LayoutDamage::BoxDamage),
            LayoutRootKind::InFlow | LayoutRootKind::SameFormattingContextBlock => {
                !on_element.contains(LayoutDamage::BoxDamage) &&
                    !on_element.contains(LayoutDamage::Relayout)
            },
        }
    }

    /// Sanderling: whether `rebuild_box_tree_from_independent_formatting_context` can rebuild
    /// this layout root's internal box tree in-place (`SameFormattingContextBlock` cannot).
    pub(crate) fn supports_in_place_rebuild(&self) -> bool {
        self.kind != LayoutRootKind::SameFormattingContextBlock
    }

    /// Sanderling: snapshot `cached_inline_content_size` into in-flow layout root inputs before
    /// damage propagation clears it so speculative re-layout can verify it unchanged.
    pub(crate) fn snapshot_inline_content_size(&self) {
        if self.kind == LayoutRootKind::AbsPos {
            return;
        }
        let Some(inner_layout_data) = self.node.inner_layout_data() else {
            return;
        };
        let self_box = inner_layout_data.self_box.borrow();
        let Some(layout_box) = &*self_box else {
            return;
        };
        match self.kind {
            LayoutRootKind::InFlow => {
                with_in_flow_layout_root_ifc(layout_box, |ifc| {
                    let snapshot = ifc.base.cached_inline_content_size.borrow().as_deref().map(
                        |&(maybe_quirky_block_size, has_quirky_block_size, result)| {
                            CachedInlineContentSizeSnapshot {
                                maybe_quirky_block_size,
                                has_quirky_block_size,
                                result,
                            }
                        },
                    );
                    if let Some(LayoutRootInputs::InFlow(inputs)) =
                        ifc.layout_root_layout_inputs.borrow_mut().as_deref_mut()
                    {
                        inputs.old_cached_inline_content_size = snapshot;
                    }
                });
            },
            LayoutRootKind::SameFormattingContextBlock => {
                if let LayoutBox::BlockLevel(block_level) = layout_box &&
                    let BlockLevelBox::SameFormattingContextBlock(block) = &*block_level.borrow()
                {
                    let snapshot =
                        block
                            .base
                            .cached_inline_content_size
                            .borrow()
                            .as_deref()
                            .map(
                                |&(maybe_quirky_block_size, has_quirky_block_size, result)| {
                                    CachedInlineContentSizeSnapshot {
                                        maybe_quirky_block_size,
                                        has_quirky_block_size,
                                        result,
                                    }
                                },
                            );
                    if let Some(inputs) = block.layout_root_inputs.borrow_mut().as_deref_mut() {
                        inputs.old_cached_inline_content_size = snapshot;
                    }
                }
            },
            LayoutRootKind::AbsPos => {},
        }
    }

    /// Sanderling: snapshot inline content sizes and save the existing `Fragment::LayoutRoot`
    /// handle before rebuilding the IFC's internal box tree in-place.
    pub(crate) fn prepare_for_in_place_rebuild(self) -> Option<(Self, Fragment)> {
        self.snapshot_inline_content_size();
        let saved_fragment = self
            .node
            .with_layout_box_base(|base| {
                let fragments = base.fragments();
                if fragments.len() == 1 &&
                    matches!(fragments.first(), Some(Fragment::LayoutRoot(..)))
                {
                    fragments.first().cloned()
                } else {
                    None
                }
            })
            .flatten()?;
        Some((self, saved_fragment))
    }

    /// Sanderling: restore the preserved `Fragment::LayoutRoot` handle after an in-place
    /// internal box tree rebuild, keeping its style synchronized with `base.style`.
    pub(crate) fn restore_after_in_place_rebuild(&self, saved_fragment: Fragment) {
        self.node.with_layout_box_base(|base| {
            saved_fragment.repair_style(&base.style);
            base.set_fragment(saved_fragment);
            base.mark_fragments_as_descendants_changed();
        });
    }

    /// Sanderling: whether this layout root is an in-flow scroll container whose
    /// `scrollable_overflow_for_parent()` depends only on its own border box (so internal
    /// updates that keep its outer size unchanged cannot alter ancestor or document overflow).
    pub(crate) fn isolates_scrollable_overflow(&self) -> bool {
        if self.kind != LayoutRootKind::InFlow {
            return false;
        }
        let Some(inner_layout_data) = self.node.inner_layout_data() else {
            return false;
        };
        let self_box = inner_layout_data.self_box.borrow();
        let Some(layout_box) = &*self_box else {
            return false;
        };
        with_in_flow_layout_root_ifc(layout_box, |ifc| {
            matches!(
                ifc.layout_root_layout_inputs.borrow().as_deref(),
                Some(LayoutRootInputs::InFlow(inputs)) if inputs.establishes_scroll_container
            )
        })
        .unwrap_or(false)
    }

    /// Sanderling: clear cached layout and inline content sizes on box-tree ancestors
    /// (including anonymous boxes) strictly between this discarded layout root and `stop_at`.
    pub(crate) fn forget_box_tree_ancestors_up_to(&self, stop_at: ServoLayoutNode<'dom>) {
        let stop_ptr = stop_at.with_layout_box_base(|base| std::ptr::from_ref(base) as usize);
        let mut current_box = self
            .node
            .with_layout_box_base(LayoutBoxBase::parent_box)
            .flatten();
        while let Some(layout_box) = current_box {
            current_box = layout_box
                .with_base(|base| {
                    if stop_ptr == Some(std::ptr::from_ref(base) as usize) {
                        None
                    } else {
                        base.forget_layout();
                        base.parent_box()
                    }
                })
                .flatten();
        }
    }

    pub(crate) fn try_layout(
        &self,
        layout_context: &LayoutContext,
        layout_generation: u64,
        can_reuse_sct: bool,
    ) -> LayoutRootAttemptResult {
        let Some(inner_layout_data) = self.node.inner_layout_data() else {
            return LayoutRootAttemptResult::Failed;
        };
        let layout_box = inner_layout_data.self_box.clone();
        drop(inner_layout_data);

        let layout_box = layout_box.borrow();
        let Some(layout_box) = &*layout_box else {
            return LayoutRootAttemptResult::Failed;
        };

        match self.kind {
            LayoutRootKind::AbsPos => {
                let positioned_box = match layout_box {
                    LayoutBox::BlockLevel(block_level) => match &*block_level.borrow() {
                        BlockLevelBox::OutOfFlowAbsolutelyPositionedBox(positioned_box) => {
                            positioned_box.clone()
                        },
                        _ => return LayoutRootAttemptResult::Failed,
                    },
                    LayoutBox::InlineLevel(InlineItem::OutOfFlowAbsolutelyPositionedBox(
                        positioned_box,
                        _,
                    )) => positioned_box.clone(),
                    LayoutBox::FlexLevel(flex_level_box) => match &*flex_level_box.borrow() {
                        FlexLevelBox::OutOfFlowAbsolutelyPositionedBox(positioned_box) => {
                            positioned_box.clone()
                        },
                        _ => return LayoutRootAttemptResult::Failed,
                    },
                    LayoutBox::TaffyItemBox(taffy_item_box) => {
                        match &taffy_item_box.borrow().taffy_level_box {
                            TaffyItemBoxInner::OutOfFlowAbsolutelyPositionedBox(positioned_box) => {
                                positioned_box.clone()
                            },
                            _ => return LayoutRootAttemptResult::Failed,
                        }
                    },
                    _ => return LayoutRootAttemptResult::Failed,
                };

                let positioned_box = positioned_box.borrow();
                let formatting_context = &positioned_box.context;
                let shared_fragment = {
                    let fragments = formatting_context.base.fragments();
                    let Some(Fragment::LayoutRoot(layout_root_fragment)) = fragments.first() else {
                        return LayoutRootAttemptResult::Failed;
                    };
                    layout_root_fragment.fragment.clone()
                };

                let layout_inputs = formatting_context.layout_root_layout_inputs.borrow();
                let Some(LayoutRootInputs::AbsPos(layout_inputs)) = layout_inputs.as_deref() else {
                    return LayoutRootAttemptResult::Failed;
                };

                // If an `Err` is returned here, that means that this layout root is no longer
                // a viable layout root and a full fragment tree layout is necessary.
                let ok = layout_inputs
                    .layout(layout_context, formatting_context, &shared_fragment)
                    .is_ok();
                if ok {
                    let new_box = match shared_fragment.borrow().fragment.as_ref() {
                        Some(Fragment::Box(new_box)) => Some(new_box.clone()),
                        _ => None,
                    };
                    if let Some(new_box) = new_box {
                        clear_origin_generations_recursive(&new_box.children);
                    }
                    // Sanderling: abspos/fixed boxes establish a StackingContext/StackingContainer
                    // whose `StackingContextFragments::Fragment` holds the old `Arc<BoxFragment>`,
                    // so always rebuild `StackingContextTree` for `AbsPos` layout roots.
                    LayoutRootAttemptResult::Succeeded {
                        sct_clean: false,
                        overflow_for_parent_unchanged: false,
                    }
                } else {
                    LayoutRootAttemptResult::Failed
                }
            },
            LayoutRootKind::InFlow => {
                with_in_flow_layout_root_ifc(layout_box, |formatting_context| {
                    let shared_fragment = {
                        let fragments = formatting_context.base.fragments();
                        let Some(Fragment::LayoutRoot(layout_root_fragment)) = fragments.first()
                        else {
                            return LayoutRootAttemptResult::Failed;
                        };
                        layout_root_fragment.fragment.clone()
                    };

                    let layout_inputs = formatting_context.layout_root_layout_inputs.borrow();
                    let Some(LayoutRootInputs::InFlow(layout_inputs)) = layout_inputs.as_deref()
                    else {
                        return LayoutRootAttemptResult::Failed;
                    };

                    match layout_inputs.layout(
                        layout_context,
                        formatting_context,
                        &shared_fragment,
                        layout_generation,
                        can_reuse_sct,
                    ) {
                        Ok(result) => {
                            formatting_context.base.reset_layout_root_failures();
                            result
                        },
                        Err(()) => {
                            formatting_context.base.record_layout_root_failure();
                            LayoutRootAttemptResult::Failed
                        },
                    }
                })
                .unwrap_or(LayoutRootAttemptResult::Failed)
            },
            LayoutRootKind::SameFormattingContextBlock => {
                let LayoutBox::BlockLevel(block_level) = layout_box else {
                    return LayoutRootAttemptResult::Failed;
                };
                let block_level = block_level.borrow();
                let BlockLevelBox::SameFormattingContextBlock(block) = &*block_level else {
                    return LayoutRootAttemptResult::Failed;
                };
                let shared_fragment = {
                    let fragments = block.base.fragments();
                    let Some(Fragment::LayoutRoot(layout_root_fragment)) = fragments.first() else {
                        return LayoutRootAttemptResult::Failed;
                    };
                    layout_root_fragment.fragment.clone()
                };

                let layout_inputs = block.layout_root_inputs.borrow();
                let Some(layout_inputs) = layout_inputs.as_deref() else {
                    return LayoutRootAttemptResult::Failed;
                };

                match block.layout_as_in_flow_layout_root(
                    layout_inputs,
                    layout_context,
                    &shared_fragment,
                    layout_generation,
                    can_reuse_sct,
                ) {
                    Ok(result) => {
                        block.base.reset_layout_root_failures();
                        result
                    },
                    Err(()) => {
                        block.base.record_layout_root_failure();
                        LayoutRootAttemptResult::Failed
                    },
                }
            },
        }
    }

    pub(crate) fn handle_failed_layout_root_layout(&self) {
        self.node
            .clear_fragments_and_dirty_fragment_caches_recursively();
        self.node
            .with_layout_box_base_including_pseudos(LayoutBoxBase::forget_layout);

        // Sanderling: also forget layout and inline-content-size caches along the box-tree
        // ancestor chain (including anonymous boxes that have no DOM node) so fallback full
        // layout never reuses a stale ancestor cache.
        let mut current_box = self
            .node
            .with_layout_box_base(LayoutBoxBase::parent_box)
            .flatten();
        while let Some(layout_box) = current_box {
            current_box = layout_box
                .with_base(|base| {
                    base.forget_layout();
                    base.parent_box()
                })
                .flatten();
        }
    }

    pub(crate) fn node(&self) -> ServoLayoutNode<'dom> {
        self.node
    }
}
