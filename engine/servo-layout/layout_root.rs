/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::atomic::{AtomicU8, Ordering};

use app_units::Au;
use layout_api::LayoutDamage;
use malloc_size_of_derive::MallocSizeOf;
use script::layout_dom::ServoLayoutNode;
use servo_arc::Arc as ServoArc;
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
    BaseFragmentInfo, BoxFragment, Fragment, FragmentFlags, HoistedSharedFragment,
    PhysicalBoxSides,
};
use crate::geom::LogicalVec2;
use crate::layout_box_base::LayoutBoxBase;
use crate::positioned::{LayoutRootLayoutInputs, PositioningContext};
use crate::sizing::{
    InlineContentSizesResult, LazySize, RatioDependentBlockSize, Size, SizeConstraint, Sizes,
};
use crate::style_ext::{AspectRatio, ComputedValuesExt};
use crate::taffy::TaffyItemBoxInner;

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
        ratio_dependent_block_size: Option<RatioDependentBlockSize>,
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

/// Sanderling: whether it is worth trying to lay out an in-flow layout root alone. If its size
/// changes with its contents, each attempt is for nothing, and everything is laid out after it. So
/// after each failure in a row, twice as many changes go by without an attempt.
#[derive(Debug, Default, MallocSizeOf)]
pub(crate) struct LayoutRootAttempts {
    failures: AtomicU8,
    to_skip: AtomicU8,
}

impl LayoutRootAttempts {
    /// At most 63 changes go by without an attempt. In boxes in boxes, each has its own attempts.
    const MOST_FAILURES: u8 = 6;

    /// Whether changes go by without an attempt now. The box needs nothing for an attempt then, which
    /// makes laying it out cheaper.
    pub(crate) fn are_paused(&self) -> bool {
        self.to_skip.load(Ordering::Relaxed) != 0
    }

    /// Call this once for each change.
    fn should_try(&self) -> bool {
        let to_skip = self.to_skip.load(Ordering::Relaxed);
        self.to_skip
            .store(to_skip.saturating_sub(1), Ordering::Relaxed);
        to_skip == 0
    }

    fn note(&self, has_worked: bool) {
        let failures = if has_worked {
            0
        } else {
            (self.failures.load(Ordering::Relaxed) + 1).min(Self::MOST_FAILURES)
        };
        self.failures.store(failures, Ordering::Relaxed);
        self.to_skip.store((1 << failures) - 1, Ordering::Relaxed);
    }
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
    ) -> Result<(), ()> {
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

        // Step 1: If the previous layout queried intrinsic inline content sizes on this IFC,
        // recompute and verify they are unchanged.
        if let Some(old_ics) = self.old_cached_inline_content_size {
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

        // Sanderling: what the contents ask for, if the layout below only gives the height of the box.
        let asked_block_size = (matches!(
            self.block_size_policy,
            InFlowBlockSizePolicy::StretchedFixed { .. }
        ) && self
            .containing_block_for_children_size
            .maybe_quirky_block_size ==
            SizeConstraint::default())
        .then(|| {
            context.reports_used_block_size().then(|| {
                context.content_block_size_under_default_constraint(
                    layout_context,
                    &mut PositioningContext::default(),
                    self.containing_block_for_children_size.inline_size,
                    &containing_block,
                    self.preferred_aspect_ratio,
                    &LazySize::intrinsic(),
                )
            })
        })
        .flatten();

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
                if asked_block_size.unwrap_or(new_layout.content_block_size) !=
                    *old_content_block_size ||
                    (new_layout.depends_on_block_constraints &&
                        self.containing_block_for_children_size
                            .maybe_quirky_block_size !=
                            SizeConstraint::default())
                {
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

        let new_box_fragment = new_box_fragment.into_arc();
        new_box_fragment.set_parent(old_box.parent());
        shared_fragment.borrow_mut().fragment = Some(Fragment::Box(new_box_fragment));
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LayoutRootKind {
    AbsPos,
    InFlow,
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

        // Sanderling: accept in-flow IndependentFormattingContext layout roots.
        let is_in_flow_layout_root = with_in_flow_layout_root_ifc(layout_box, |ifc| {
            let fragments = ifc.base.fragments();
            let is_layout_root = fragments.len() == 1 &&
                matches!(fragments.first(), Some(Fragment::LayoutRoot(..))) &&
                matches!(
                    ifc.layout_root_layout_inputs.borrow().as_deref(),
                    Some(LayoutRootInputs::InFlow(_))
                );
            // While attempts are paused, this is no layout root, but the change counts. Once the
            // pause is over, the layout for this change makes it a layout root again.
            if !is_layout_root {
                ifc.layout_root_attempts.should_try();
            }
            is_layout_root
        })
        .unwrap_or(false);

        if !is_in_flow_layout_root {
            return Err(());
        }

        Ok(Self {
            node,
            kind: LayoutRootKind::InFlow,
        })
    }
}

impl<'dom> LayoutRoot<'dom> {
    fn with_in_flow_context<T>(
        &self,
        callback: impl FnOnce(&IndependentFormattingContext) -> T,
    ) -> Option<T> {
        let inner_layout_data = self.node.inner_layout_data()?;
        let self_box = inner_layout_data.self_box.borrow();
        with_in_flow_layout_root_ifc(self_box.as_ref()?, callback)
    }

    /// Sanderling: whether this layout root can absorb `on_element` damage (without parent
    /// relayout) rather than propagating `Relayout` to ancestors. Call this once for each change.
    pub(crate) fn can_collect_with_element_damage(&self, on_element: LayoutDamage) -> bool {
        match self.kind {
            LayoutRootKind::AbsPos => !on_element.contains(LayoutDamage::BoxDamage),
            LayoutRootKind::InFlow => {
                !on_element.contains(LayoutDamage::BoxDamage) &&
                    !on_element.contains(LayoutDamage::Relayout) &&
                    self.with_in_flow_context(|ifc| ifc.layout_root_attempts.should_try())
                        .unwrap_or(false)
            },
        }
    }

    /// Sanderling: snapshot `cached_inline_content_size` into `InFlowLayoutRootInputs` before
    /// damage propagation clears it so speculative re-layout can verify it unchanged.
    pub(crate) fn snapshot_inline_content_size(&self) {
        if self.kind != LayoutRootKind::InFlow {
            return;
        }
        let Some(inner_layout_data) = self.node.inner_layout_data() else {
            return;
        };
        let self_box = inner_layout_data.self_box.borrow();
        let Some(layout_box) = &*self_box else {
            return;
        };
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
                // An earlier change below this box may have cleared the size without laying the box
                // out again. Then the size that its parent used is the one noted before.
                if snapshot.is_some() {
                    inputs.old_cached_inline_content_size = snapshot;
                }
            }
        });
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

    pub(crate) fn try_layout(&self, layout_context: &LayoutContext) -> bool {
        let Some(inner_layout_data) = self.node.inner_layout_data() else {
            return false;
        };
        let layout_box = inner_layout_data.self_box.clone();
        drop(inner_layout_data);

        let layout_box = layout_box.borrow();
        let Some(layout_box) = &*layout_box else {
            return false;
        };

        match self.kind {
            LayoutRootKind::AbsPos => {
                let positioned_box = match layout_box {
                    LayoutBox::BlockLevel(block_level) => match &*block_level.borrow() {
                        BlockLevelBox::OutOfFlowAbsolutelyPositionedBox(positioned_box) => {
                            positioned_box.clone()
                        },
                        _ => return false,
                    },
                    LayoutBox::InlineLevel(InlineItem::OutOfFlowAbsolutelyPositionedBox(
                        positioned_box,
                        _,
                    )) => positioned_box.clone(),
                    LayoutBox::FlexLevel(flex_level_box) => match &*flex_level_box.borrow() {
                        FlexLevelBox::OutOfFlowAbsolutelyPositionedBox(positioned_box) => {
                            positioned_box.clone()
                        },
                        _ => return false,
                    },
                    LayoutBox::TaffyItemBox(taffy_item_box) => {
                        match &taffy_item_box.borrow().taffy_level_box {
                            TaffyItemBoxInner::OutOfFlowAbsolutelyPositionedBox(positioned_box) => {
                                positioned_box.clone()
                            },
                            _ => return false,
                        }
                    },
                    _ => return false,
                };

                let positioned_box = positioned_box.borrow();
                let formatting_context = &positioned_box.context;
                let shared_fragment = {
                    let fragments = formatting_context.base.fragments();
                    let Some(Fragment::LayoutRoot(layout_root_fragment)) = fragments.first() else {
                        return false;
                    };
                    layout_root_fragment.fragment.clone()
                };

                let layout_inputs = formatting_context.layout_root_layout_inputs.borrow();
                let Some(LayoutRootInputs::AbsPos(layout_inputs)) = layout_inputs.as_deref() else {
                    return false;
                };

                // If an `Err` is returned here, that means that this layout root is no longer
                // a viable layout root and a full fragment tree layout is necessary.
                layout_inputs
                    .layout(layout_context, formatting_context, &shared_fragment)
                    .is_ok()
            },
            LayoutRootKind::InFlow => {
                with_in_flow_layout_root_ifc(layout_box, |formatting_context| {
                    let shared_fragment = {
                        let fragments = formatting_context.base.fragments();
                        let Some(Fragment::LayoutRoot(layout_root_fragment)) = fragments.first()
                        else {
                            return false;
                        };
                        layout_root_fragment.fragment.clone()
                    };

                    let layout_inputs = formatting_context.layout_root_layout_inputs.borrow();
                    let Some(LayoutRootInputs::InFlow(layout_inputs)) = layout_inputs.as_deref()
                    else {
                        return false;
                    };

                    let has_worked = layout_inputs
                        .layout(layout_context, formatting_context, &shared_fragment)
                        .is_ok();
                    formatting_context.layout_root_attempts.note(has_worked);
                    has_worked
                })
                .unwrap_or(false)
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
