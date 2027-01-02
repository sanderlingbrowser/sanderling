/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, LazyCell};
use std::cmp::Ordering;

use app_units::{Au, MAX_AU};
use atomic_refcell::AtomicRef;
use itertools::izip;
use rayon::iter::{
    IndexedParallelIterator, IntoParallelIterator, IntoParallelRefIterator,
    IntoParallelRefMutIterator, ParallelDrainRange, ParallelIterator,
};
use servo_arc::Arc as ServoArc;
use style::Zero;
use style::computed_values::position::T as Position;
use style::logical_geometry::{LogicalAxis, WritingMode};
use style::properties::ComputedValues;
use style::properties::longhands::align_items::computed_value::T as AlignItems;
use style::properties::longhands::box_sizing::computed_value::T as BoxSizing;
use style::properties::longhands::flex_wrap::computed_value::T as FlexWrap;
use style::values::computed::{LengthPercentage, NonNegativeLengthPercentage};
use style::values::generics::flex::GenericFlexBasis as FlexBasis;
use style::values::generics::length::LengthPercentageOrNormal;
use style::values::specified::align::AlignFlags;

use super::geom::{FlexAxis, FlexRelativeRect, FlexRelativeSides, FlexRelativeVec2};
use super::{FlexContainer, FlexContainerConfig, FlexItemBox, FlexLevelBox};
use crate::cell::ArcRefCell;
use crate::containing_block::{
    ConstraintSpace, ContainingBlock, ContainingBlockSize, IndefiniteContainingBlock,
};
use crate::context::LayoutContext;
use crate::dom::WeakLayoutBox;
use crate::formatting_contexts::Baselines;
use crate::fragment_tree::{
    BoxFragment, CollapsedBlockMargins, Fragment, FragmentAndLogicalRect, FragmentChildren,
    FragmentFlags, LayoutRootFragment, PhysicalBoxSides, SpecificLayoutInfo,
};
use crate::geom::{AuOrAuto, LogicalRect, LogicalSides, LogicalVec2, starts_at_same_side};
use crate::layout_box_base::{
    BlockSizeDependence, IndependentFormattingContextLayoutResult, note_layout_for_sizes,
    record_last_layout_block_size_dependence,
};
use crate::layout_root::{InFlowBlockSizePolicy, InFlowLayoutRootInputs, LayoutRootInputs};
use crate::positioned::{
    AbsolutelyPositionedBox, PositioningContext, PositioningContextLength, StaticPositionRect,
    relative_adjustement,
};
use crate::sizing::{
    ComputeInlineContentSizes, ContentSizes, InlineContentSizesResult,
    LazySize, RatioDependentBlockSize, Size, SizeConstraint, Sizes, compute_ratio_dependent_block_size,
};
use crate::style_ext::{AspectRatio, Clamp, ComputedValuesExt, ContentBoxSizesAndPBM, LayoutStyle};

/// Layout parameters and intermediate results about a flex container,
/// grouped to avoid passing around many parameters
struct FlexContext<'a> {
    config: FlexContainerConfig,
    layout_context: &'a LayoutContext<'a>,
    containing_block: &'a ContainingBlock<'a>, // For items
    container_style: &'a ServoArc<ComputedValues>,
    container_inner_size_constraint: FlexRelativeVec2<SizeConstraint>,
}

/// A flex item with some intermediate results
struct FlexItem<'a> {
    box_: &'a FlexItemBox,

    /// The preferred, min and max inner cross sizes.
    content_cross_sizes: Sizes,

    padding: FlexRelativeSides<Au>,
    border: FlexRelativeSides<Au>,
    margin: FlexRelativeSides<AuOrAuto>,

    /// Sum of padding, border, and margin (with `auto` assumed to be zero) in each axis.
    /// This is the difference between an outer and inner size.
    pbm_auto_is_zero: FlexRelativeVec2<Au>,

    /// <https://drafts.csswg.org/css-flexbox/#algo-main-item>
    flex_base_size: Au,

    /// Whether the [`Self::flex_base_size`] comes from a definite `flex-basis`.
    /// If false and the container main size is also indefinite, percentages in the item's
    /// content that resolve against its main size should be indefinite.
    flex_base_size_is_definite: bool,

    /// <https://drafts.csswg.org/css-flexbox/#algo-main-item>
    hypothetical_main_size: Au,

    /// The used min main size of the flex item.
    /// <https://drafts.csswg.org/css-flexbox/#min-main-size-property>
    content_min_main_size: Au,

    /// The used max main size of the flex item.
    /// <https://drafts.csswg.org/css-flexbox/#max-main-size-property>
    content_max_main_size: Option<Au>,

    /// This is `align-self`, defaulting to `align-items` if `auto`
    align_self: AlignItems,

    /// Whether or not the size of this [`FlexItem`] depends on its block constraints.
    depends_on_block_constraints: bool,

    /// Sanderling: whether the main size property is a length.
    has_main_size: bool,

    /// <https://drafts.csswg.org/css-sizing-4/#preferred-aspect-ratio>
    preferred_aspect_ratio: Option<AspectRatio>,

    /// The automatic size in the cross axis.
    /// <https://drafts.csswg.org/css-sizing-3/#automatic-size>
    automatic_cross_size: Size<Au>,
    automatic_cross_size_for_intrinsic_sizing: Size<Au>,
}

/// Child of a FlexContainer. Can either be absolutely positioned, or not. If not,
/// a placeholder is used and flex content is stored outside of this enum.
enum FlexContent {
    AbsolutelyPositionedBox(ArcRefCell<AbsolutelyPositionedBox>),
    FlexItemPlaceholder,
}

/// Return type of `FlexItem::layout`
struct FlexItemLayoutResult {
    hypothetical_cross_size: Au,
    fragments: FragmentChildren,
    positioning_context: PositioningContext,

    /// Baselines from the item’s content, relative to the item’s margin box.
    /// Used only for baseline propagation to parent layout contexts.
    content_baselines_for_parent_relative_to_margin_box: Baselines,

    /// This is the single baseline this item uses for flex alignment.
    /// Either the first or the last baseline or None, depending on ‘align-self’.
    flex_alignment_baseline_relative_to_margin_box: Option<Au>,

    // The content size of this layout in the block axis. This is known before layout
    // for replaced elements, but for non-replaced it's only known after layout.
    content_block_size: Au,

    // The containing block size used to generate this layout.
    containing_block_size: ContainingBlockSize,

    // Whether or not this layout depended on block constraints.
    depends_on_block_constraints: bool,

    /// Sanderling: how this layout depends on them, if it does.
    block_size_dependence: BlockSizeDependence,

    // The specific layout info that this flex item had.
    specific_layout_info: Option<SpecificLayoutInfo>,

    /// Sanderling: exact raw baselines and content size from
    /// `IndependentFormattingContext::layout` for wrapping this flex item as an in-flow
    /// `Fragment::LayoutRoot`.
    raw_baselines: Baselines,
    old_content_size: LogicalVec2<Au>,
    /// Sanderling: the cross size that this layout was given, if any.
    used_cross_size_override: Option<Au>,
}

/// A data structure to hold all of the information about a flex item that has been placed
/// into a flex line. This happens once the item is laid out and its line has been determined.
struct FlexLineItem<'a> {
    /// The items that are placed in this line.
    item: FlexItem<'a>,

    /// The layout results of the initial layout pass for a flex line. These may be replaced
    /// if necessary due to the use of `align-content: stretch` or `align-self: stretch`.
    layout_result: FlexItemLayoutResult,

    /// The used main size of this item in its line.
    used_main_size: Au,
}

impl FlexLineItem<'_> {
    fn get_or_synthesize_baseline_with_cross_size(
        &self,
        cross_size: Au,
        flex_container_config: &FlexContainerConfig,
    ) -> Au {
        self.layout_result
            .flex_alignment_baseline_relative_to_margin_box
            .unwrap_or_else(|| {
                self.item
                    .synthesized_baseline_relative_to_margin_box(cross_size, flex_container_config)
            })
    }

    /// Sanderling: determine this item's used cross size, re-laying out if stretched or if its
    /// inline size changed, and resolve its baseline and auto margins.
    fn resolve_cross_size_and_margins(
        &mut self,
        flex_context: &FlexContext,
        cross_axis: LogicalAxis,
        final_line_cross_size: Au,
        space_distributed_to_auto_main_margins: Au,
    ) -> (Au, FlexRelativeSides<Au>, Option<Au>) {
        let layout = &mut self.layout_result;
        let get_content_size = || match cross_axis {
            LogicalAxis::Block => layout.content_block_size.into(),
            LogicalAxis::Inline => self
                .item
                .inline_content_sizes(flex_context, self.used_main_size),
        };
        let ratio_dependent_block_size = match cross_axis {
            LogicalAxis::Block => compute_ratio_dependent_block_size(
                self.item.preferred_aspect_ratio,
                self.used_main_size,
            ),
            LogicalAxis::Inline => None,
        };
        let used_cross_size = self.item.used_cross_size(
            cross_axis,
            final_line_cross_size,
            get_content_size,
            ratio_dependent_block_size,
        );

        // “If the flex item has `align-self: stretch`, redo layout for its contents,
        // treating this used size as its definite cross size so that percentage-sized
        // children can be resolved.”
        // However, as resolved in https://github.com/w3c/csswg-drafts/issues/11784,
        // we do that when the cross size is `stretch`. We also need to do it if the
        // inline size changes, which may happen with a `fit-content` cross size.
        let needs_new_layout = match cross_axis {
            LogicalAxis::Block => {
                (match self.item.content_cross_sizes.preferred {
                    Size::Initial => self.item.automatic_cross_size == Size::Stretch,
                    Size::Stretch => true,
                    _ => false,
                }) && Some(used_cross_size) != layout.containing_block_size.block_size() &&
                    layout.depends_on_block_constraints
            },
            LogicalAxis::Inline => used_cross_size != layout.containing_block_size.inline_size,
        };
        if needs_new_layout {
            #[cfg(feature = "tracing")]
            tracing::warn!(
                name: "Flex item stretch cache miss",
                cached_inline = ?layout.containing_block_size.inline_size,
                cached_block = ?layout.containing_block_size.block_size(),
                required_cross_size = ?used_cross_size,
                cross_axis = ?cross_axis,
                depends_on_block_constraints = layout.depends_on_block_constraints,
            );
            *layout =
                self.item
                    .layout(self.used_main_size, flex_context, Some(used_cross_size));
        }

        let baseline =
            self.get_or_synthesize_baseline_with_cross_size(used_cross_size, &flex_context.config);
        let participating_baseline = matches!(
            self.item.align_self.0.value(),
            AlignFlags::BASELINE | AlignFlags::LAST_BASELINE
        )
        .then_some(baseline);
        self.layout_result
            .flex_alignment_baseline_relative_to_margin_box = Some(baseline);

        let item_margin = self.item.resolve_auto_margins(
            flex_context,
            final_line_cross_size,
            used_cross_size,
            space_distributed_to_auto_main_margins,
        );
        (used_cross_size, item_margin, participating_baseline)
    }

    #[expect(clippy::too_many_arguments)]
    fn collect_fragment(
        mut self,
        initial_flex_layout: &InitialFlexLineLayout,
        item_used_size: FlexRelativeVec2<Au>,
        item_margin: FlexRelativeSides<Au>,
        item_main_interval: Au,
        final_line_cross_size: Au,
        shared_alignment_baseline: &Option<Au>,
        flex_context: &FlexContext,
        all_baselines: &mut Baselines,
        main_position_cursor: &mut Au,
    ) -> (FragmentAndLogicalRect, PositioningContext) {
        // https://drafts.csswg.org/css-flexbox/#algo-main-align
        // “Align the items along the main-axis”
        *main_position_cursor +=
            item_margin.main_start + self.item.border.main_start + self.item.padding.main_start;
        let item_content_main_start_position = *main_position_cursor;

        *main_position_cursor += item_used_size.main +
            self.item.padding.main_end +
            self.item.border.main_end +
            item_margin.main_end +
            item_main_interval;

        // https://drafts.csswg.org/css-flexbox/#algo-cross-align
        let item_content_cross_start_position = self.item.align_along_cross_axis(
            &item_margin,
            &item_used_size.cross,
            final_line_cross_size,
            self.layout_result
                .flex_alignment_baseline_relative_to_margin_box
                .unwrap_or_default(),
            shared_alignment_baseline.unwrap_or_default(),
            flex_context.config.flex_wrap_is_reversed,
        );

        let start_corner = FlexRelativeVec2 {
            main: item_content_main_start_position,
            cross: item_content_cross_start_position,
        };

        // Need to collect both baselines from baseline participation and other baselines.
        let final_line_size = FlexRelativeVec2 {
            main: initial_flex_layout.line_size.main,
            cross: final_line_cross_size,
        };
        let mut content_rect = flex_context.rect_to_flow_relative(
            final_line_size,
            FlexRelativeRect {
                start_corner,
                size: item_used_size,
            },
        );

        let adjust_baseline = |baseline: Au| {
            baseline + item_content_cross_start_position -
                self.item.border.cross_start -
                self.item.padding.cross_start -
                item_margin.cross_start
        };

        let baselines = self
            .layout_result
            .content_baselines_for_parent_relative_to_margin_box;
        if flex_context.config.flex_direction_is_reversed {
            if let Some(last_baseline) = baselines.last {
                all_baselines
                    .last
                    .get_or_insert_with(|| adjust_baseline(last_baseline));
            }
            if let Some(first_baseline) = baselines.first {
                all_baselines.first = Some(adjust_baseline(first_baseline));
            }
        } else {
            if let Some(first_baseline) = baselines.first {
                all_baselines
                    .first
                    .get_or_insert_with(|| adjust_baseline(first_baseline));
            }
            if let Some(last_baseline) = baselines.last {
                all_baselines.last = Some(adjust_baseline(last_baseline));
            }
        }

        let mut fragment_info = self.item.box_.base_fragment_info();
        fragment_info
            .flags
            .insert(FragmentFlags::IS_FLEX_OR_GRID_ITEM);
        if self.item.depends_on_block_constraints {
            fragment_info.flags.insert(
                FragmentFlags::SIZE_DEPENDS_ON_BLOCK_CONSTRAINTS_AND_CAN_BE_CHILD_OF_FLEX_ITEM,
            );
        }
        let flags = fragment_info.flags;

        let containing_block = flex_context.containing_block;
        let container_writing_mode = containing_block.style.writing_mode;
        let style = self.item.box_.style();

        let physical_content_rect =
            content_rect.as_physical_deprecated(flex_context.containing_block);
        let mut fragment = BoxFragment::new(
            fragment_info,
            style.clone(),
            self.layout_result.fragments,
            physical_content_rect,
            PhysicalBoxSides::from_logical(
                flex_context.sides_to_flow_relative(self.item.padding),
                flex_context.sides_to_flow_relative(self.item.border),
                flex_context.sides_to_flow_relative(item_margin),
                container_writing_mode,
            ),
            self.layout_result.specific_layout_info,
        );

        // If this flex item establishes a containing block for absolutely-positioned
        // descendants, then lay out any relevant absolutely-positioned children. This
        // will remove those children from `self.positioning_context`.
        if style.establishes_containing_block_for_absolute_descendants(flags) {
            self.layout_result
                .positioning_context
                .layout_collected_children(flex_context.layout_context, &mut fragment);
        }

        // Sanderling: wrap eligible in-flow flex items as `Fragment::LayoutRoot` so inner
        // mutations can re-lay out in place and skip the parent flex container when outputs match.
        let ifc = &self.item.box_.independent_formatting_context;
        let is_in_flow_layout_root = self.layout_result.positioning_context.is_empty() &&
            ifc.can_be_in_flow_layout_root();
        let content_block_size = self.layout_result.content_block_size;
        let used_cross_size_override = self.layout_result.used_cross_size_override;
        let containing_block_for_children_size = self.layout_result.containing_block_size;
        let old_content_size = self.layout_result.old_content_size;
        let old_baselines = self.layout_result.raw_baselines;
        let old_depends_on_block_constraints = self.layout_result.depends_on_block_constraints;
        // Without an answer, no later layout gives the same, so everything is laid out.
        let content_block_size = if ifc.reports_used_block_size() {
            ifc.base
                .cached_content_block_size_under_default_constraint_if_applicable(
                    containing_block_for_children_size.inline_size,
                )
                .unwrap_or(MAX_AU)
        } else {
            content_block_size
        };
        *ifc.layout_root_layout_inputs.borrow_mut() = is_in_flow_layout_root.then(|| {
            Box::new(LayoutRootInputs::InFlow(InFlowLayoutRootInputs {
                containing_block_for_children_size,
                containing_block_size: containing_block.size.clone(),
                containing_block_style: Some(flex_context.container_style.clone()),
                preferred_aspect_ratio: self.item.preferred_aspect_ratio,
                block_size_policy: self.item.block_size_policy(
                    flex_context,
                    self.used_main_size,
                    used_cross_size_override,
                    content_block_size,
                ),
                establishes_cb_for_abs: style
                    .establishes_containing_block_for_absolute_descendants(flags),
                establishes_cb_for_all: style
                    .establishes_containing_block_for_all_descendants(flags),
                establishes_scroll_container: style.establishes_scroll_container(flags),
                writing_mode: style.writing_mode,
                store_baselines_on_fragment: false,
                old_content_size,
                old_baselines,
                old_depends_on_block_constraints,
                old_cached_inline_content_size: None,
            }))
        });

        if style.get_box().position == Position::Relative {
            content_rect.start_corner += relative_adjustement(style, containing_block);
        }

        let box_fragment = fragment.into_arc();
        let fragment = if is_in_flow_layout_root {
            Fragment::LayoutRoot(LayoutRootFragment::new_in_flow(box_fragment))
        } else {
            Fragment::Box(box_fragment)
        };
        ifc.base.set_fragment(fragment.clone());
        (
            FragmentAndLogicalRect::new(fragment, content_rect),
            self.layout_result.positioning_context,
        )
    }
}

/// Sanderling: per-line summary of how a flex line's items depend on block constraints.
#[derive(Clone, Copy, Default)]
struct FlexLineBlockDependence {
    /// Whether any item (or its inner layout) depends on `containing_block.block_size()`
    /// definiteness, `%` block sizes, `%` `flex-basis`, aspect ratio, or orthogonal writing mode.
    depends_on_block_definiteness: bool,
    /// Column flex only: whether any item has `flex-grow > 0` or auto main margins.
    column_can_grow_or_auto_margin: bool,
    /// Column flex only: whether any item has `flex-shrink > 0`.
    column_can_shrink: bool,
    /// Column flex only: whether shrinking occurred or any item's used main size differed from its
    /// hypothetical main size.
    column_did_shrink: bool,
    /// Row flex only (single-line): whether any item stretches or shifts when `final_line_cross_size`
    /// changes.
    row_item_depends_on_line_cross_size: bool,
}

impl FlexLineBlockDependence {
    fn merge(&mut self, other: Self) {
        self.depends_on_block_definiteness |= other.depends_on_block_definiteness;
        self.column_can_grow_or_auto_margin |= other.column_can_grow_or_auto_margin;
        self.column_can_shrink |= other.column_can_shrink;
        self.column_did_shrink |= other.column_did_shrink;
        self.row_item_depends_on_line_cross_size |= other.row_item_depends_on_line_cross_size;
    }
}

/// Once the final cross size of a line is known, the line can go through their final
/// layout and this the return value. See [`InitialFlexLineLayout::finish_with_final_cross_size`].
struct FinalFlexLineLayout {
    /// The [`FragmentAndLogicalRect`]s and [`PositioningContext`]s of all flex items,
    /// one per flex item in "order-modified document order."
    item_fragments: Vec<(FragmentAndLogicalRect, PositioningContext)>,
    /// The 'shared alignment baseline' of this flex line. This is the baseline used for
    /// baseline-aligned items if there are any, otherwise `None`.
    shared_alignment_baseline: Option<Au>,
    /// This is the baseline of the first and last items with compatible writing mode, regardless of
    /// whether they particpate in baseline alignement. This is used as a fallback baseline for the
    /// container, if there are no items participating in baseline alignment in the first or last
    /// flex lines.
    all_baselines: Baselines,
    /// Sanderling: block-constraint dependence summary for this flex line's items.
    block_dependence: FlexLineBlockDependence,
}

impl FlexContainerConfig {
    fn resolve_reversable_flex_alignment(
        &self,
        align_flags: AlignFlags,
        reversed: bool,
    ) -> AlignFlags {
        match (align_flags.value(), reversed) {
            (AlignFlags::FLEX_START, false) => AlignFlags::START | align_flags.flags(),
            (AlignFlags::FLEX_START, true) => AlignFlags::END | align_flags.flags(),
            (AlignFlags::FLEX_END, false) => AlignFlags::END | align_flags.flags(),
            (AlignFlags::FLEX_END, true) => AlignFlags::START | align_flags.flags(),
            (_, _) => align_flags,
        }
    }

    fn resolve_align_self_for_child(&self, child_style: &ComputedValues) -> AlignFlags {
        let alignment = child_style
            .resolve_align_self(self.align_items, AlignFlags::STRETCH)
            .0;
        // Sanderling: the sides of the item itself, whose lines can run in another direction.
        let is_start = match alignment.value() {
            AlignFlags::SELF_START => true,
            AlignFlags::SELF_END => false,
            _ => {
                return self
                    .resolve_reversable_flex_alignment(alignment, self.flex_wrap_is_reversed);
            },
        };
        let cross_axis = match self.flex_axis {
            FlexAxis::Row => LogicalAxis::Block,
            FlexAxis::Column => LogicalAxis::Inline,
        };
        let starts_at_same_side =
            starts_at_same_side(child_style.writing_mode, self.writing_mode, cross_axis);
        let side = if is_start == starts_at_same_side {
            AlignFlags::START
        } else {
            AlignFlags::END
        };
        self.resolve_reversable_flex_alignment(alignment.flags() | side, self.flex_wrap_is_reversed)
    }

    fn resolve_justify_content_for_child(&self) -> AlignFlags {
        self.resolve_reversable_flex_alignment(
            self.justify_content.primary(),
            self.flex_direction_is_reversed,
        )
    }

    fn sides_to_flex_relative<T>(&self, sides: LogicalSides<T>) -> FlexRelativeSides<T> {
        self.main_start_cross_start_sides_are
            .sides_to_flex_relative(sides)
    }

    fn sides_to_flow_relative<T>(&self, sides: FlexRelativeSides<T>) -> LogicalSides<T> {
        self.main_start_cross_start_sides_are
            .sides_to_flow_relative(sides)
    }
}

impl FlexContext<'_> {
    #[inline]
    fn sides_to_flow_relative<T>(&self, x: FlexRelativeSides<T>) -> LogicalSides<T> {
        self.config.sides_to_flow_relative(x)
    }

    #[inline]
    fn rect_to_flow_relative(
        &self,
        base_rect_size: FlexRelativeVec2<Au>,
        rect: FlexRelativeRect<Au>,
    ) -> LogicalRect<Au> {
        super::geom::rect_to_flow_relative(
            self.config.flex_axis,
            self.config.main_start_cross_start_sides_are,
            base_rect_size,
            rect,
        )
    }
}

#[derive(Default)]
struct FlexItemBoxInlineContentSizesInfo {
    outer_flex_base_size: Au,
    outer_min_main_size: Au,
    outer_max_main_size: Option<Au>,
    /// Sanderling: What the item adds to the intrinsic sizes of a row container.
    outer_sizes_in_row: ContentSizes,
    depends_on_block_constraints: bool,
}

impl ComputeInlineContentSizes for FlexContainer {
    #[servo_tracing::instrument(name = "FlexContainer::compute_inline_content_sizes", skip_all)]
    fn compute_inline_content_sizes(
        &self,
        layout_context: &LayoutContext,
        constraint_space: &ConstraintSpace,
    ) -> InlineContentSizesResult {
        match self.config.flex_axis {
            FlexAxis::Row => {
                self.main_content_sizes(layout_context, &constraint_space.into(), || {
                    unreachable!(
                        "Unexpected FlexContext query during row flex intrinsic size calculation."
                    )
                })
            },
            FlexAxis::Column => self.cross_content_sizes(layout_context, constraint_space),
        }
    }
}

impl FlexContainer {
    fn cross_content_sizes(
        &self,
        layout_context: &LayoutContext,
        constraint_space: &ConstraintSpace,
    ) -> InlineContentSizesResult {
        let containing_block_for_children = &constraint_space.into();
        // <https://drafts.csswg.org/css-flexbox/#intrinsic-cross-sizes>
        assert_eq!(
            self.config.flex_axis,
            FlexAxis::Column,
            "The cross axis should be the inline one"
        );
        let mut sizes = ContentSizes::zero();
        let mut depends_on_block_constraints = false;
        let mut max_content_contributions = Vec::new();
        for kid in self.children.iter() {
            let kid = &*kid.borrow();
            match kid {
                FlexLevelBox::FlexItem(item) => {
                    // TODO: Use the proper automatic minimum size.
                    let ifc = &item.independent_formatting_context;
                    let result = ifc.outer_inline_content_sizes(
                        layout_context,
                        containing_block_for_children,
                        &LogicalVec2::zero(),
                        false, /* auto_block_size_stretches_to_containing_block */
                        false, /* skippable_for_block_percentage_quirk */
                    );
                    sizes.max_assign(result.sizes);
                    depends_on_block_constraints |= result.depends_on_block_constraints;
                    max_content_contributions.push(result.sizes.max_content);
                },
                FlexLevelBox::OutOfFlowAbsolutelyPositionedBox(_) => {},
            }
        }

        // Sanderling: with `flex-wrap`, there is a column after the other if the height is limited.
        let height_limit = match constraint_space.maybe_quirky_block_size {
            SizeConstraint::Definite(size) => Some(size),
            SizeConstraint::MinMax(_, max) => max,
        };
        if !self.config.container_is_single_line && max_content_contributions.len() > 1 {
            depends_on_block_constraints = true;
            if let Some(height_limit) = height_limit {
                sizes.max_content = self.max_content_size_of_columns(
                    layout_context,
                    constraint_space,
                    height_limit,
                    sizes.max_content,
                    &max_content_contributions,
                );
            }
        }
        InlineContentSizesResult {
            sizes,
            depends_on_block_constraints,
        }
    }

    /// Added for Sanderling: distributes the items into columns as the layout will do it if there is
    /// enough space, and adds the widths of the columns and the gaps.
    fn max_content_size_of_columns(
        &self,
        layout_context: &LayoutContext,
        constraint_space: &ConstraintSpace,
        height_limit: Au,
        largest_contribution: Au,
        max_content_contributions: &[Au],
    ) -> Au {
        type Gap = LengthPercentageOrNormal<NonNegativeLengthPercentage>;
        let gap = |gap: &Gap, size: Option<Au>| match gap {
            LengthPercentageOrNormal::LengthPercentage(gap) => {
                gap.maybe_to_used_value(size).unwrap_or_default()
            },
            LengthPercentageOrNormal::Normal => Au::zero(),
        };
        let block_size = constraint_space.maybe_quirky_block_size;
        let main_gap = gap(&self.style.get_row_gap(), block_size.to_definite());
        let cross_gap = gap(&self.style.get_column_gap(), None);
        let containing_block = &ContainingBlock {
            size: ContainingBlockSize::new(largest_contribution, block_size),
            style: constraint_space.style,
        };
        let flex_context = FlexContext {
            config: self.config.clone(),
            layout_context,
            containing_block,
            container_style: &self.style,
            container_inner_size_constraint: self.config.flex_axis.vec2_to_flex_relative(
                LogicalVec2 {
                    inline: SizeConstraint::Definite(largest_contribution),
                    block: block_size,
                },
            ),
        };

        note_layout_for_sizes();
        let mut width = Au::zero();
        let mut column_width = Au::zero();
        let mut column_height: Option<Au> = None;
        let mut contributions = max_content_contributions.iter();
        for kid in self.children.iter() {
            let kid = &*kid.borrow();
            let FlexLevelBox::FlexItem(item_box) = kid else {
                continue;
            };
            let contribution = *contributions
                .next()
                .expect("There should be a contribution for each item");
            let item = FlexItem::new(&flex_context, item_box);
            let height = item.hypothetical_main_size + item.pbm_auto_is_zero.main;
            match column_height {
                Some(so_far) if so_far + main_gap + height > height_limit => {
                    width += column_width + cross_gap;
                    column_width = contribution;
                    column_height = Some(height);
                },
                Some(so_far) => {
                    column_width.max_assign(contribution);
                    column_height = Some(so_far + main_gap + height);
                },
                None => {
                    column_width = contribution;
                    column_height = Some(height);
                },
            }
        }
        width + column_width
    }

    fn main_content_sizes<'a>(
        &self,
        layout_context: &LayoutContext,
        containing_block_for_children: &IndefiniteContainingBlock,
        flex_context_getter: impl Fn() -> &'a FlexContext<'a>,
    ) -> InlineContentSizesResult {
        // - TODO: calculate intrinsic cross sizes when container is a column
        // (and check for ‘writing-mode’?)
        // - TODO: Collapsed flex items need to be skipped for intrinsic size calculation.

        let mut item_infos = vec![];

        for kid in self.children.iter() {
            let kid = &*kid.borrow();
            match kid {
                FlexLevelBox::FlexItem(item) => {
                    let info = item.main_content_size_info(
                        layout_context,
                        containing_block_for_children,
                        &self.config,
                        &flex_context_getter,
                    );
                    item_infos.push(info)
                },
                FlexLevelBox::OutOfFlowAbsolutelyPositionedBox(_) => {},
            }
        }

        let main_gap = match self.config.flex_axis {
            FlexAxis::Row => self.style.get_column_gap(),
            FlexAxis::Column => self.style.get_row_gap(),
        };
        let main_gap = match main_gap {
            LengthPercentageOrNormal::LengthPercentage(length_percentage) => {
                length_percentage.to_used_value(Au::zero())
            },
            LengthPercentageOrNormal::Normal => Au::zero(),
        };
        let extra_space_from_main_gap = main_gap * (item_infos.len() as i32 - 1);

        // Sanderling: For rows, browsers do not use the flex fractions of the specification. With
        // them, one item that cannot get narrower, such as an icon, keeps all others at their
        // max-content size in the min-content size of the container. A narrow grid column then
        // becomes as wide as the longest line of text in it (yahoo.com). Like in Chrome, the sizes
        // of the items are added up instead.
        if self.config.flex_axis == FlexAxis::Row {
            let is_single_line = self.config.flex_wrap == FlexWrap::NOWRAP;
            let mut sizes = ContentSizes {
                min_content: if is_single_line {
                    extra_space_from_main_gap
                } else {
                    Au::zero()
                },
                max_content: extra_space_from_main_gap,
            };
            let mut depends_on_block_constraints = false;
            for info in &item_infos {
                let item_sizes = info.outer_sizes_in_row;
                sizes.max_content += item_sizes.max_content;
                if is_single_line {
                    sizes.min_content += item_sizes.min_content;
                } else {
                    sizes.min_content.max_assign(item_sizes.min_content);
                }
                depends_on_block_constraints |= info.depends_on_block_constraints;
            }
            return InlineContentSizesResult {
                sizes,
                depends_on_block_constraints,
            };
        }

        // Sanderling: Nor do browsers use them for the height of a column. It is the sum of the
        // hypothetical main sizes. With the fractions, an item with `flex-basis: 0` that scrolls
        // makes the column as high as all of its contents, and then there is nothing to scroll
        // (Messenger's list of messages).
        let mut height = extra_space_from_main_gap;
        let mut depends_on_block_constraints = false;
        for info in &item_infos {
            height += info
                .outer_flex_base_size
                .clamp_between_extremums(info.outer_min_main_size, info.outer_max_main_size);
            depends_on_block_constraints |= info.depends_on_block_constraints;
        }

        InlineContentSizesResult {
            // The layout of columns only needs the max-content size.
            sizes: height.into(),
            depends_on_block_constraints,
        }
    }

    /// <https://drafts.csswg.org/css-flexbox/#layout-algorithm>
    #[servo_tracing::instrument(
        name = "FlexContainer::layout",
        skip_all,
        fields(self_address = self as *const _ as usize)
    )]
    pub(crate) fn layout(
        &self,
        layout_context: &LayoutContext,
        positioning_context: &mut PositioningContext,
        containing_block: &ContainingBlock,
        lazy_block_size: &LazySize,
    ) -> IndependentFormattingContextLayoutResult {
        debug_assert!(!containing_block.has_quirky_block_size());
        let block_size_was_fixed = lazy_block_size.resolved().is_some();
        let flex_context = FlexContext {
            config: self.config.clone(),
            layout_context,
            containing_block,
            container_style: &self.style,
            // https://drafts.csswg.org/css-flexbox/#definite-sizes
            container_inner_size_constraint: self.config.flex_axis.vec2_to_flex_relative(
                LogicalVec2 {
                    inline: SizeConstraint::Definite(containing_block.inline_size()),
                    block: containing_block.maybe_quirky_block_size(),
                },
            ),
        };

        // “Determine the main size of the flex container”
        // https://drafts.csswg.org/css-flexbox/#algo-main-container
        let container_main_size = match self.config.flex_axis {
            FlexAxis::Row => containing_block.inline_size(),
            FlexAxis::Column => lazy_block_size.resolve(|| {
                let mut containing_block = IndefiniteContainingBlock::from(containing_block);
                containing_block.size.maybe_quirky_block_size = None;
                self.main_content_sizes(layout_context, &containing_block, || &flex_context)
                    .sizes
                    .max_content
            }),
        };

        // Actual length may be less, but we guess that usually not by a lot
        let mut flex_items = Vec::with_capacity(self.children.len());
        let mut has_abspos_children = false;

        // Absolutely-positioned children of the flex container may be interleaved
        // with flex items. We need to preserve their relative order for correct painting order,
        // which is the order of `Fragment`s in this function’s return value.
        //
        // Example:
        // absolutely_positioned_items_with_original_order = [Some(item), Some(item), None, Some(item), None]
        // flex_items                                      =                         [item,             item]
        let absolutely_positioned_items_with_original_order = self
            .children
            .iter()
            .map(|arcrefcell| {
                let borrowed = arcrefcell.borrow();
                match &*borrowed {
                    FlexLevelBox::OutOfFlowAbsolutelyPositionedBox(absolutely_positioned) => {
                        has_abspos_children = true;
                        FlexContent::AbsolutelyPositionedBox(absolutely_positioned.clone())
                    },
                    FlexLevelBox::FlexItem(_) => {
                        let item = AtomicRef::map(borrowed, |child| match child {
                            FlexLevelBox::FlexItem(item) => item,
                            _ => unreachable!(),
                        });
                        flex_items.push(item);
                        FlexContent::FlexItemPlaceholder
                    },
                }
            })
            .collect::<Vec<_>>();
        let total_flex_items = flex_items.len();

        let row_gap = self.style.get_row_gap();
        let row_gap_has_percentage = matches!(
            row_gap,
            LengthPercentageOrNormal::LengthPercentage(length_percent)
                if length_percent.0.has_percentage()
        );
        let column_gap = self.style.get_column_gap();
        let (cross_gap, main_gap) = match flex_context.config.flex_axis {
            FlexAxis::Row => (row_gap, column_gap),
            FlexAxis::Column => (column_gap, row_gap),
        };
        let cross_gap = match cross_gap {
            LengthPercentageOrNormal::LengthPercentage(length_percent) => length_percent
                .maybe_to_used_value(
                    flex_context
                        .container_inner_size_constraint
                        .cross
                        .to_definite(),
                )
                .unwrap_or_default(),
            LengthPercentageOrNormal::Normal => Au::zero(),
        };
        let main_gap = match main_gap {
            LengthPercentageOrNormal::LengthPercentage(length_percent) => length_percent
                .maybe_to_used_value(
                    flex_context
                        .container_inner_size_constraint
                        .main
                        .to_definite(),
                )
                .unwrap_or_default(),
            LengthPercentageOrNormal::Normal => Au::zero(),
        };

        // “Resolve the flexible lengths of all the flex items to find their *used main size*.”
        // https://drafts.csswg.org/css-flexbox/#algo-flex
        let initial_line_layouts = do_initial_flex_line_layout(
            &flex_context,
            container_main_size,
            &flex_items,
            main_gap,
        );

        let line_count = initial_line_layouts.len();
        let has_forced_cross_size = initial_line_layouts
            .iter()
            .any(|layout| layout.has_forced_cross_size);
        let content_cross_size = initial_line_layouts
            .iter()
            .map(|layout| layout.line_size.cross)
            .sum::<Au>() +
            cross_gap * (line_count as i32 - 1);
        let content_block_size = match self.config.flex_axis {
            FlexAxis::Row => content_cross_size,
            FlexAxis::Column => container_main_size,
        };

        // https://drafts.csswg.org/css-flexbox/#algo-cross-container
        let container_cross_size = match self.config.flex_axis {
            FlexAxis::Row => lazy_block_size.resolve(|| content_cross_size),
            FlexAxis::Column => containing_block.inline_size(),
        };

        let container_size = FlexRelativeVec2 {
            main: container_main_size,
            cross: container_cross_size,
        };

        let mut remaining_free_cross_space = container_cross_size - content_cross_size;
        let initial_remaining_free_cross_space = remaining_free_cross_space;

        // Implement fallback alignment.
        //
        // In addition to the spec at https://www.w3.org/TR/css-align-3/ this implementation follows
        // the resolution of https://github.com/w3c/csswg-drafts/issues/10154
        let num_lines = initial_line_layouts.len();
        let resolved_align_content: AlignFlags = {
            // Computed value from the style system
            let align_content_style = flex_context.config.align_content.primary();
            let mut is_safe = align_content_style.flags() == AlignFlags::SAFE;

            // From https://drafts.csswg.org/css-align/#distribution-flex
            // > `normal` behaves as `stretch`.
            let mut resolved_align_content = match align_content_style.value() {
                AlignFlags::NORMAL => AlignFlags::STRETCH,
                align_content => align_content,
            };

            // From https://drafts.csswg.org/css-flexbox/#algo-line-align:
            // > Some alignments can only be fulfilled in certain situations or are
            // > limited in how much space they can consume; for example, space-between
            // > can only operate when there is more than one alignment subject, and
            // > baseline alignment, once fulfilled, might not be enough to absorb all
            // > the excess space. In these cases a fallback alignment takes effect (as
            // > defined below) to fully consume the excess space.
            let fallback_is_needed = match resolved_align_content {
                _ if remaining_free_cross_space <= Au::zero() => true,
                AlignFlags::STRETCH => num_lines < 1,
                AlignFlags::SPACE_BETWEEN | AlignFlags::SPACE_AROUND | AlignFlags::SPACE_EVENLY => {
                    num_lines < 2
                },
                _ => false,
            };

            if fallback_is_needed {
                (resolved_align_content, is_safe) = match resolved_align_content {
                    AlignFlags::STRETCH => (AlignFlags::FLEX_START, false),
                    // Sanderling: this one isn't safe in other browsers.
                    AlignFlags::SPACE_BETWEEN => (AlignFlags::FLEX_START, false),
                    AlignFlags::SPACE_AROUND => (AlignFlags::CENTER, true),
                    AlignFlags::SPACE_EVENLY => (AlignFlags::CENTER, true),
                    _ => (resolved_align_content, is_safe),
                }
            };

            // 2. If free space is negative the "safe" alignment variants all fallback to Start alignment
            if remaining_free_cross_space <= Au::zero() && is_safe {
                resolved_align_content = AlignFlags::START;
            }

            resolved_align_content
        };

        // Implement "unsafe" alignment. "safe" alignment is handled by the fallback process above.
        let flex_wrap_is_reversed = flex_context.config.flex_wrap_is_reversed;
        let resolved_align_content = self
            .config
            .resolve_reversable_flex_alignment(resolved_align_content, flex_wrap_is_reversed);
        let mut cross_start_position_cursor = match resolved_align_content {
            AlignFlags::START if flex_wrap_is_reversed => remaining_free_cross_space,
            AlignFlags::START => Au::zero(),
            AlignFlags::END if flex_wrap_is_reversed => Au::zero(),
            AlignFlags::END => remaining_free_cross_space,
            AlignFlags::CENTER => remaining_free_cross_space / 2,
            AlignFlags::STRETCH => Au::zero(),
            AlignFlags::SPACE_BETWEEN => Au::zero(),
            AlignFlags::SPACE_AROUND => remaining_free_cross_space / num_lines as i32 / 2,
            AlignFlags::SPACE_EVENLY => remaining_free_cross_space / (num_lines as i32 + 1),

            // TODO: Implement all alignments. Note: not all alignment values are valid for content distribution
            _ => Au::zero(),
        };

        // Sanderling: precompute each line's final cross size and position so that
        // `finish_with_final_cross_size` can run in parallel across lines in multi-line flex
        // containers.
        let lines_with_geometry: Vec<_> = initial_line_layouts
            .into_iter()
            .enumerate()
            .map(|(index, initial_line_layout)| {
                // We call `allocate_free_cross_space_for_flex_line` for each line to avoid having
                // leftover space when the number of lines doesn't evenly divide the total free space,
                // considering the precision of app units.
                let (space_to_add_to_line, space_to_add_after_line) =
                    allocate_free_cross_space_for_flex_line(
                        resolved_align_content,
                        remaining_free_cross_space,
                        (num_lines - index) as i32,
                    );
                remaining_free_cross_space -= space_to_add_to_line + space_to_add_after_line;

                let final_line_cross_size =
                    initial_line_layout.line_size.cross + space_to_add_to_line;
                let line_cross_start_position = cross_start_position_cursor;
                cross_start_position_cursor = line_cross_start_position +
                    final_line_cross_size +
                    space_to_add_after_line +
                    cross_gap;

                let flow_relative_line_position =
                    match (self.config.flex_axis, flex_wrap_is_reversed) {
                        (FlexAxis::Row, false) => LogicalVec2 {
                            block: line_cross_start_position,
                            inline: Au::zero(),
                        },
                        (FlexAxis::Row, true) => LogicalVec2 {
                            block: container_cross_size -
                                line_cross_start_position -
                                final_line_cross_size,
                            inline: Au::zero(),
                        },
                        (FlexAxis::Column, false) => LogicalVec2 {
                            block: Au::zero(),
                            inline: line_cross_start_position,
                        },
                        (FlexAxis::Column, true) => LogicalVec2 {
                            block: Au::zero(),
                            inline: container_cross_size -
                                line_cross_start_position -
                                final_line_cross_size,
                        },
                    };

                (
                    initial_line_layout,
                    final_line_cross_size,
                    flow_relative_line_position,
                )
            })
            .collect();

        fn finish_line(
            flex_context: &FlexContext,
            main_gap: Au,
            initial_line_layout: InitialFlexLineLayout<'_>,
            final_line_cross_size: Au,
            flow_relative_line_position: LogicalVec2<Au>,
        ) -> (FinalFlexLineLayout, LogicalVec2<Au>) {
            let mut final_line_layout = initial_line_layout.finish_with_final_cross_size(
                flex_context,
                main_gap,
                final_line_cross_size,
            );
            for (fragment_and_rect, _) in &mut final_line_layout.item_fragments {
                fragment_and_rect.logical_rect.start_corner += flow_relative_line_position;
            }
            (final_line_layout, flow_relative_line_position)
        }

        let final_line_layouts: Vec<_> =
            if flex_context.layout_context.should_parallelize(num_lines) {
                lines_with_geometry
                    .into_par_iter()
                    .map(|(line, final_line_cross_size, flow_relative_line_position)| {
                        finish_line(
                            &flex_context,
                            main_gap,
                            line,
                            final_line_cross_size,
                            flow_relative_line_position,
                        )
                    })
                    .collect()
            } else {
                lines_with_geometry
                    .into_iter()
                    .map(|(line, final_line_cross_size, flow_relative_line_position)| {
                        finish_line(
                            &flex_context,
                            main_gap,
                            line,
                            final_line_cross_size,
                            flow_relative_line_position,
                        )
                    })
                    .collect()
            };

        let inline_axis_is_main_axis = self.config.flex_axis == FlexAxis::Row;
        let mut baseline_alignment_participating_baselines = Baselines::default();
        let mut all_baselines = Baselines::default();
        let mut all_lines_block_dependence = FlexLineBlockDependence::default();
        for (index, (final_line_layout, flow_relative_line_position)) in
            final_line_layouts.iter().enumerate()
        {
            all_lines_block_dependence.merge(final_line_layout.block_dependence);

            if inline_axis_is_main_axis {
                let line_shared_alignment_baseline = final_line_layout
                    .shared_alignment_baseline
                    .map(|baseline| baseline + flow_relative_line_position.block);
                if index == 0 {
                    baseline_alignment_participating_baselines.first =
                        line_shared_alignment_baseline;
                }
                if index == num_lines - 1 {
                    baseline_alignment_participating_baselines.last =
                        line_shared_alignment_baseline;
                }
            }

            let line_all_baselines = final_line_layout
                .all_baselines
                .offset(flow_relative_line_position.block);
            if index == 0 {
                all_baselines.first = line_all_baselines.first;
            }
            if index == num_lines - 1 {
                all_baselines.last = line_all_baselines.last;
            }
        }

        let mut flex_item_fragments = final_line_layouts
            .into_iter()
            .flat_map(|(final_line_layout, _)| final_line_layout.item_fragments);

        let fragments = absolutely_positioned_items_with_original_order
            .into_iter()
            .map(|child_as_abspos| match child_as_abspos {
                FlexContent::AbsolutelyPositionedBox(absolutely_positioned_box) => {
                    let fragment = self.create_absolutely_positioned_flex_child_fragment(
                        absolutely_positioned_box,
                        container_size,
                        positioning_context,
                    );
                    // The fragment is a `Fragment::AbsoluteOrFixedPositionedPlaceholder`
                    // with no `BaseFragment`, so the rect is unused.
                    let logical_rect = LogicalRect::default();
                    FragmentAndLogicalRect::new(fragment, logical_rect)
                },
                FlexContent::FlexItemPlaceholder => {
                    // The `flex_item_fragments` iterator yields one fragment
                    // per flex item, in the original order.
                    let (fragment_and_rect, mut child_positioning_context) =
                        flex_item_fragments.next().unwrap();
                    child_positioning_context.adjust_static_position_of_hoisted_fragments(
                        &fragment_and_rect.logical_rect,
                        self.style.writing_mode,
                        PositioningContextLength::zero(),
                    );
                    positioning_context.append(child_positioning_context);
                    fragment_and_rect
                },
            })
            .collect::<Vec<_>>();

        // There should be no more flex items
        assert!(flex_item_fragments.next().is_none());

        let baselines = Baselines {
            first: baseline_alignment_participating_baselines
                .first
                .or(all_baselines.first),
            last: baseline_alignment_participating_baselines
                .last
                .or(all_baselines.last),
        };

        // Sanderling: compute accurate block-constraint dependence instead of hardcoding `true`,
        // and record refined `BlockSizeDependence` so flex containers without `%` block sizes or
        // block-dependent children can reuse their `ComputeSize` layout during `PerformLayout`.
        let independent_of_block_definiteness =
            !row_gap_has_percentage && !all_lines_block_dependence.depends_on_block_definiteness;
        let (depends_on_block_constraints, block_size_dependence) = match self.config.flex_axis {
            FlexAxis::Column => {
                let justify_value = self.config.justify_content.primary().value();
                let justify_content_is_start = matches!(
                    justify_value,
                    AlignFlags::START |
                        AlignFlags::FLEX_START |
                        AlignFlags::NORMAL |
                        AlignFlags::STRETCH |
                        AlignFlags::LEFT |
                        AlignFlags::RIGHT
                ) || (justify_value == AlignFlags::SPACE_BETWEEN &&
                    total_flex_items <= 1);
                let base_column_invariant = independent_of_block_definiteness &&
                    !block_size_was_fixed &&
                    !has_abspos_children &&
                    self.config.container_is_single_line &&
                    !self.config.flex_direction_is_reversed &&
                    justify_content_is_start &&
                    !all_lines_block_dependence.column_can_grow_or_auto_margin;
                if base_column_invariant && !all_lines_block_dependence.column_can_shrink {
                    (false, BlockSizeDependence::Full)
                } else if base_column_invariant && !all_lines_block_dependence.column_did_shrink {
                    (true, BlockSizeDependence::ShrinkingOnly)
                } else if independent_of_block_definiteness {
                    (true, BlockSizeDependence::FixedSizeOnly)
                } else {
                    (true, BlockSizeDependence::Full)
                }
            },
            FlexAxis::Row => {
                let align_content_value = self.config.align_content.primary().value();
                let align_content_independent = if self.config.container_is_single_line {
                    matches!(
                        align_content_value,
                        AlignFlags::START |
                            AlignFlags::FLEX_START |
                            AlignFlags::NORMAL |
                            AlignFlags::STRETCH |
                            AlignFlags::SPACE_BETWEEN
                    )
                } else {
                    matches!(align_content_value, AlignFlags::START | AlignFlags::FLEX_START)
                };
                let row_items_independent = !self.config.container_is_single_line ||
                    !all_lines_block_dependence.row_item_depends_on_line_cross_size;
                let single_line_cross_was_unconstrained = !self.config.container_is_single_line ||
                    containing_block.maybe_quirky_block_size() == SizeConstraint::default();
                if independent_of_block_definiteness &&
                    !has_abspos_children &&
                    !self.config.flex_wrap_is_reversed &&
                    align_content_independent &&
                    row_items_independent &&
                    single_line_cross_was_unconstrained
                {
                    (false, BlockSizeDependence::Full)
                } else if independent_of_block_definiteness &&
                    initial_remaining_free_cross_space == Au::zero() &&
                    // A line with the size of the container is the same as one that is made that large.
                    (!has_forced_cross_size ||
                        matches!(align_content_value, AlignFlags::NORMAL | AlignFlags::STRETCH))
                {
                    (true, BlockSizeDependence::FixedSizeOnly)
                } else {
                    (true, BlockSizeDependence::Full)
                }
            },
        };
        record_last_layout_block_size_dependence(&self.style, block_size_dependence);

        IndependentFormattingContextLayoutResult {
            fragments: FragmentChildren::Logical(fragments),
            content_block_size,
            content_inline_size_for_table: None,
            baselines,
            depends_on_block_constraints,
            specific_layout_info: None,
            collapsible_margins_in_children: CollapsedBlockMargins::zero(),
        }
    }

    /// Create a absolutely positioned flex child fragment, using the rules the
    /// specification dictates. This should take into account the alignment and
    /// justification values of the container and the child to position it within a
    /// "inset-modified containing block," which may be either the "static-position
    /// rectangle" that's calculated below or a modified version of the absolute's
    /// containing block adjusted by the insets specified in the item's style.
    ///
    /// From <https://drafts.csswg.org/css-flexbox/#abspos-items>:
    /// > The cross-axis edges of the static-position rectangle of an
    /// > absolutely-positioned child of a flex container are the content edges of the
    /// > flex container The main-axis edges of the static-position rectangle are where
    /// > the margin edges of the child would be positioned if it were the sole flex item
    /// > in the flex container, assuming both the child and the flex container were
    /// > fixed-size boxes of their used size. (For this purpose, auto margins are
    /// > treated as zero.)
    fn create_absolutely_positioned_flex_child_fragment(
        &self,
        absolutely_positioned_box: ArcRefCell<AbsolutelyPositionedBox>,
        container_size: FlexRelativeVec2<Au>,
        positioning_context: &mut PositioningContext,
    ) -> Fragment {
        let alignment = {
            let fragment = absolutely_positioned_box.borrow();
            let make_flex_only_values_directional_for_absolutes =
                |value: AlignFlags, reversed: bool| match (value.value(), reversed) {
                    (AlignFlags::NORMAL | AlignFlags::AUTO | AlignFlags::STRETCH, true) => {
                        AlignFlags::END
                    },
                    (AlignFlags::STRETCH, false) => AlignFlags::START,
                    (AlignFlags::SPACE_BETWEEN, false) => AlignFlags::START,
                    (AlignFlags::SPACE_BETWEEN, true) => AlignFlags::END,
                    _ => value,
                };
            let cross = make_flex_only_values_directional_for_absolutes(
                self.config
                    .resolve_align_self_for_child(fragment.context.style()),
                self.config.flex_wrap_is_reversed,
            );
            let main = make_flex_only_values_directional_for_absolutes(
                self.config.resolve_justify_content_for_child(),
                self.config.flex_direction_is_reversed,
            );

            FlexRelativeVec2 { cross, main }
        };
        let logical_alignment = self.config.flex_axis.vec2_to_flow_relative(alignment);

        let static_position_rect = LogicalRect {
            start_corner: LogicalVec2::zero(),
            size: self.config.flex_axis.vec2_to_flow_relative(container_size),
        };

        let hoisted_box = AbsolutelyPositionedBox::to_hoisted(
            absolutely_positioned_box,
            StaticPositionRect::new(static_position_rect, self.style.writing_mode),
            logical_alignment,
            self.config.writing_mode,
        );
        let hoisted_fragment = hoisted_box.fragment.clone();
        positioning_context.push(hoisted_box);
        Fragment::AbsoluteOrFixedPositionedPlaceholder(hoisted_fragment)
    }

    #[inline]
    pub(crate) fn layout_style(&self) -> LayoutStyle<'_> {
        LayoutStyle::Default(&self.style)
    }

    pub(crate) fn attached_to_tree(&self, layout_box: WeakLayoutBox) {
        for child in &self.children {
            child.borrow_mut().with_base_mut(|base| {
                base.parent_box.replace(layout_box.clone());
            });
        }
    }
}

/// Align all flex lines per `align-content` according to
/// <https://drafts.csswg.org/css-flexbox/#algo-line-align>. Returns the space to add to
/// each line or the space to add after each line.
fn allocate_free_cross_space_for_flex_line(
    resolved_align_content: AlignFlags,
    remaining_free_cross_space: Au,
    remaining_line_count: i32,
) -> (Au, Au) {
    if remaining_free_cross_space.is_zero() {
        return (Au::zero(), Au::zero());
    }

    match resolved_align_content {
        AlignFlags::START => (Au::zero(), Au::zero()),
        AlignFlags::FLEX_START => (Au::zero(), Au::zero()),
        AlignFlags::END => (Au::zero(), Au::zero()),
        AlignFlags::FLEX_END => (Au::zero(), Au::zero()),
        AlignFlags::CENTER => (Au::zero(), Au::zero()),
        AlignFlags::STRETCH => (
            remaining_free_cross_space / remaining_line_count,
            Au::zero(),
        ),
        AlignFlags::SPACE_BETWEEN => {
            if remaining_line_count > 1 {
                (
                    Au::zero(),
                    remaining_free_cross_space / (remaining_line_count - 1),
                )
            } else {
                (Au::zero(), Au::zero())
            }
        },
        AlignFlags::SPACE_AROUND => (
            Au::zero(),
            remaining_free_cross_space / remaining_line_count,
        ),
        AlignFlags::SPACE_EVENLY => (
            Au::zero(),
            remaining_free_cross_space / (remaining_line_count + 1),
        ),

        // TODO: Implement all alignments. Note: not all alignment values are valid for content distribution
        _ => (Au::zero(), Au::zero()),
    }
}

impl<'a> FlexItem<'a> {
    fn new(flex_context: &FlexContext, box_: &'a FlexItemBox) -> Self {
        let containing_block = IndefiniteContainingBlock::from(flex_context.containing_block);
        let content_box_sizes_and_pbm = box_
            .independent_formatting_context
            .layout_style()
            .content_box_sizes_and_padding_border_margin(&containing_block);
        box_.to_flex_item(
            flex_context.layout_context,
            &containing_block,
            &content_box_sizes_and_pbm,
            &flex_context.config,
            &|| flex_context,
        )
    }
}

/// Whether an item with a computed preferred cross size of `auto` will stretch
/// to fill the cross size of its flex line.
/// <https://drafts.csswg.org/css-flexbox/#stretched>
fn item_with_auto_cross_size_stretches_to_line_size(
    align_self: AlignItems,
    margin: &FlexRelativeSides<AuOrAuto>,
) -> bool {
    align_self.0.value() == AlignFlags::STRETCH &&
        !margin.cross_start.is_auto() &&
        !margin.cross_end.is_auto()
}

/// "Collect flex items into flex lines"
/// <https://drafts.csswg.org/css-flexbox/#algo-line-break>
fn do_initial_flex_line_layout<'items>(
    flex_context: &FlexContext,
    container_main_size: Au,
    flex_item_boxes: &'items Vec<AtomicRef<'items, FlexItemBox>>,
    main_gap: Au,
) -> Vec<InitialFlexLineLayout<'items>> {
    let construct_line = |items: Vec<FlexItem<'items>>| {
        InitialFlexLineLayout::new(flex_context, items, container_main_size, main_gap)
    };

    // Sanderling: parallelize `FlexItem::new` across Rayon threads for large flex containers
    // (both single-line and multi-line) since each item's intrinsic sizing is independent.
    let items: Vec<FlexItem<'items>> = if flex_context.layout_context.should_parallelize_layout(
        flex_item_boxes
            .iter()
            .map(|item_box| item_box.independent_formatting_context.subtree_size()),
    ) {
        flex_item_boxes
            .par_iter()
            .map(|item_box| FlexItem::new(flex_context, item_box))
            .collect()
    } else {
        flex_item_boxes
            .iter()
            .map(|item_box| FlexItem::new(flex_context, item_box))
            .collect()
    };

    if flex_context.config.container_is_single_line {
        return vec![construct_line(items)];
    }

    let mut lines = Vec::new();
    let mut line_items = Vec::new();
    let mut line_size_so_far = Au::zero();

    for item in items {
        let item_size = item.hypothetical_main_size + item.pbm_auto_is_zero.main;

        // Compute the size the line would be if we added this item.
        let mut line_size_would_be = line_size_so_far + item_size;
        if !line_items.is_empty() {
            line_size_would_be += main_gap;
        }

        let item_fits = line_size_would_be <= container_main_size;
        if item_fits || line_items.is_empty() {
            line_items.push(item);
            line_size_so_far = line_size_would_be;
        } else {
            lines.push(std::mem::take(&mut line_items));
            line_items.push(item);
            line_size_so_far = item_size;
        }
    }

    // We didn't reach the end of the last line, so add all remaining items there.
    lines.push(line_items);

    let job_sizes = lines
        .iter()
        .map(|line| line.iter().map(FlexItem::subtree_size).sum());
    if flex_context
        .layout_context
        .should_parallelize_layout(job_sizes)
    {
        lines.par_drain(..).map(construct_line).collect()
    } else {
        lines.into_iter().map(construct_line).collect()
    }
}

/// The result of splitting the flex items into lines using their intrinsic sizes and doing an
/// initial layout of each item. A final layout may still need to happen after this is produced
/// to handle stretching.
struct InitialFlexLineLayout<'a> {
    /// The items that are placed in this line.
    items: Vec<FlexLineItem<'a>>,

    /// The initial size of this flex line, not taking into account `align-content: stretch`.
    line_size: FlexRelativeVec2<Au>,

    /// The free space available to this line after the initial layout.
    free_space_in_main_axis: Au,

    /// Sanderling: whether flexible-length resolution entered shrinking mode (negative initial
    /// free space or overflow of hypothetical main sizes).
    did_shrink: bool,

    /// Sanderling: whether the cross size of the line comes from the sizes of the container.
    has_forced_cross_size: bool,
}

impl InitialFlexLineLayout<'_> {
    fn new<'items>(
        flex_context: &FlexContext,
        items: Vec<FlexItem<'items>>,
        container_main_size: Au,
        main_gap: Au,
    ) -> InitialFlexLineLayout<'items> {
        let item_count = items.len();
        let (item_used_main_sizes, free_space_in_main_axis, did_shrink) =
            Self::resolve_flexible_lengths(
                &items,
                container_main_size - main_gap * (item_count as i32 - 1),
            );

        // https://drafts.csswg.org/css-flexbox/#algo-cross-item
        //
        // When the cross size of the line is already known, the items whose used cross size
        // doesn't depend on their layout are laid out with it directly, instead of being laid
        // out once to find their hypothetical cross size and then again with their used size.
        let line_cross_size_before_layout = Self::cross_size_before_layout(flex_context);
        let layout_item = |(item, used_main_size): (FlexItem<'items>, Au)| {
            let used_cross_size = line_cross_size_before_layout.and_then(|line_cross_size| {
                item.used_cross_size_before_layout(flex_context, used_main_size, line_cross_size)
            });
            let layout_result = item.layout(used_main_size, flex_context, used_cross_size);
            FlexLineItem {
                item,
                layout_result,
                used_main_size,
            }
        };
        let items: Vec<_> = if flex_context
            .layout_context
            .should_parallelize_layout(items.iter().map(FlexItem::subtree_size))
        {
            items
                .into_par_iter()
                .zip(item_used_main_sizes.into_par_iter())
                .map(layout_item)
                .collect()
        } else {
            items
                .into_iter()
                .zip(item_used_main_sizes)
                .map(layout_item)
                .collect()
        };

        // https://drafts.csswg.org/css-flexbox/#algo-cross-line
        let (line_cross_size, has_forced_cross_size) = Self::cross_size(&items, flex_context);
        let line_size = FlexRelativeVec2 {
            main: container_main_size,
            cross: line_cross_size,
        };

        InitialFlexLineLayout {
            items,
            line_size,
            free_space_in_main_axis,
            did_shrink,
            has_forced_cross_size,
        }
    }

    /// Return the *main size* of each item, the line’s remaining free space, and whether shrink
    /// mode had negative free space.
    /// <https://drafts.csswg.org/css-flexbox/#resolve-flexible-lengths>
    fn resolve_flexible_lengths<'items>(
        items: &'items [FlexItem<'items>],
        container_main_size: Au,
    ) -> (Vec<Au>, Au, bool) {
        struct FlexibleLengthResolutionItem<'items> {
            item: &'items FlexItem<'items>,
            frozen: Cell<bool>,
            target_main_size: Cell<Au>,
            flex_factor: f32,
            min_max_violation_kind: Cell<Ordering>,
        }

        // > 1. Determine the used flex factor. Sum the outer hypothetical main sizes of all
        // > items on the line. If the sum is less than the flex container’s inner main
        // > size, use the flex grow factor for the rest of this algorithm; otherwise, use
        // > the flex shrink factor.
        let outer_hypothetical_main_sizes_sum: Au = items
            .iter()
            .map(|item| item.hypothetical_main_size + item.pbm_auto_is_zero.main)
            .sum();
        let grow = outer_hypothetical_main_sizes_sum < container_main_size;

        let mut frozen_count = 0;
        let items: Vec<_> = items
            .iter()
            .map(|item| {
                // > 2. Each item in the flex line has a target main size, initially set to its
                // > flex base size. Each item is initially unfrozen and may become frozen.
                let target_main_size = Cell::new(item.flex_base_size);

                // > 3. Size inflexible items. Freeze, setting its target main size to its hypothetical main size…
                // > - any item that has a flex factor of zero
                // > - if using the flex grow factor: any item that has a flex base size
                // >   greater than its hypothetical main size
                // > - if using the flex shrink factor: any item that has a flex base size
                // >   smaller than its hypothetical main size
                let flex_factor = if grow {
                    item.box_.style().get_position().flex_grow.0
                } else {
                    item.box_.style().get_position().flex_shrink.0
                };

                let is_inflexible = flex_factor == 0. ||
                    if grow {
                        item.flex_base_size > item.hypothetical_main_size
                    } else {
                        item.flex_base_size < item.hypothetical_main_size
                    };

                let frozen = Cell::new(false);
                if is_inflexible {
                    frozen_count += 1;
                    frozen.set(true);
                    target_main_size.set(item.hypothetical_main_size);
                }

                FlexibleLengthResolutionItem {
                    item,
                    frozen,
                    target_main_size,
                    flex_factor,
                    // The actual violation will be computed later.
                    min_max_violation_kind: Cell::new(Ordering::Equal),
                }
            })
            .collect();

        let unfrozen_items = || items.iter().filter(|item| !item.frozen.get());
        let main_sizes = |items: Vec<FlexibleLengthResolutionItem>| {
            items
                .into_iter()
                .map(|item| item.target_main_size.get())
                .collect()
        };

        // https://drafts.csswg.org/css-flexbox/#initial-free-space
        // > 4. Calculate initial free space. Sum the outer sizes of all items on the line, and
        // > subtract this from the flex container’s inner main size. For frozen items, use
        // > their outer target main size; for other items, use their outer flex base size.
        let free_space = |all_items_frozen| {
            let items_size = items
                .iter()
                .map(|item| {
                    item.item.pbm_auto_is_zero.main +
                        if all_items_frozen || item.frozen.get() {
                            item.target_main_size.get()
                        } else {
                            item.item.flex_base_size
                        }
                })
                .sum();
            container_main_size - items_size
        };

        let initial_free_space = free_space(false);
        let did_shrink =
            outer_hypothetical_main_sizes_sum > container_main_size || initial_free_space < Au::zero();
        loop {
            // https://drafts.csswg.org/css-flexbox/#remaining-free-space
            let mut remaining_free_space = free_space(false);
            // > 5. a. Check for flexible items. If all the flex items on the line are
            // >       frozen, free space has been distributed; exit this loop.
            if frozen_count >= items.len() {
                return (main_sizes(items), remaining_free_space, did_shrink);
            }

            // > 5. b. Calculate the remaining free space as for initial free space, above. If the
            // > sum of the unfrozen flex items’ flex factors is less than one, multiply the
            // > initial free space by this sum. If the magnitude of this value is less than
            // > the magnitude of the remaining free space, use this as the remaining free
            // > space.
            let unfrozen_items_flex_factor_sum =
                unfrozen_items().map(|item| item.flex_factor).sum();
            if unfrozen_items_flex_factor_sum < 1. {
                let multiplied = initial_free_space.scale_by(unfrozen_items_flex_factor_sum);
                if multiplied.abs() < remaining_free_space.abs() {
                    remaining_free_space = multiplied
                }
            }

            // > 5. c. If the remaining free space is non-zero, distribute it proportional
            // to the flex factors:
            //
            // FIXME: is it a problem if floating point precision errors accumulate
            // and we get not-quite-zero remaining free space when we should get zero here?
            if !remaining_free_space.is_zero() {
                // > If using the flex grow factor:
                // > For every unfrozen item on the line, find the ratio of the item’s flex grow factor to
                // > the sum of the flex grow factors of all unfrozen items on the line. Set the item’s
                // > target main size to its flex base size plus a fraction of the remaining free space
                // > proportional to the ratio.
                if grow {
                    // Sanderling: every item gets what is due up to its end, less what the items
                    // before it got. With each share cut to 1/60 of a pixel by itself, the last
                    // item ended before the end of the container.
                    let factors_sum: f64 =
                        unfrozen_items().map(|item| item.flex_factor as f64).sum();
                    let mut factors = 0.;
                    let mut given = Au::zero();
                    for item in unfrozen_items() {
                        factors += item.flex_factor as f64;
                        let due = if factors_sum > 0. {
                            Au((remaining_free_space.0 as f64 * (factors / factors_sum)) as i32)
                        } else {
                            Au::zero()
                        };
                        item.target_main_size
                            .set(item.item.flex_base_size + due - given);
                        given = due;
                    }
                // > If using the flex shrink factor
                // > For every unfrozen item on the line, multiply its flex shrink factor by its inner flex
                // > base size, and note this as its scaled flex shrink factor. Find the ratio of the
                // > item’s scaled flex shrink factor to the sum of the scaled flex shrink factors of all
                // > unfrozen items on the line. Set the item’s target main size to its flex base size
                // > minus a fraction of the absolute value of the remaining free space proportional to the
                // > ratio. Note this may result in a negative inner main size; it will be corrected in the
                // > next step.
                } else {
                    // https://drafts.csswg.org/css-flexbox/#scaled-flex-shrink-factor
                    let scaled_shrink_factor = |item: &FlexibleLengthResolutionItem| {
                        item.item.flex_base_size.scale_by(item.flex_factor)
                    };
                    let scaled_shrink_factors_sum: Au =
                        unfrozen_items().map(scaled_shrink_factor).sum();
                    if scaled_shrink_factors_sum > Au::zero() {
                        for item in unfrozen_items() {
                            let ratio = scaled_shrink_factor(item).0 as f32 /
                                scaled_shrink_factors_sum.0 as f32;
                            item.target_main_size.set(
                                item.item.flex_base_size -
                                    remaining_free_space.abs().scale_by(ratio),
                            );
                        }
                    }
                }
            }

            // > 5. d. Fix min/max violations. Clamp each non-frozen item’s target main size
            // > by its used min and max main sizes and floor its content-box size at zero.
            // > If the item’s target main size was made smaller by this, it’s a max
            // > violation. If the item’s target main size was made larger by this, it’s a
            // > min violation.
            let mut total_violation = Au::zero();
            for item in unfrozen_items() {
                let unclamped = item.target_main_size.get();
                let clamped = unclamped.clamp_between_extremums(
                    item.item.content_min_main_size,
                    item.item.content_max_main_size,
                );
                item.target_main_size.set(clamped);
                // We represent min violations with Ordering::Greater, and max violations
                // with Ordering::Less.
                item.min_max_violation_kind.set(clamped.cmp(&unclamped));
                total_violation += clamped - unclamped;
            }

            // > 5. e. Freeze over-flexed items. The total violation is the sum of the
            // > adjustments from the previous step ∑(clamped size - unclamped size). If the
            // > total violation is:
            // > - Zero:  Freeze all items.
            // > - Positive: Freeze all the items with min violations.
            // > - Negative:  Freeze all the items with max violations.
            match total_violation.cmp(&Au::zero()) {
                Ordering::Equal => {
                    // “Freeze all items.”
                    // Return instead, as that’s what the next loop iteration would do.
                    let remaining_free_space = free_space(true);
                    return (main_sizes(items), remaining_free_space, did_shrink);
                },
                total_violation_kind => {
                    for item in unfrozen_items() {
                        if item.min_max_violation_kind.get() == total_violation_kind {
                            item.frozen.set(true);
                            frozen_count += 1;
                        }
                    }
                },
            }
        }
    }

    /// The cross size of the flex line, if it's known before laying out its items.
    /// This is the case in single-line containers with a definite cross size.
    /// <https://drafts.csswg.org/css-flexbox/#algo-cross-line>
    fn cross_size_before_layout(flex_context: &FlexContext) -> Option<Au> {
        flex_context
            .container_inner_size_constraint
            .cross
            .to_definite()
            .filter(|_| flex_context.config.container_is_single_line)
    }

    /// <https://drafts.csswg.org/css-flexbox/#algo-cross-line>
    ///
    /// Sanderling: also says whether the items alone would have made the line another size.
    fn cross_size<'items>(
        items: &'items [FlexLineItem<'items>],
        flex_context: &FlexContext,
    ) -> (Au, bool) {
        if let Some(size) = Self::cross_size_before_layout(flex_context) {
            return (size, true);
        }

        let mut max_ascent = Au::zero();
        let mut max_descent = Au::zero();
        let mut max_outer_hypothetical_cross_size = Au::zero();
        for item in items.iter() {
            // TODO: check inline-axis is parallel to main axis, check no auto cross margins
            if matches!(
                item.item.align_self.0.value(),
                AlignFlags::BASELINE | AlignFlags::LAST_BASELINE
            ) {
                let baseline = item.get_or_synthesize_baseline_with_cross_size(
                    item.layout_result.hypothetical_cross_size,
                    &flex_context.config,
                );
                let hypothetical_margin_box_cross_size =
                    item.layout_result.hypothetical_cross_size + item.item.pbm_auto_is_zero.cross;
                max_ascent = max_ascent.max(baseline);
                max_descent = max_descent.max(hypothetical_margin_box_cross_size - baseline);
            } else {
                max_outer_hypothetical_cross_size = max_outer_hypothetical_cross_size.max(
                    item.layout_result.hypothetical_cross_size + item.item.pbm_auto_is_zero.cross,
                );
            }
        }

        // https://drafts.csswg.org/css-flexbox/#baseline-participation
        let largest = max_outer_hypothetical_cross_size.max(max_ascent + max_descent);
        let size = match flex_context.container_inner_size_constraint.cross {
            SizeConstraint::MinMax(min, max) if flex_context.config.container_is_single_line => {
                largest.clamp_between_extremums(min, max)
            },
            _ => largest,
        };
        (size, size != largest)
    }

    fn finish_with_final_cross_size(
        mut self,
        flex_context: &FlexContext,
        main_gap: Au,
        final_line_cross_size: Au,
    ) -> FinalFlexLineLayout {
        // FIXME: Collapse `visibility: collapse` items
        // This involves “restart layout from the beginning” with a modified second round,
        // which will make structuring the code… interesting.
        // https://drafts.csswg.org/css-flexbox/#algo-visibility

        // Distribute any remaining main free space to auto margins according to
        // https://drafts.csswg.org/css-flexbox/#algo-main-align.
        let auto_margins_count = self
            .items
            .iter()
            .map(|item| {
                item.item.margin.main_start.is_auto() as u32 +
                    item.item.margin.main_end.is_auto() as u32
            })
            .sum::<u32>();
        let (space_distributed_to_auto_main_margins, free_space_in_main_axis) =
            if self.free_space_in_main_axis > Au::zero() && auto_margins_count > 0 {
                (
                    self.free_space_in_main_axis / auto_margins_count as i32,
                    Au::zero(),
                )
            } else {
                (Au::zero(), self.free_space_in_main_axis)
            };

        // Determine the used cross size of each flex item
        // https://drafts.csswg.org/css-flexbox/#algo-stretch
        let item_count = self.items.len();
        let cross_axis = match flex_context.config.flex_axis {
            FlexAxis::Row => LogicalAxis::Block,
            FlexAxis::Column => LogicalAxis::Inline,
        };

        // Sanderling: parallelize cross-size resolution and stretch re-layouts across items in
        // large flex lines.
        let resolved_cross_sizes_and_margins: Vec<_> = if flex_context
            .layout_context
            .should_parallelize_layout(self.items.iter().map(|item| item.item.subtree_size()))
        {
            self.items
                .par_iter_mut()
                .map(|item| {
                    item.resolve_cross_size_and_margins(
                        flex_context,
                        cross_axis,
                        final_line_cross_size,
                        space_distributed_to_auto_main_margins,
                    )
                })
                .collect()
        } else {
            self.items
                .iter_mut()
                .map(|item| {
                    item.resolve_cross_size_and_margins(
                        flex_context,
                        cross_axis,
                        final_line_cross_size,
                        space_distributed_to_auto_main_margins,
                    )
                })
                .collect()
        };

        let mut shared_alignment_baseline = None;
        for (_, _, participating_baseline) in &resolved_cross_sizes_and_margins {
            if let Some(baseline) = *participating_baseline {
                shared_alignment_baseline =
                    Some(shared_alignment_baseline.unwrap_or(baseline).max(baseline));
            }
        }

        let mut block_dependence = FlexLineBlockDependence {
            column_did_shrink: self.did_shrink,
            ..Default::default()
        };
        let container_is_horizontal = flex_context.config.writing_mode.is_horizontal();
        for item in &self.items {
            let style = item.item.box_.style();
            let style_pos = style.get_position();
            let item_is_orthogonal = style.writing_mode.is_horizontal() != container_is_horizontal;
            let flex_basis_depends_on_block = flex_context.config.flex_axis == FlexAxis::Column &&
                match &style_pos.flex_basis {
                    FlexBasis::Content => false,
                    FlexBasis::Size(size) => match Size::<LengthPercentage>::from(size) {
                        Size::Stretch | Size::QuirkyStretch => true,
                        Size::Numeric(lp) | Size::FitContentFunction(lp) => lp.has_percentage(),
                        _ => false,
                    },
                };

            // Sanderling: an item whose layout only depends on its final block size gets the same one
            // if the container does. Neither does the size of the container matter for what is in an
            // item with a block size of its own. An item in a row can get its inline size from that
            // of the container if it has an aspect ratio, unless it has both sizes.
            let has_size = |sizes: &Sizes| matches!(sizes.preferred, Size::Numeric(_));
            let has_cross_size = has_size(&item.item.content_cross_sizes);
            let has_own_block_size = item
                .layout_result
                .containing_block_size
                .block_size()
                .is_some() &&
                match flex_context.config.flex_axis {
                    FlexAxis::Row => has_cross_size,
                    FlexAxis::Column => item.item.flex_base_size_is_definite,
                };
            let contents_depend_on_block_definiteness =
                item.layout_result.depends_on_block_constraints &&
                    item.layout_result.block_size_dependence == BlockSizeDependence::Full &&
                    !has_own_block_size;
            let shape_depends_on_block_definiteness = flex_context.config.flex_axis ==
                FlexAxis::Row &&
                item.item.preferred_aspect_ratio.is_some() &&
                !(has_cross_size && item.item.has_main_size);
            block_dependence.depends_on_block_definiteness |=
                item.item.depends_on_block_constraints ||
                    contents_depend_on_block_definiteness ||
                    item_is_orthogonal ||
                    shape_depends_on_block_definiteness ||
                    flex_basis_depends_on_block;

            if flex_context.config.flex_axis == FlexAxis::Column {
                block_dependence.column_can_grow_or_auto_margin |= style_pos.flex_grow.0 != 0.0 ||
                    item.item.margin.main_start.is_auto() ||
                    item.item.margin.main_end.is_auto();
                block_dependence.column_can_shrink |= style_pos.flex_shrink.0 != 0.0;
                block_dependence.column_did_shrink |=
                    item.used_main_size != item.item.hypothetical_main_size;
            } else {
                let item_stretches = match item.item.content_cross_sizes.preferred {
                    Size::Initial => item.item.automatic_cross_size == Size::Stretch,
                    Size::Stretch | Size::QuirkyStretch => true,
                    _ => false,
                };
                let align_depends_on_line_cross = !matches!(
                    item.item.align_self.0.value(),
                    AlignFlags::START | AlignFlags::STRETCH
                );
                block_dependence.row_item_depends_on_line_cross_size |= item_stretches ||
                    align_depends_on_line_cross ||
                    item.item.margin.cross_start.is_auto() ||
                    item.item.margin.cross_end.is_auto();
            }
        }

        // Align the items along the main-axis per justify-content.
        // Implement fallback alignment.
        //
        // In addition to the spec at https://www.w3.org/TR/css-align-3/ this implementation follows
        // the resolution of https://github.com/w3c/csswg-drafts/issues/10154
        let resolved_justify_content: AlignFlags = {
            let justify_content_style = flex_context.config.justify_content.primary();

            // Inital values from the style system
            let inline_axis_is_main_axis = flex_context.config.flex_axis == FlexAxis::Row;
            let line_left_is_inline_start =
                flex_context.config.writing_mode.line_left_is_inline_start();
            let mut resolved_justify_content = match justify_content_style.value() {
                // On the inline axis `left`/`right` are line-left/line-right.
                // https://drafts.csswg.org/css-align/#valdef-justify-content-left
                AlignFlags::LEFT if inline_axis_is_main_axis => {
                    if line_left_is_inline_start {
                        AlignFlags::START
                    } else {
                        AlignFlags::END
                    }
                },
                // https://drafts.csswg.org/css-align/#valdef-justify-content-right
                AlignFlags::RIGHT if inline_axis_is_main_axis => {
                    if line_left_is_inline_start {
                        AlignFlags::END
                    } else {
                        AlignFlags::START
                    }
                },
                // Sanderling: columns of vertical boxes are side by side.
                AlignFlags::LEFT | AlignFlags::RIGHT
                    if flex_context.config.writing_mode.is_vertical() =>
                {
                    let is_left = justify_content_style.value() == AlignFlags::LEFT;
                    match is_left == flex_context.config.writing_mode.is_vertical_lr() {
                        true => AlignFlags::START,
                        false => AlignFlags::END,
                    }
                },
                // On the block axis these keywords are not parallel with the
                // left-right axis, so they behave as `start`.
                AlignFlags::LEFT | AlignFlags::RIGHT => AlignFlags::START,
                justify_content => justify_content,
            };
            let mut is_safe = justify_content_style.flags() == AlignFlags::SAFE;

            // Fallback occurs in two cases:

            // 1. If there is only a single item being aligned and alignment is a distributed alignment keyword
            //    https://www.w3.org/TR/css-align-3/#distribution-values
            if item_count <= 1 || free_space_in_main_axis <= Au::zero() {
                (resolved_justify_content, is_safe) = match resolved_justify_content {
                    AlignFlags::STRETCH => (AlignFlags::FLEX_START, false),
                    // Sanderling: this one isn't safe in other browsers.
                    AlignFlags::SPACE_BETWEEN => (AlignFlags::FLEX_START, false),
                    AlignFlags::SPACE_AROUND => (AlignFlags::CENTER, true),
                    AlignFlags::SPACE_EVENLY => (AlignFlags::CENTER, true),
                    _ => (resolved_justify_content, is_safe),
                }
            };

            // 2. If free space is negative the "safe" alignment variants all fallback to Start alignment
            if free_space_in_main_axis <= Au::zero() && is_safe {
                resolved_justify_content = AlignFlags::START;
            }

            resolved_justify_content
        };

        // Implement "unsafe" alignment. "safe" alignment is handled by the fallback process above.
        let main_start_position = match resolved_justify_content {
            // Sanderling: positions count from where the main axis starts. That is the end of the
            // inline or block axis if the direction is reversed, which `start` and `end` go by.
            AlignFlags::FLEX_START => Au::zero(),
            AlignFlags::FLEX_END => free_space_in_main_axis,
            AlignFlags::START | AlignFlags::END => {
                let is_start = resolved_justify_content == AlignFlags::START;
                match is_start == flex_context.config.flex_direction_is_reversed {
                    true => free_space_in_main_axis,
                    false => Au::zero(),
                }
            },
            AlignFlags::CENTER => free_space_in_main_axis / 2,
            AlignFlags::STRETCH => Au::zero(),
            AlignFlags::SPACE_BETWEEN => Au::zero(),
            AlignFlags::SPACE_AROUND => (free_space_in_main_axis / item_count as i32) / 2,
            AlignFlags::SPACE_EVENLY => free_space_in_main_axis / (item_count + 1) as i32,

            // TODO: Implement all alignments. Note: not all alignment values are valid for content distribution
            _ => Au::zero(),
        };

        let item_main_interval = match resolved_justify_content {
            AlignFlags::START => Au::zero(),
            AlignFlags::FLEX_START => Au::zero(),
            AlignFlags::END => Au::zero(),
            AlignFlags::FLEX_END => Au::zero(),
            AlignFlags::CENTER => Au::zero(),
            AlignFlags::STRETCH => Au::zero(),
            AlignFlags::SPACE_BETWEEN => free_space_in_main_axis / (item_count - 1) as i32,
            AlignFlags::SPACE_AROUND => free_space_in_main_axis / item_count as i32,
            AlignFlags::SPACE_EVENLY => free_space_in_main_axis / (item_count + 1) as i32,

            // TODO: Implement all alignments. Note: not all alignment values are valid for content distribution
            _ => Au::zero(),
        };
        let item_main_interval = item_main_interval + main_gap;

        let mut all_baselines = Baselines::default();
        let mut main_position_cursor = main_start_position;

        let items = std::mem::take(&mut self.items);
        let item_fragments = izip!(items, resolved_cross_sizes_and_margins)
            .map(|(item, (item_used_cross_size, item_margin, _))| {
                let item_used_size = FlexRelativeVec2 {
                    main: item.used_main_size,
                    cross: item_used_cross_size,
                };
                item.collect_fragment(
                    &self,
                    item_used_size,
                    item_margin,
                    item_main_interval,
                    final_line_cross_size,
                    &shared_alignment_baseline,
                    flex_context,
                    &mut all_baselines,
                    &mut main_position_cursor,
                )
            })
            .collect();

        FinalFlexLineLayout {
            item_fragments,
            all_baselines,
            shared_alignment_baseline,
            block_dependence,
        }
    }
}

impl FlexItem<'_> {
    /// Return the hypothetical cross size together with laid out contents of the fragment.
    /// From <https://drafts.csswg.org/css-flexbox/#algo-cross-item>:
    /// > performing layout as if it were an in-flow block-level box with the used main
    /// > size and the given available space, treating `auto` as `fit-content`.
    #[servo_tracing::instrument(
        name = "FlexItem::layout",
        skip_all,
        fields(
            self_address = self as *const _ as usize,
            box_address = self.box_ as *const _ as usize,
        )
    )]

    fn layout(
        &self,
        used_main_size: Au,
        flex_context: &FlexContext,
        used_cross_size_override: Option<Au>,
    ) -> FlexItemLayoutResult {
        let containing_block = flex_context.containing_block;
        let independent_formatting_context = &self.box_.independent_formatting_context;
        let is_table = independent_formatting_context.is_table();
        let mut positioning_context = PositioningContext::default();
        let flex_axis = flex_context.config.flex_axis;
        let cross_axis_is_item_block_axis = flex_axis == FlexAxis::Row;

        let (inline_size, block_size) = if cross_axis_is_item_block_axis {
            let cross_size = match used_cross_size_override {
                Some(s) => SizeConstraint::Definite(s),
                None => {
                    let inline_stretch_size =
                        containing_block.inline_stretch_size(self.pbm_auto_is_zero.main);
                    let block_stretch_size =
                        containing_block.block_stretch_size(self.pbm_auto_is_zero.cross);
                    let tentative_block_content_size = independent_formatting_context
                        .tentative_block_content_size(
                            self.preferred_aspect_ratio,
                            inline_stretch_size,
                        );
                    if let Some(block_content_size) = tentative_block_content_size {
                        SizeConstraint::Definite(self.content_cross_sizes.resolve(
                            LogicalAxis::Block,
                            Size::FitContent,
                            Au::zero,
                            block_stretch_size,
                            || block_content_size,
                            is_table,
                            || None, /* ratio_dependent_block_size */
                        ))
                    } else if let Some(ratio_dependent_block_size) =
                        compute_ratio_dependent_block_size(
                            self.preferred_aspect_ratio,
                            used_main_size,
                        )
                    {
                        SizeConstraint::Definite(self.content_cross_sizes.resolve(
                            LogicalAxis::Block,
                            Size::FitContent,
                            Au::zero,
                            block_stretch_size,
                            ContentSizes::default,
                            is_table,
                            || Some(ratio_dependent_block_size),
                        ))
                    } else {
                        self.content_cross_sizes.resolve_extrinsic(
                            Size::FitContent,
                            Au::zero(),
                            block_stretch_size,
                        )
                    }
                },
            };
            (used_main_size, cross_size)
        } else {
            let cross_size = used_cross_size_override.unwrap_or_else(|| {
                let stretch_size =
                    containing_block.inline_stretch_size(self.pbm_auto_is_zero.cross);
                self.content_cross_sizes.resolve(
                    LogicalAxis::Inline,
                    Size::FitContent,
                    Au::zero,
                    stretch_size,
                    || self.inline_content_sizes(flex_context, used_main_size),
                    is_table,
                    || None, /* ratio_dependent_block_size */
                )
            });
            // The main size of a flex item is considered to be definite if its flex basis is definite
            // or the flex container has a definite main size.
            // <https://drafts.csswg.org/css-flexbox-1/#definite-sizes>
            //
            // Each grid area’s width and height are considered definite
            // when laying out the grid items into their respective containing blocks,
            // after the grid is sized.
            // <https://drafts.csswg.org/css-grid-1/#layout-algorithm>
            let is_grid = self.box_.independent_formatting_context.is_grid();
            let main_size = if is_grid ||
                self.flex_base_size_is_definite ||
                flex_context
                    .container_inner_size_constraint
                    .main
                    .is_definite()
            {
                SizeConstraint::Definite(used_main_size)
            } else {
                SizeConstraint::MinMax(self.content_min_main_size, self.content_max_main_size)
            };
            (cross_size, main_size)
        };

        let item_style = independent_formatting_context.style();
        let item_as_containing_block = ContainingBlock {
            size: ContainingBlockSize::new(inline_size, block_size),
            style: item_style,
        };

        let lazy_block_size = if !cross_axis_is_item_block_axis {
            used_main_size.into()
        } else if let Some(cross_size) = used_cross_size_override {
            cross_size.into()
        } else {
            LazySize::new(
                &self.content_cross_sizes,
                LogicalAxis::Block,
                Size::FitContent,
                Au::zero,
                containing_block.block_stretch_size(self.pbm_auto_is_zero.cross),
                is_table,
                compute_ratio_dependent_block_size(self.preferred_aspect_ratio, inline_size),
            )
        };

        let layout = independent_formatting_context.layout(
            flex_context.layout_context,
            &mut positioning_context,
            &item_as_containing_block,
            containing_block,
            self.preferred_aspect_ratio,
            &lazy_block_size,
        );
        let IndependentFormattingContextLayoutResult {
            fragments,
            content_block_size,
            baselines: content_box_baselines,
            depends_on_block_constraints,
            specific_layout_info,
            ..
        } = layout;

        let hypothetical_cross_size = if cross_axis_is_item_block_axis {
            lazy_block_size.resolve(|| content_block_size)
        } else {
            inline_size
        };

        let resolved_block_size = if cross_axis_is_item_block_axis {
            hypothetical_cross_size
        } else {
            used_main_size
        };
        let old_content_size = LogicalVec2 {
            inline: inline_size,
            block: resolved_block_size,
        };

        let item_inline_axis_is_horizontal = item_style.writing_mode.is_horizontal();
        let container_inline_axis_is_horizontal = flex_context.config.writing_mode.is_horizontal();
        let container_main_axis_is_horizontal = match flex_axis {
            FlexAxis::Row => container_inline_axis_is_horizontal,
            FlexAxis::Column => !container_inline_axis_is_horizontal,
        };
        let item_inline_axis_parallel_to_container_inline_axis =
            item_inline_axis_is_horizontal == container_inline_axis_is_horizontal;
        let item_inline_axis_parallel_to_container_main_axis =
            item_inline_axis_is_horizontal == container_main_axis_is_horizontal;

        let content_baselines_relative_to_margin_box = content_box_baselines.offset(
            self.margin.cross_start.auto_is(Au::zero) +
                self.padding.cross_start +
                self.border.cross_start,
        );

        let content_baselines_for_parent_relative_to_margin_box =
            if item_inline_axis_parallel_to_container_inline_axis {
                content_baselines_relative_to_margin_box
            } else {
                Baselines::default()
            };

        let flex_alignment_baseline_relative_to_margin_box =
            if item_inline_axis_parallel_to_container_main_axis {
                match self.align_self.0.value() {
                    // ‘baseline’ computes to ‘first baseline’.
                    AlignFlags::BASELINE => content_baselines_relative_to_margin_box.first,
                    AlignFlags::LAST_BASELINE => content_baselines_relative_to_margin_box.last,
                    _ => None,
                }
            } else {
                None
            };

        FlexItemLayoutResult {
            hypothetical_cross_size,
            fragments,
            positioning_context,
            content_baselines_for_parent_relative_to_margin_box,
            flex_alignment_baseline_relative_to_margin_box,
            content_block_size,
            containing_block_size: item_as_containing_block.size,
            depends_on_block_constraints,
            block_size_dependence: independent_formatting_context
                .base
                .block_size_dependence_of_cached_layout(),
            specific_layout_info,
            raw_baselines: content_box_baselines,
            old_content_size,
            used_cross_size_override,
        }
    }

    /// Sanderling: how the block size came about in the layout that [`Self::layout`] made for the
    /// same sizes. Only a layout root needs this, so it is not worked out for each layout.
    fn block_size_policy(
        &self,
        flex_context: &FlexContext,
        used_main_size: Au,
        used_cross_size_override: Option<Au>,
        content_block_size: Au,
    ) -> InFlowBlockSizePolicy {
        let containing_block = flex_context.containing_block;
        let independent_formatting_context = &self.box_.independent_formatting_context;
        let is_table = independent_formatting_context.is_table();
        let item_style = independent_formatting_context.style();
        let cross_axis_is_item_block_axis = flex_context.config.flex_axis == FlexAxis::Row;
        let is_intrinsic_lp = |size: &Size<LengthPercentage>| {
            matches!(
                size,
                Size::MinContent | Size::MaxContent | Size::FitContent | Size::FitContentFunction(_)
            )
        };
        let is_intrinsic_au = |size: Size<Au>| {
            matches!(
                size,
                Size::MinContent | Size::MaxContent | Size::FitContent | Size::FitContentFunction(_)
            )
        };
        if !cross_axis_is_item_block_axis {
            let min_block = item_style.min_box_size(flex_context.config.writing_mode).block;
            let max_block = item_style.max_box_size(flex_context.config.writing_mode).block;
            let min_block_is_extrinsic = !is_intrinsic_lp(&min_block) &&
                (!min_block.is_initial() ||
                    item_style.establishes_scroll_container(self.box_.base_fragment_info().flags));
            if self.flex_base_size_is_definite &&
                min_block_is_extrinsic &&
                !is_intrinsic_lp(&max_block) &&
                !is_table
            {
                InFlowBlockSizePolicy::ExtrinsicFixed(used_main_size)
            } else {
                InFlowBlockSizePolicy::StretchedFixed {
                    fixed: used_main_size,
                    old_content_block_size: content_block_size,
                }
            }
        } else if let Some(cross_size) = used_cross_size_override {
            InFlowBlockSizePolicy::StretchedFixed {
                fixed: cross_size,
                old_content_block_size: content_block_size,
            }
        } else {
            // Here, the main size is the inline size.
            let ratio_dependent_block_size =
                compute_ratio_dependent_block_size(self.preferred_aspect_ratio, used_main_size);
            let block_size_is_extrinsic =
                matches!(self.content_cross_sizes.preferred, Size::Numeric(_)) &&
                    !is_intrinsic_au(self.content_cross_sizes.min) &&
                    !is_intrinsic_au(self.content_cross_sizes.max) &&
                    ratio_dependent_block_size.is_none() &&
                    !is_table;
            InFlowBlockSizePolicy::Deferred {
                sizes: self.content_cross_sizes.clone(),
                automatic_size: Size::FitContent,
                stretch_size: containing_block.block_stretch_size(self.pbm_auto_is_zero.cross),
                ratio_dependent_block_size,
                old_content_block_size: content_block_size,
                must_match_raw_content_block_size: !block_size_is_extrinsic,
            }
        }
    }

    /// Returns the distance from the baseline relative to the cross-start edge of the margin box
    /// along the cross axis.
    fn synthesized_baseline_relative_to_margin_box(
        &self,
        content_size: Au,
        config: &FlexContainerConfig,
    ) -> Au {
        let own_writing_mode = self.box_.style().writing_mode;
        // https://drafts.csswg.org/css-flexbox/#valdef-align-items-baseline
        // > If the item does not have a baseline in the necessary axis,
        // > then one is synthesized from the flex item’s border box.
        // Note: This is the case when this function is called.

        // https://drafts.csswg.org/css-align-3/#synthesize-baseline
        // > To synthesize baselines from a rectangle (or two parallel lines),
        // > synthesize the alphabetic baseline from the line-under.
        let distance_from_cross_start_to_line_under = |writing_mode: WritingMode| -> Au {
            // The different positions for line-under depending on the writing mode are defined
            // in https://drafts.csswg.org/css-writing-modes-4/#logical-to-physical.
            // FIXME: This needs to handle "writing-mode: sideways-lr" once that is
            // enabled in stylo.
            let line_under_edge_is_on_same_side_as_cross_start = (writing_mode.is_horizontal() &&
                config.flex_wrap_is_reversed) ||
                (writing_mode.is_vertical_lr() != config.flex_wrap_is_reversed);
            if line_under_edge_is_on_same_side_as_cross_start {
                // line-under edge is the bottom border edge and cross axis goes bottom->top
                // OR
                // line-under edge is the left border edge and cross axis goes left->right
                // OR
                // line-under edge is the right border edge and cross axis goes right->left
                self.margin.cross_start.auto_is(Au::zero)
            } else {
                // line-under edge is the bottom border edge and cross axis goes top->bottom
                // OR
                // line-under edge is the right border edge and cross axis goes left->right
                // OR
                // line-under edge is the left border edge and cross axis goes right->left
                content_size +
                    self.margin.cross_start.auto_is(Au::zero) +
                    self.padding.cross_sum() +
                    self.border.cross_sum()
            }
        };

        // > In general, the writing mode of the box, shape, or other object being aligned is used
        // > to determine the line-under and line-over edges for synthesis.
        // > However, when that writing mode’s block flow direction is parallel to the axis of the
        // > alignment context, an axis-compatible writing mode must be assumed:
        // > * If the box establishing the alignment context has a block flow direction that is orthogonal
        // >   to the axis of the alignment context, use its writing mode.
        // > * Otherwise:
        // >   * If the box’s own writing mode is vertical, assume horizontal-tb.
        // >   * If the box’s own writing mode is horizontal, assume vertical-lr if direction is ltr
        // >     and vertical-rl if direction is rtl.
        let block_flow_direction_is_orthogonal_to_main_axis = |writing_mode: WritingMode| {
            writing_mode.is_vertical() != (config.flex_axis == FlexAxis::Row)
        };
        if block_flow_direction_is_orthogonal_to_main_axis(own_writing_mode) {
            distance_from_cross_start_to_line_under(own_writing_mode)
        } else if block_flow_direction_is_orthogonal_to_main_axis(config.writing_mode) {
            distance_from_cross_start_to_line_under(config.writing_mode)
        } else if own_writing_mode.is_vertical() {
            distance_from_cross_start_to_line_under(WritingMode::WRITING_MODE_HORIZONTAL_TB)
        } else {
            let used_writing_mode = match own_writing_mode.is_bidi_ltr() {
                true => WritingMode::WRITING_MODE_VERTICAL_LR,
                false => WritingMode::WRITING_MODE_VERTICAL_RL,
            };

            distance_from_cross_start_to_line_under(used_writing_mode)
        }
    }

    fn subtree_size(&self) -> usize {
        self.box_.independent_formatting_context.subtree_size()
    }

    /// Return the cross-start, cross-end, main-start, and main-end margins, with `auto` values resolved.
    /// See:
    ///
    /// - <https://drafts.csswg.org/css-flexbox/#algo-cross-margins>
    /// - <https://drafts.csswg.org/css-flexbox/#algo-main-align>
    fn resolve_auto_margins(
        &self,
        flex_context: &FlexContext,
        line_cross_size: Au,
        item_cross_content_size: Au,
        space_distributed_to_auto_main_margins: Au,
    ) -> FlexRelativeSides<Au> {
        let main_start = self
            .margin
            .main_start
            .auto_is(|| space_distributed_to_auto_main_margins);
        let main_end = self
            .margin
            .main_end
            .auto_is(|| space_distributed_to_auto_main_margins);

        let auto_count = match (self.margin.cross_start, self.margin.cross_end) {
            (AuOrAuto::LengthPercentage(cross_start), AuOrAuto::LengthPercentage(cross_end)) => {
                return FlexRelativeSides {
                    cross_start,
                    cross_end,
                    main_start,
                    main_end,
                };
            },
            (AuOrAuto::Auto, AuOrAuto::Auto) => 2,
            _ => 1,
        };
        let outer_cross_size = self.pbm_auto_is_zero.cross + item_cross_content_size;
        let available = line_cross_size - outer_cross_size;
        let cross_start;
        let cross_end;
        if available > Au::zero() {
            let each_auto_margin = available / auto_count;
            cross_start = self.margin.cross_start.auto_is(|| each_auto_margin);
            cross_end = self.margin.cross_end.auto_is(|| each_auto_margin);
        } else {
            // “the block-start or inline-start margin (whichever is in the cross axis)”
            // This margin is the cross-end on iff `flex-wrap` is `wrap-reverse`,
            // cross-start otherwise.
            // We know this because:
            // https://drafts.csswg.org/css-flexbox/#flex-wrap-property
            // “For the values that are not wrap-reverse,
            //  the cross-start direction is equivalent to
            //  either the inline-start or block-start direction of the current writing mode
            //  (whichever is in the cross axis)
            //  and the cross-end direction is the opposite direction of cross-start.
            //  When flex-wrap is wrap-reverse,
            //  the cross-start and cross-end directions are swapped.”
            let flex_wrap = flex_context.containing_block.style.get_position().flex_wrap;
            let flex_wrap_reverse = match flex_wrap {
                FlexWrap::NOWRAP | FlexWrap::WRAP => false,
                FlexWrap::WRAP_REVERSE => true,
                _ => unreachable!("FlexWrap::BALANCE should be disabled"),
            };
            // “if the block-start or inline-start margin (whichever is in the cross axis) is auto,
            //  set it to zero. Set the opposite margin so that the outer cross size of the item
            //  equals the cross size of its flex line.”
            if flex_wrap_reverse {
                cross_start = self.margin.cross_start.auto_is(|| available);
                cross_end = self.margin.cross_end.auto_is(Au::zero);
            } else {
                cross_start = self.margin.cross_start.auto_is(Au::zero);
                cross_end = self.margin.cross_end.auto_is(|| available);
            }
        }

        FlexRelativeSides {
            cross_start,
            cross_end,
            main_start,
            main_end,
        }
    }

    /// Return the coordinate of the cross-start side of the content area
    fn align_along_cross_axis(
        &self,
        margin: &FlexRelativeSides<Au>,
        used_cross_size: &Au,
        line_cross_size: Au,
        propagated_baseline: Au,
        max_propagated_baseline: Au,
        wrap_reverse: bool,
    ) -> Au {
        let ending_alignment = line_cross_size - *used_cross_size - self.pbm_auto_is_zero.cross;
        let outer_cross_start =
            if self.margin.cross_start.is_auto() || self.margin.cross_end.is_auto() {
                Au::zero()
            } else {
                match self.align_self.0.value() {
                    AlignFlags::STRETCH => Au::zero(),
                    AlignFlags::CENTER | AlignFlags::ANCHOR_CENTER => ending_alignment / 2,
                    AlignFlags::BASELINE | AlignFlags::LAST_BASELINE => {
                        max_propagated_baseline - propagated_baseline
                    },
                    AlignFlags::START => {
                        if !wrap_reverse {
                            Au::zero()
                        } else {
                            ending_alignment
                        }
                    },
                    AlignFlags::END => {
                        if !wrap_reverse {
                            ending_alignment
                        } else {
                            Au::zero()
                        }
                    },
                    _ => Au::zero(),
                }
            };
        outer_cross_start + margin.cross_start + self.border.cross_start + self.padding.cross_start
    }

    #[inline]
    fn inline_content_sizes(&self, flex_context: &FlexContext, block_size: Au) -> ContentSizes {
        self.box_.inline_content_sizes(
            flex_context,
            SizeConstraint::Definite(block_size),
            self.preferred_aspect_ratio,
        )
    }

    /// The used cross size of this item in a flex line with the given cross size.
    /// <https://drafts.csswg.org/css-flexbox/#algo-stretch>
    fn used_cross_size(
        &self,
        cross_axis: LogicalAxis,
        line_cross_size: Au,
        get_content_size: impl FnOnce() -> ContentSizes,
        ratio_dependent_block_size: Option<RatioDependentBlockSize>,
    ) -> Au {
        self.content_cross_sizes.resolve(
            cross_axis,
            self.automatic_cross_size,
            Au::zero,
            Some(Au::zero().max(line_cross_size - self.pbm_auto_is_zero.cross)),
            get_content_size,
            // Tables have a special sizing in the block axis in that handles collapsed rows,
            // but it would prevent stretching. So we only recognize tables in the inline axis.
            // The interaction of collapsed table tracks and the flexbox algorithms is unclear,
            // see https://github.com/w3c/csswg-drafts/issues/11408.
            self.box_.independent_formatting_context.is_table() &&
                cross_axis == LogicalAxis::Inline,
            || ratio_dependent_block_size,
        )
    }

    /// The used cross size of this item in a flex line with the given cross size, if it can
    /// be determined without laying out the item.
    fn used_cross_size_before_layout(
        &self,
        flex_context: &FlexContext,
        used_main_size: Au,
        line_cross_size: Au,
    ) -> Option<Au> {
        match flex_context.config.flex_axis {
            FlexAxis::Column => Some(self.used_cross_size(
                LogicalAxis::Inline,
                line_cross_size,
                || self.inline_content_sizes(flex_context, used_main_size),
                None, /* ratio_dependent_block_size */
            )),
            // The content size in the block axis is only known after laying out the item.
            // This is the same resolution as after the layout, so unlike an extrinsic
            // resolution, it's exact when intrinsic minimum or maximum sizes are involved.
            FlexAxis::Row => {
                let ratio_dependent_block_size =
                    compute_ratio_dependent_block_size(self.preferred_aspect_ratio, used_main_size);
                let mut needs_content_size = false;
                let used_cross_size = self.used_cross_size(
                    LogicalAxis::Block,
                    line_cross_size,
                    || {
                        needs_content_size = true;
                        ContentSizes::default()
                    },
                    ratio_dependent_block_size,
                );
                (!needs_content_size).then_some(used_cross_size)
            },
        }
    }
}

impl FlexItemBox {
    fn to_flex_item<'a>(
        &self,
        layout_context: &LayoutContext,
        containing_block: &IndefiniteContainingBlock,
        content_box_sizes_and_pbm: &ContentBoxSizesAndPBM,
        config: &FlexContainerConfig,
        flex_context_getter: &impl Fn() -> &'a FlexContext<'a>,
    ) -> FlexItem<'_> {
        let flex_axis = config.flex_axis;
        let style = self.style();
        // Sanderling: all sizes of an item are those that the container sees, also if the lines of the
        // item are perpendicular to those of the container.
        let cross_axis_is_item_block_axis = flex_axis == FlexAxis::Row;
        let main_axis = if cross_axis_is_item_block_axis {
            LogicalAxis::Inline
        } else {
            LogicalAxis::Block
        };
        let align_self = AlignItems(config.resolve_align_self_for_child(style));

        let ContentBoxSizesAndPBM {
            content_box_sizes,
            pbm,
            depends_on_block_constraints,
            preferred_size_computes_to_auto,
        } = content_box_sizes_and_pbm;

        let preferred_aspect_ratio = self
            .independent_formatting_context
            .preferred_aspect_ratio(&pbm.padding_border_sums);
        let padding = config.sides_to_flex_relative(pbm.padding);
        let border = config.sides_to_flex_relative(pbm.border);
        let margin = config.sides_to_flex_relative(pbm.margin);
        let padding_border = padding.sum_by_axis() + border.sum_by_axis();
        let margin_auto_is_zero = config.sides_to_flex_relative(pbm.margin.auto_is(Au::zero));
        let pbm_auto_is_zero = FlexRelativeVec2 {
            main: padding_border.main,
            cross: padding_border.cross,
        } + margin_auto_is_zero.sum_by_axis();
        let (content_main_sizes, content_cross_sizes, cross_size_computes_to_auto) = match flex_axis
        {
            FlexAxis::Row => (
                &content_box_sizes.inline,
                &content_box_sizes.block,
                preferred_size_computes_to_auto.block,
            ),
            FlexAxis::Column => (
                &content_box_sizes.block,
                &content_box_sizes.inline,
                preferred_size_computes_to_auto.inline,
            ),
        };
        let automatic_cross_size = if cross_size_computes_to_auto &&
            item_with_auto_cross_size_stretches_to_line_size(align_self, &margin)
        {
            Size::Stretch
        } else {
            Size::FitContent
        };
        let automatic_cross_size_for_intrinsic_sizing = if config.container_is_single_line {
            automatic_cross_size
        } else {
            Size::FitContent
        };
        debug_assert!(!containing_block.has_quirky_block_size());
        let containing_block_size =
            flex_axis.vec2_to_flex_relative(containing_block.size.as_logical_vec2());
        let stretch_size = FlexRelativeVec2 {
            main: containing_block_size
                .main
                .map(|v| Au::zero().max(v - pbm_auto_is_zero.main)),
            cross: containing_block_size
                .cross
                .map(|v| Au::zero().max(v - pbm_auto_is_zero.cross)),
        };

        let is_table = self.independent_formatting_context.is_table();
        let tentative_cross_content_size = if cross_axis_is_item_block_axis {
            self.independent_formatting_context
                .tentative_block_content_size(preferred_aspect_ratio, stretch_size.main)
        } else {
            None
        };
        let (preferred_cross_size, min_cross_size, max_cross_size) =
            if let Some(cross_content_size) = tentative_cross_content_size {
                let (preferred, min, max) = content_cross_sizes.resolve_each(
                    automatic_cross_size_for_intrinsic_sizing,
                    Au::zero,
                    stretch_size.cross,
                    || cross_content_size,
                    is_table,
                );
                (Some(preferred), min, max)
            } else {
                content_cross_sizes.resolve_each_extrinsic(
                    automatic_cross_size_for_intrinsic_sizing,
                    Au::zero(),
                    stretch_size.cross,
                )
            };
        let cross_size = SizeConstraint::new(preferred_cross_size, min_cross_size, max_cross_size);

        // <https://drafts.csswg.org/css-flexbox/#transferred-size-suggestion>
        // > If the item has a preferred aspect ratio and its preferred cross size is definite, then the
        // > transferred size suggestion is that size (clamped by its minimum and maximum cross sizes if they
        // > are definite), converted through the aspect ratio. It is otherwise undefined.
        let transferred_size_suggestion =
            LazyCell::new(|| match (preferred_aspect_ratio, cross_size) {
                (Some(ratio), SizeConstraint::Definite(cross_size)) => {
                    Some(ratio.compute_dependent_size(main_axis, cross_size))
                },
                _ => None,
            });

        // <https://drafts.csswg.org/css-flexbox/#algo-main-item>
        let flex_base_size_is_definite = Cell::new(true);
        let main_content_sizes = LazyCell::new(|| {
            let flex_item = &self.independent_formatting_context;
            // > B: If the flex item has ...
            // >   - a preferred aspect ratio,
            // >   - a used flex basis of content, and
            // >   - a definite cross size,
            // > then the flex base size is calculated from its used cross size and the flex item’s aspect ratio.
            if let Some(transferred_size_suggestion) = *transferred_size_suggestion {
                // Sanderling: as in other browsers, there is room for what is in the item. The
                // content sizes have both.
                if cross_axis_is_item_block_axis && !flex_item.is_replaced() {
                    let constraint_space =
                        ConstraintSpace::new(cross_size, style, preferred_aspect_ratio)
                            .with_available_block_size(stretch_size.cross.into());
                    return flex_item
                        .inline_content_sizes(layout_context, &constraint_space)
                        .sizes;
                }
                return transferred_size_suggestion.into();
            }

            flex_base_size_is_definite.set(false);

            // FIXME: implement cases C, D.

            // > E. Otherwise, size the item into the available space using its used flex basis in place of
            // > its main size, treating a value of content as max-content. If a cross size is needed to
            // > determine the main size (e.g. when the flex item’s main size is in its block axis, or when
            // > it has a preferred aspect ratio) and the flex item’s cross size is auto and not definite,
            // > in this calculation use fit-content as the flex item’s cross size. The flex base size is
            // > the item’s resulting main size.
            if cross_axis_is_item_block_axis {
                // The main axis is the inline axis, so we can get the content size from the normal
                // preferred widths calculation.
                let constraint_space =
                    ConstraintSpace::new(cross_size, style, preferred_aspect_ratio)
                        .with_available_block_size(stretch_size.cross.into());
                let content_sizes = flex_item
                    .inline_content_sizes(layout_context, &constraint_space)
                    .sizes;
                if let Some(ratio) = preferred_aspect_ratio {
                    let transferred_min = ratio.compute_dependent_size(main_axis, min_cross_size);
                    let transferred_max =
                        max_cross_size.map(|v| ratio.compute_dependent_size(main_axis, v));
                    content_sizes
                        .map(|size| size.clamp_between_extremums(transferred_min, transferred_max))
                } else {
                    content_sizes
                }
            } else {
                self.layout_for_block_content_size(
                    flex_context_getter(),
                    &pbm_auto_is_zero,
                    content_box_sizes,
                    preferred_aspect_ratio,
                    automatic_cross_size_for_intrinsic_sizing,
                )
                .into()
            }
        });

        let flex_base_size = self
            .flex_basis(
                containing_block_size.main,
                content_main_sizes.preferred,
                padding_border.main,
                margin_auto_is_zero.sum_by_axis().main,
            )
            .resolve_for_preferred(Size::MaxContent, stretch_size.main, &main_content_sizes);
        let flex_base_size_is_definite = flex_base_size_is_definite.take();

        let content_max_main_size = content_main_sizes
            .max
            .resolve_for_max(stretch_size.main, &main_content_sizes);

        let get_automatic_minimum_size = || {
            // This is an implementation of <https://drafts.csswg.org/css-flexbox/#min-size-auto>.
            if style.establishes_scroll_container(self.base_fragment_info().flags) {
                return Au::zero();
            }

            // > **specified size suggestion**
            // > If the item’s preferred main size is definite and not automatic, then the specified
            // > size suggestion is that size. It is otherwise undefined.
            let specified_size_suggestion = content_main_sizes
                .preferred
                .maybe_resolve_extrinsic(stretch_size.main);

            let is_replaced = self.independent_formatting_context.is_replaced();

            // > **content size suggestion**
            // > The content size suggestion is the min-content size in the main axis, clamped, if it has a
            // > preferred aspect ratio, by any definite minimum and maximum cross sizes converted through the
            // > aspect ratio.
            let content_size_suggestion = match preferred_aspect_ratio {
                Some(ratio) => main_content_sizes.min_content.clamp_between_extremums(
                    ratio.compute_dependent_size(main_axis, min_cross_size),
                    max_cross_size.map(|l| ratio.compute_dependent_size(main_axis, l)),
                ),
                None => main_content_sizes.min_content,
            };

            // > The content-based minimum size of a flex item is the smaller of its specified size
            // > suggestion and its content size suggestion if its specified size suggestion exists;
            // > otherwise, the smaller of its transferred size suggestion and its content size
            // > suggestion if the element is replaced and its transferred size suggestion exists;
            // > otherwise its content size suggestion. In all cases, the size is clamped by the maximum
            // > main size if it’s definite.
            match (specified_size_suggestion, *transferred_size_suggestion) {
                (Some(specified), _) => specified.min(content_size_suggestion),
                (_, Some(transferred)) if is_replaced => transferred.min(content_size_suggestion),
                _ => content_size_suggestion,
            }
            .clamp_below_max(content_max_main_size)
        };
        let content_min_main_size = content_main_sizes.min.resolve_for_min(
            get_automatic_minimum_size,
            stretch_size.main,
            &main_content_sizes,
            is_table,
        );

        FlexItem {
            box_: self,
            content_cross_sizes: content_cross_sizes.clone(),
            padding,
            border,
            margin: config.sides_to_flex_relative(pbm.margin),
            pbm_auto_is_zero,
            flex_base_size,
            flex_base_size_is_definite,
            hypothetical_main_size: flex_base_size
                .clamp_between_extremums(content_min_main_size, content_max_main_size),
            content_min_main_size,
            content_max_main_size,
            align_self,
            depends_on_block_constraints: *depends_on_block_constraints,
            has_main_size: matches!(content_main_sizes.preferred, Size::Numeric(_)),
            preferred_aspect_ratio,
            automatic_cross_size,
            automatic_cross_size_for_intrinsic_sizing,
        }
    }

    fn main_content_size_info<'a>(
        &self,
        layout_context: &LayoutContext,
        containing_block: &IndefiniteContainingBlock,
        config: &FlexContainerConfig,
        flex_context_getter: &impl Fn() -> &'a FlexContext<'a>,
    ) -> FlexItemBoxInlineContentSizesInfo {
        let content_box_sizes_and_pbm = self
            .independent_formatting_context
            .layout_style()
            .content_box_sizes_and_padding_border_margin(containing_block);

        // TODO: when laying out a column container with an indefinite main size,
        // we compute the base sizes of the items twice. We should consider caching.
        let FlexItem {
            flex_base_size,
            flex_base_size_is_definite,
            content_min_main_size,
            content_max_main_size,
            pbm_auto_is_zero,
            automatic_cross_size_for_intrinsic_sizing,
            ..
        } = self.to_flex_item(
            layout_context,
            containing_block,
            &content_box_sizes_and_pbm,
            config,
            flex_context_getter,
        );

        // Compute the min-content and max-content contributions of the item.
        // <https://drafts.csswg.org/css-flexbox/#intrinsic-item-contributions>
        let (content_contribution_sizes, depends_on_block_constraints) = match config.flex_axis {
            FlexAxis::Row => {
                let auto_minimum = LogicalVec2 {
                    inline: content_min_main_size,
                    block: Au::zero(),
                };
                let InlineContentSizesResult {
                    sizes,
                    depends_on_block_constraints,
                } = self
                    .independent_formatting_context
                    .outer_inline_content_sizes(
                        layout_context,
                        containing_block,
                        &auto_minimum,
                        automatic_cross_size_for_intrinsic_sizing == Size::Stretch,
                        false, /* skippable_for_block_percentage_quirk */
                    );
                (sizes, depends_on_block_constraints)
            },
            // What counts there are the flex base sizes, see `main_content_sizes()`.
            FlexAxis::Column => (ContentSizes::zero(), true),
        };

        let outer_flex_base_size = flex_base_size + pbm_auto_is_zero.main;
        let outer_min_main_size = content_min_main_size + pbm_auto_is_zero.main;
        let outer_max_main_size = content_max_main_size.map(|v| v + pbm_auto_is_zero.main);

        // Sanderling: This is what the specification says about the min-content size of multi-line
        // containers, but Chrome does it for the max-content size and for single lines. It only
        // looks at flex base sizes that do not come from the content.
        // > each item’s contribution is capped by the item’s flex base size if the item is not
        // > growable, floored by the item’s flex base size if the item is not shrinkable, and then
        // > further clamped by the item’s min and max main sizes.
        let style_position = &self.style().get_position();
        let limit_to_flex_base_size = |mut size: Au| {
            if flex_base_size_is_definite {
                if style_position.flex_grow.is_zero() {
                    size.min_assign(outer_flex_base_size);
                }
                if style_position.flex_shrink.is_zero() {
                    size.max_assign(outer_flex_base_size);
                }
            }
            size.clamp_between_extremums(outer_min_main_size, outer_max_main_size)
        };
        let outer_sizes_in_row = ContentSizes {
            min_content: if config.flex_wrap == FlexWrap::NOWRAP {
                limit_to_flex_base_size(content_contribution_sizes.min_content)
            } else {
                content_contribution_sizes.min_content
            },
            max_content: limit_to_flex_base_size(content_contribution_sizes.max_content),
        };

        FlexItemBoxInlineContentSizesInfo {
            outer_flex_base_size,
            outer_min_main_size,
            outer_max_main_size,
            outer_sizes_in_row,
            depends_on_block_constraints,
        }
    }

    /// <https://drafts.csswg.org/css-flexbox-1/#flex-basis-property>
    /// Returns the used value of the `flex-basis` property, after resolving percentages,
    /// resolving `auto`, and taking `box-sizing` into account.
    /// Note that a return value of `Size::Initial` represents `flex-basis: content`,
    /// not `flex-basis: auto`, since the latter always resolves to something else.
    fn flex_basis(
        &self,
        container_definite_main_size: Option<Au>,
        main_preferred_size: Size<Au>,
        main_padding_border_sum: Au,
        main_margin_sum: Au,
    ) -> Size<Au> {
        let style_position = &self.independent_formatting_context.style().get_position();
        match &style_position.flex_basis {
            // https://drafts.csswg.org/css-flexbox-1/#valdef-flex-basis-content
            // > Indicates an automatic size based on the flex item’s content.
            FlexBasis::Content => Size::Initial,

            FlexBasis::Size(size) => match Size::<LengthPercentage>::from(size) {
                // https://drafts.csswg.org/css-flexbox-1/#valdef-flex-basis-auto
                // > When specified on a flex item, the `auto` keyword retrieves
                // > the value of the main size property as the used `flex-basis`.
                Size::Initial => main_preferred_size,

                // https://drafts.csswg.org/css-flexbox-1/#flex-basis-property
                // > For all values other than `auto` and `content` (defined above),
                // > `flex-basis` is resolved the same way as `width` in horizontal
                // > writing modes, except that if a value would resolve to `auto`
                // > for `width`, it instead resolves to `content` for `flex-basis`.
                // > For example, percentage values of `flex-basis` are resolved
                // > against the flex item’s containing block (i.e. its flex container);
                // > and if that containing block’s size is indefinite,
                // > the used value for `flex-basis` is `content`.
                // Sanderling: in `calc-size(auto, …)`, too.
                size if size.computes_to_auto() && main_preferred_size.to_numeric().is_some() => {
                    let size = size
                        .resolve_percentages_for_preferred(container_definite_main_size)
                        .resolve_stretch_function(
                            style_position.box_sizing,
                            main_margin_sum,
                            main_padding_border_sum,
                        );
                    let (_, calculate) = size.split_calc_size();
                    main_preferred_size.map(calculate)
                },
                size => {
                    let apply_box_sizing = |length: Au| {
                        match style_position.box_sizing {
                            BoxSizing::ContentBox => length,
                            // This may make `length` negative,
                            // but it will be clamped in the hypothetical main size
                            BoxSizing::BorderBox => length - main_padding_border_sum,
                        }
                    };
                    size.resolve_percentages_for_preferred(container_definite_main_size)
                        .resolve_stretch_function(
                            style_position.box_sizing,
                            main_margin_sum,
                            main_padding_border_sum,
                        )
                        .map_to_content_box(apply_box_sizing)
                },
            },
        }
    }

    #[servo_tracing::instrument(name = "FlexContainer::layout_for_block_content_size", skip_all)]
    fn layout_for_block_content_size(
        &self,
        flex_context: &FlexContext,
        pbm_auto_is_zero: &FlexRelativeVec2<Au>,
        content_box_sizes: &LogicalVec2<Sizes>,
        preferred_aspect_ratio: Option<AspectRatio>,
        automatic_inline_size: Size<Au>,
    ) -> Au {
        let mut positioning_context = PositioningContext::default();

        let inline_stretch_size = flex_context
            .containing_block
            .inline_stretch_size(pbm_auto_is_zero.cross);

        // We are computing the intrinsic block size, so the tentative block size that we use
        // as an input to the intrinsic inline sizes needs to ignore the values of the sizing
        // properties in the block axis.
        let tentative_block_size = self
            .independent_formatting_context
            .tentative_block_content_size(preferred_aspect_ratio, inline_stretch_size)
            .map(|tentative_block_content_size| {
                let block_stretch_size = flex_context
                    .containing_block
                    .block_stretch_size(pbm_auto_is_zero.main);
                SizeConstraint::Definite(Size::Initial.resolve_for_preferred(
                    Size::FitContent,
                    block_stretch_size,
                    &LazyCell::new(|| tentative_block_content_size),
                ))
            })
            .unwrap_or_default();

        // TODO: This is wrong if the item writing mode is different from the flex
        // container's writing mode.
        let inline_size = LazyCell::new(|| {
            let get_content_size = || {
                self.inline_content_sizes(
                    flex_context,
                    tentative_block_size,
                    preferred_aspect_ratio,
                )
            };
            content_box_sizes.inline.resolve(
                LogicalAxis::Inline,
                automatic_inline_size,
                Au::zero,
                inline_stretch_size,
                get_content_size,
                false,
                || None, /* ratio_dependent_block_size */
            )
        });

        let get_ratio_dependent_block_size =
            || compute_ratio_dependent_block_size(preferred_aspect_ratio, *inline_size);
        let mut content_block_size = || {
            self.independent_formatting_context
                .content_block_size_under_default_constraint(
                    flex_context.layout_context,
                    &mut positioning_context,
                    *inline_size,
                    flex_context.containing_block,
                    preferred_aspect_ratio,
                    &LazySize::intrinsic(),
                )
        };
        // Sanderling: this is also the least size, which has room for the contents.
        match get_ratio_dependent_block_size() {
            Some(ratio_dependent)
                if ratio_dependent.grows_with_contents &&
                    content_box_sizes.block.min.is_initial() =>
            {
                ratio_dependent.size.max(content_block_size())
            },
            Some(ratio_dependent) => ratio_dependent.size,
            None => content_block_size(),
        }
    }

    fn inline_content_sizes(
        &self,
        flex_context: &FlexContext,
        block_size: SizeConstraint,
        preferred_aspect_ratio: Option<AspectRatio>,
    ) -> ContentSizes {
        let style = self.independent_formatting_context.style();
        let constraint_space = ConstraintSpace::new(block_size, style, preferred_aspect_ratio);
        self.independent_formatting_context
            .inline_content_sizes(flex_context.layout_context, &constraint_space)
            .sizes
    }
}
