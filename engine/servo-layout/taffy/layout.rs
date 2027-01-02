/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::VecDeque;
use std::sync::Arc;

use app_units::Au;
use atomic_refcell::{AtomicRef, AtomicRefCell};
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use style::logical_geometry::{LogicalAxis, WritingMode};
use style::properties::ComputedValues;
use style::values::computed::length_percentage::CalcLengthPercentage;
use style::values::computed::{CSSPixelLength, LengthPercentage};
use style::values::generics::grid::{RepeatCount, TrackBreadth, TrackListValue, TrackSize};
use style::values::generics::length::GenericLengthPercentageOrNormal;
use style::values::generics::position::PreferredRatio;
use style::values::specified::GenericGridTemplateComponent;
use style::values::specified::align::AlignFlags;
use style::values::specified::box_::DisplayInside;
use style::{Atom, Zero};
use taffy::style_helpers::{TaffyMaxContent, TaffyMinContent};
use taffy::{AvailableSpace, GridItemStyle, LayoutGridContainer, MaybeMath, RequestedAxis, RunMode};

use super::line_relative::{line_relative_sides, physical_rect, physical_sides};
use super::subgrid::InheritedTracks;
use super::{
    SpecificTaffyGridInfo, TaffyContainer, TaffyItemBox, TaffyItemBoxInner, TaffyStyloStyle,
};
use crate::cell::ArcRefCell;
use crate::containing_block::{
    ConstraintSpace, ContainingBlock, ContainingBlockSize, IndefiniteContainingBlock,
    IndefiniteContainingBlockSize,
};
use crate::context::LayoutContext;
use crate::dom::WeakLayoutBox;
use crate::formatting_contexts::{Baselines, IndependentFormattingContext};
use crate::fragment_tree::{
    BoxFragment, CollapsedBlockMargins, Fragment, FragmentAndLogicalRect, FragmentChildren,
    FragmentFlags, LayoutRootFragment, PhysicalBoxSides, SpecificLayoutInfo,
};
use crate::geom::{
    LogicalRect, LogicalVec2, PhysicalPoint, PhysicalRect, PhysicalSize, PhysicalVec,
};
use crate::layout_box_base::{
    BlockSizeDependence, IndependentFormattingContextLayoutResult, LayoutBoxBase,
    record_last_layout_block_size_dependence,
};
use crate::layout_root::{InFlowBlockSizePolicy, InFlowLayoutRootInputs, LayoutRootInputs};
use crate::positioned::{
    AbsolutelyPositionedBox, PositioningContext, PositioningContextLength, StaticPositionRect,
};
use crate::sizing::{
    ComputeInlineContentSizes, ContentSizes, InlineContentSizesResult, LazySize,
    RatioDependentBlockSize, Size,
    SizeConstraint, Sizes, compute_ratio_dependent_block_size,
};
use crate::style_ext::{AspectRatio, Clamp, ComputedValuesExt, ContentBoxSizesAndPBM, LayoutStyle};

const DUMMY_NODE_ID: taffy::NodeId = taffy::NodeId::new(u64::MAX);

const NO_PLACE: taffy::Size<Option<taffy::Line<i16>>> = taffy::Size {
    width: None,
    height: None,
};

fn resolve_content_size(constraint: AvailableSpace, content_sizes: ContentSizes) -> f32 {
    match constraint {
        AvailableSpace::Definite(limit) => {
            let min = content_sizes.min_content.to_f32_px();
            let max = content_sizes.max_content.to_f32_px();
            limit.min(max).max(min)
        },
        AvailableSpace::MinContent => content_sizes.min_content.to_f32_px(),
        AvailableSpace::MaxContent => content_sizes.max_content.to_f32_px(),
    }
}

#[inline(always)]
fn with_independent_formatting_context<T>(
    item: &mut TaffyItemBoxInner,
    cb: impl FnOnce(&IndependentFormattingContext) -> T,
) -> T {
    match item {
        TaffyItemBoxInner::InFlowBox(context) => cb(context),
        TaffyItemBoxInner::OutOfFlowAbsolutelyPositionedBox(abspos_box) => {
            cb(&AtomicRefCell::borrow(abspos_box).context)
        },
    }
}

/// Sanderling: whether a grid track breadth depends on the container's block size.
fn track_breadth_depends_on_block_size(breadth: &TrackBreadth<LengthPercentage>) -> bool {
    match breadth {
        TrackBreadth::Breadth(lp) => lp.has_percentage(),
        TrackBreadth::Flex(_) => true,
        TrackBreadth::Auto | TrackBreadth::MinContent | TrackBreadth::MaxContent => false,
    }
}

/// Sanderling: whether a grid track size depends on the container's block size.
fn track_size_depends_on_block_size(track_size: &TrackSize<LengthPercentage>) -> bool {
    match track_size {
        TrackSize::Breadth(breadth) => track_breadth_depends_on_block_size(breadth),
        TrackSize::Minmax(min, max) => {
            track_breadth_depends_on_block_size(min) || track_breadth_depends_on_block_size(max)
        },
        TrackSize::FitContent(limit) => track_breadth_depends_on_block_size(limit),
    }
}

/// Sanderling: whether a block-axis CSS size depends on the containing block's block size.
fn size_depends_on_block_size(size: &Size<LengthPercentage>) -> bool {
    match size {
        Size::Stretch | Size::QuirkyStretch => true,
        Size::Numeric(lp) | Size::FitContentFunction(lp) => lp.has_percentage(),
        _ => false,
    }
}

/// Sanderling: whether a box's own block-axis sizing or relative positioning depends on block
/// constraints.
fn style_block_sizing_depends_on_block_constraints(
    style: &ComputedValues,
    writing_mode: WritingMode,
) -> bool {
    size_depends_on_block_size(&style.box_size(writing_mode).block) ||
        size_depends_on_block_size(&style.min_box_size(writing_mode).block) ||
        size_depends_on_block_size(&style.max_box_size(writing_mode).block) ||
        style.depends_on_block_constraints_due_to_relative_positioning(writing_mode)
}

/// Layout parameters and intermediate results about a taffy container,
/// grouped to avoid passing around many parameters
pub(super) struct TaffyContainerContext<'a> {
    pub(super) source_child_nodes: &'a [ArcRefCell<TaffyItemBox>],
    pub(super) layout_context: &'a LayoutContext<'a>,
    positioning_context: &'a mut PositioningContext,
    content_box_size_override: &'a ContainingBlock<'a>,
    pub(super) style: &'a ComputedValues,
    fragment_flags: FragmentFlags,
    specific_layout_info: Option<SpecificLayoutInfo>,

    /// Temporary location for children specific info, which will be moved into child fragments
    child_specific_layout_infos: Vec<Option<SpecificLayoutInfo>>,

    /// Sanderling: whether each child's `PerformLayout` result depended on block constraints.
    child_depends_on_block_constraints: Vec<bool>,

    /// Sanderling: whether Taffy measured intrinsic vertical `ComputeSize` for each child.
    child_measured_intrinsic_block_size: Vec<bool>,

    /// Sanderling: `PerformLayout` inputs and outputs captured for each in-flow grid item so
    /// eligible items can be wrapped as in-flow `Fragment::LayoutRoot`s.
    child_in_flow_layout_records: Vec<Option<TaffyChildInFlowLayoutRecord>>,

    look_ahead: LookAhead,

    /// Sanderling: what this layout is for.
    purpose: Purpose,
    /// Sanderling: what this grid gets from the one around it, if it is a subgrid.
    inherited_tracks: Option<Arc<InheritedTracks>>,
    /// Sanderling: the columns and rows of items that have others than their styles say, because
    /// they would be outside of a subgrid. See [`TaffyContainerContext::keep_items_in_subgrid`].
    places: Vec<taffy::Size<Option<taffy::Line<i16>>>>,
    /// Sanderling: whether `places` has the final places of all items.
    all_placed: bool,
    /// Sanderling: items inside of subgrids in this grid, which help to size its tracks. Taffy
    /// knows them by the numbers after those of the children.
    pub(super) items_of_subgrids: Vec<ArcRefCell<TaffyItemBox>>,
}

/// Sanderling: what a grid is laid out for. A subgrid is also laid out to find out something that
/// the grid around it needs.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Purpose {
    /// Its size or its contents.
    Layout,
    /// Only which item is in which cell. Items are not even measured.
    PlaceItems,
    /// That, and the columns. The heights of items are not measured.
    SizeColumns,
}

pub(super) struct ChildIter(std::ops::Range<usize>);
impl Iterator for ChildIter {
    type Item = taffy::NodeId;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(taffy::NodeId::from)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.0.len(), Some(self.0.len()))
    }
}

impl taffy::TraversePartialTree for TaffyContainerContext<'_> {
    type ChildIter<'a>
        = ChildIter
    where
        Self: 'a;

    fn child_ids(&self, _node_id: taffy::NodeId) -> Self::ChildIter<'_> {
        ChildIter(0..self.source_child_nodes.len())
    }

    fn child_count(&self, _node_id: taffy::NodeId) -> usize {
        self.source_child_nodes.len()
    }

    fn get_child_id(&self, _node_id: taffy::NodeId, index: usize) -> taffy::NodeId {
        taffy::NodeId::from(index)
    }
}

impl taffy::LayoutPartialTree for TaffyContainerContext<'_> {
    type CoreContainerStyle<'a>
        = TaffyStyloStyle<&'a ComputedValues>
    where
        Self: 'a;
    type CustomIdent = Atom;

    fn get_core_container_style(&self, _node_id: taffy::NodeId) -> Self::CoreContainerStyle<'_> {
        self.container_style()
    }

    fn set_unrounded_layout(&mut self, node_id: taffy::NodeId, layout: &taffy::Layout) {
        if self.purpose != Purpose::Layout {
            return;
        }
        let id = usize::from(node_id);
        (*self.source_child_nodes[id]).borrow_mut().taffy_layout = *layout;
    }

    #[expect(unsafe_code)]
    fn resolve_calc_value(&self, val: taffy::CalcHandle, basis: f32) -> f32 {
        // SAFETY:
        // - The calc `val` here is the same pointer we return to Taffy in `convert::length_percentage`
        //   so it is safe to cast the type back to `*const CalcLengthPercentage`
        // - Taffy guarantees that it never retains style values beyond the scope of it's style
        //   computation methods, so we can be sure that the pointer we have passed it is still valid.
        // - The reference we create here has a lifetime that does not escape this function, so it does
        //   not matter if the pointer is later destroyed.
        let calc = unsafe { &*(val.ptr() as *const CalcLengthPercentage) };
        calc.resolve(CSSPixelLength::new(basis)).px()
    }

    fn compute_child_layout(
        &mut self,
        node_id: taffy::NodeId,
        inputs: taffy::LayoutInput,
    ) -> taffy::LayoutOutput {
        let index = usize::from(node_id);
        let measures_width =
            inputs.run_mode == RunMode::ComputeSize && inputs.axis == RequestedAxis::Horizontal;
        if self.purpose == Purpose::PlaceItems ||
            (self.purpose == Purpose::SizeColumns && !measures_width)
        {
            return taffy::LayoutOutput::DEFAULT;
        }
        if let Some(index) = index.checked_sub(self.source_child_nodes.len()) {
            // This also changes boxes inside of a subgrid that may have been laid out ahead.
            self.look_ahead.discard_full_layouts(|_| true);
            self.look_ahead.measured.clear();
            return compute_child_layout(
                &mut self.items_of_subgrids[index].borrow_mut(),
                self.layout_context,
                self.content_box_size_override,
                inputs,
            )
            .output;
        }
        if inputs.run_mode == RunMode::ComputeSize &&
            inputs.axis == RequestedAxis::Vertical &&
            inputs.known_dimensions.height.is_none() &&
            let Some(measured) = self.child_measured_intrinsic_block_size.get_mut(index)
        {
            *measured = true;
        }
        if let Some(size) = self.look_ahead.reuse_measurement(index, inputs) {
            return taffy::LayoutOutput::from_outer_size(size);
        }
        let ChildLayout {
            output,
            specific_layout_info,
            depends_on_block_constraints,
            in_flow_layout_record,
        } = match self.look_ahead.take(index, &inputs) {
            Some(layout) => layout,
            None => {
                self.look_ahead.discard_full_layouts(|ahead| ahead == index);
                if let Some(range) = self.look_ahead.next_range(index, &inputs) {
                    self.lay_out_ahead(range, &inputs);
                }
                compute_child_layout(
                    &mut (*self.source_child_nodes[index]).borrow_mut(),
                    self.layout_context,
                    self.content_box_size_override,
                    inputs,
                )
            },
        };
        if inputs.run_mode == RunMode::PerformLayout {
            self.look_ahead.finished[index] = true;
            self.child_specific_layout_infos[index] = specific_layout_info;
            self.child_depends_on_block_constraints[index] = depends_on_block_constraints;
            if let Some(slot) = self.child_in_flow_layout_records.get_mut(index) {
                *slot = in_flow_layout_record;
            }
            if let Some(slot) = self.look_ahead.measured.get_mut(index) {
                *slot = None;
            }
        } else if inputs.run_mode == RunMode::ComputeSize &&
            inputs.axis == RequestedAxis::Vertical &&
            inputs.available_space.height == AvailableSpace::MinContent
        {
            // Sanderling: always record vertical MinContent measurements (even for grids with
            // < 16 items) in a per-child slot so wide grids never evict entries before MaxContent.
            if self.look_ahead.measured.is_empty() {
                self.look_ahead
                    .measured
                    .resize(self.look_ahead.finished.len(), None);
            }
            self.look_ahead.measured[index] = Some((inputs, output.size));
        }
        output
    }
}

/// Sanderling: inputs and outputs captured during `RunMode::PerformLayout` for an in-flow
/// grid item so `TaffyContainer::layout` can wrap it as an in-flow `Fragment::LayoutRoot`.
struct TaffyChildInFlowLayoutRecord {
    containing_block_for_children_size: ContainingBlockSize,
    preferred_aspect_ratio: Option<AspectRatio>,
    lazy_block_size_fixed: Option<Au>,
    block_sizes: Sizes,
    ratio_dependent_block_size: Option<RatioDependentBlockSize>,
    old_content_size: LogicalVec2<Au>,
    old_content_block_size: Au,
    old_baselines: Baselines,
    old_depends_on_block_constraints: bool,
}

/// What laying out one child gives.
struct ChildLayout {
    output: taffy::LayoutOutput,
    specific_layout_info: Option<SpecificLayoutInfo>,
    depends_on_block_constraints: bool,
    in_flow_layout_record: Option<TaffyChildInFlowLayoutRecord>,
}

/// Sanderling: Lays out children in parallel before Taffy asks for them.
///
/// Taffy asks for one child at a time, but it usually asks for many children in a row with the
/// same inputs, for example for all cards in a grid with equal columns. Once that has happened a
/// few times, the next children are laid out in parallel with the same inputs. The guess is
/// checked: a result is only used if Taffy then asks for exactly it. The number of children
/// doubles each time all guesses were right, so there are never more wrong guesses than right
/// ones, apart from the first few.
struct LookAhead {
    /// Children that Taffy asked for in a row with the same inputs.
    runs: [Option<Run>; 4],
    /// The run in [`Self::runs`] to replace next.
    oldest_run: usize,
    /// Children that have had their full layout. They must keep it, so they are left out.
    finished: Vec<bool>,
    enabled: bool,
    /// Sanderling: per-child vertical MinContent measurements for reuse by MaxContent, lazily
    /// sized to `finished.len()`.
    measured: Vec<Option<Measurement>>,
}

type Measurement = (taffy::LayoutInput, taffy::Size<f32>);

struct Run {
    inputs: taffy::LayoutInput,
    next_index: usize,
    /// How many children to lay out ahead next time.
    batch_size: usize,
    /// How many children in a row Taffy asked for that were not laid out ahead.
    length: usize,
    results: VecDeque<(usize, ChildLayout)>,
}

impl LookAhead {
    const FIRST_BATCH_SIZE: usize = 8;
    const LARGEST_BATCH_SIZE: usize = 512;

    fn new(layout_context: &LayoutContext, child_count: usize) -> Self {
        Self {
            runs: Default::default(),
            oldest_run: 0,
            measured: Vec::new(),
            finished: vec![false; child_count],
            enabled: layout_context.allow_parallel_layout &&
                child_count >= 2 * Self::FIRST_BATCH_SIZE,
        }
    }

    /// The grid asks for both intrinsic heights of the same row. The vertical
    /// ComputeSize path below never reads the available height and returns
    /// only an outer size. Match every other input and consume it once.
    fn reuse_measurement(
        &mut self,
        index: usize,
        mut inputs: taffy::LayoutInput,
    ) -> Option<taffy::Size<f32>> {
        if inputs.run_mode != RunMode::ComputeSize ||
            inputs.axis != RequestedAxis::Vertical ||
            inputs.available_space.height != AvailableSpace::MaxContent
        {
            return None;
        }
        let slot = self.measured.get_mut(index)?;
        let (measured, size) = (*slot)?;
        inputs.available_space.height = AvailableSpace::MinContent;
        if measured == inputs {
            *slot = None;
            Some(size)
        } else {
            None
        }
    }

    fn run(&mut self, inputs: &taffy::LayoutInput) -> Option<&mut Run> {
        self.runs
            .iter_mut()
            .flatten()
            .find(|run| run.inputs == *inputs)
    }

    /// The result for this child, if it was laid out ahead with these inputs.
    fn take(&mut self, index: usize, inputs: &taffy::LayoutInput) -> Option<ChildLayout> {
        if !self.enabled {
            return None;
        }
        let run = self.run(inputs)?;
        while run.results.front().is_some_and(|(ahead, _)| *ahead < index) {
            run.results.pop_front();
        }
        let result = run.results.pop_front_if(|(ahead, _)| *ahead == index)?;
        run.next_index = index + 1;
        Some(result.1)
    }

    /// Forget full layouts of these children, because they are about to be laid out again. The
    /// boxes inside a child keep only their latest layout, even if it is just to measure it.
    fn discard_full_layouts(&mut self, is_affected: impl Fn(usize) -> bool) {
        for run in self.runs.iter_mut().flatten() {
            if run.inputs.run_mode == RunMode::PerformLayout {
                run.results.retain(|(index, _)| !is_affected(*index));
            }
        }
    }

    /// Note that Taffy asks for a child that was not laid out ahead, and decide which children
    /// after it to lay out ahead.
    fn next_range(
        &mut self,
        index: usize,
        inputs: &taffy::LayoutInput,
    ) -> Option<std::ops::Range<usize>> {
        if !self.enabled {
            return None;
        }
        let child_count = self.finished.len();
        let Some(run) = self.run(inputs) else {
            self.runs[self.oldest_run] = Some(Run {
                inputs: *inputs,
                next_index: index + 1,
                batch_size: Self::FIRST_BATCH_SIZE,
                length: 1,
                results: Default::default(),
            });
            self.oldest_run = (self.oldest_run + 1) % self.runs.len();
            return None;
        };

        if run.next_index != index || !run.results.is_empty() {
            run.length = 0;
            run.batch_size = Self::FIRST_BATCH_SIZE;
            run.results.clear();
        }
        run.next_index = index + 1;
        run.length += 1;
        // After the first batch, the last child of every batch is followed directly by the next.
        if run.length < Self::FIRST_BATCH_SIZE {
            return None;
        }
        let range = index + 1..child_count.min(index + 1 + run.batch_size);
        run.batch_size = (2 * run.batch_size).min(Self::LARGEST_BATCH_SIZE);
        (range.len() > 1).then_some(range)
    }
}

impl TaffyContainerContext<'_> {
    fn lay_out_ahead(&mut self, range: std::ops::Range<usize>, inputs: &taffy::LayoutInput) {
        let children: Vec<_> = range
            .clone()
            .filter(|index| !self.look_ahead.finished[*index])
            .map(|index| (index, &self.source_child_nodes[index]))
            .collect();
        let sizes = children
            .iter()
            .map(|(_, child)| (***child).borrow().with_base(LayoutBoxBase::subtree_size));
        if sizes.sum::<usize>() < 2 * self.layout_context.parallelism_job_size_minimum {
            return;
        }
        self.look_ahead
            .discard_full_layouts(|index| range.contains(&index));
        if !self.look_ahead.measured.is_empty() {
            for index in range.clone() {
                self.look_ahead.measured[index] = None;
            }
        }

        let layout_context = self.layout_context;
        let containing_block = self.content_box_size_override;
        let results: Vec<_> = children
            .into_par_iter()
            .map(|(index, child)| {
                let mut child = (**child).borrow_mut();
                let layout =
                    compute_child_layout(&mut child, layout_context, containing_block, *inputs);
                (index, layout)
            })
            .collect();
        if let Some(run) = self.look_ahead.run(inputs) {
            run.results = results.into();
        }
    }
}

fn compute_child_layout(
    child: &mut TaffyItemBox,
    layout_context: &LayoutContext,
    containing_block: &ContainingBlock,
    inputs: taffy::LayoutInput,
) -> ChildLayout {
    let mut specific_layout_info = None;
    let mut depends_on_block_constraints = false;
    let mut in_flow_layout_record = None;
    let output = with_independent_formatting_context(
        &mut child.taffy_level_box,
        |independent_context| -> taffy::LayoutOutput {
            // TODO: re-evaluate sizing constraint conversions in light of recent layout changes
            let style = independent_context.style();

            let child_containing_block = IndefiniteContainingBlock {
                size: IndefiniteContainingBlockSize::new(
                    inputs.parent_size.width.map(Au::from_f32_px), /* inline_size */
                    inputs.parent_size.height.map(Au::from_f32_px), /* block_size */
                ),
                style: containing_block.style,
            };

            // Adjust known_dimensions from border box to content box
            let ContentBoxSizesAndPBM {
                content_box_sizes,
                pbm,
                ..
            } = independent_context
                .layout_style()
                .content_box_sizes_and_padding_border_margin(&child_containing_block);
            let pb_sum = pbm.padding_border_sums.map(|v| v.to_f32_px());
            let content_box_known_dimensions = taffy::Size {
                width: inputs
                    .known_dimensions
                    .width
                    .map(|width| width - pb_sum.inline),
                height: inputs
                    .known_dimensions
                    .height
                    .map(|height| height - pb_sum.block),
            };
            let preferred_aspect_ratio =
                independent_context.preferred_aspect_ratio(&pbm.padding_border_sums);

            // TODO: pass min- and max- size
            let tentative_block_size = content_box_known_dimensions
                .height
                .filter(|_| inputs.known_dimensions_are_definite.height)
                .map(Au::from_f32_px)
                .map_or_else(SizeConstraint::default, SizeConstraint::Definite);

            // Sanderling: the lines of an item can be perpendicular to those of the grid. Then the
            // height of its area is the space for them.
            let margins = pbm.margin.map(|margin| margin.auto_is(Au::zero)).block_sum();
            let margins = margins.to_f32_px();
            let area_height = inputs
                .available_space
                .height
                .into_option()
                .map(|height| match inputs.run_mode {
                    // Taffy has already subtracted them.
                    RunMode::PerformLayout => height + margins,
                    _ => height,
                })
                .or(inputs.parent_size.height);
            let available_block_size = area_height
                .map(|height| Au::from_f32_px((height - pb_sum.block - margins).max(0.0)));
            let area = ContainingBlock {
                size: ContainingBlockSize::new(
                    containing_block.inline_size(),
                    area_height
                        .map(Au::from_f32_px)
                        .map_or_else(SizeConstraint::default, SizeConstraint::Definite),
                ),
                style: containing_block.style,
            };
            let containing_block = match independent_context.is_orthogonal_to_parent() {
                true => &area,
                false => containing_block,
            };

            // Compute inline size
            let inline_size = content_box_known_dimensions.width.unwrap_or_else(|| {
                let constraint_space =
                    ConstraintSpace::new(tentative_block_size, style, preferred_aspect_ratio)
                        .with_available_block_size(available_block_size.into());

                // TODO: pass min- and max- size
                let result =
                    independent_context.inline_content_sizes(layout_context, &constraint_space);
                let adjusted_available_space = inputs
                    .available_space
                    .width
                    .map_definite_value(|width| (width - pb_sum.inline).max(0.0));

                let stretch_size = adjusted_available_space.into_option().map(Au::from_f32_px);
                let (_, min_size, max_size) = content_box_sizes.inline.resolve_each(
                    Size::FitContent,
                    Au::zero,
                    stretch_size,
                    || result.sizes,
                    independent_context.layout_style().is_table(),
                );
                Au::from_f32_px(resolve_content_size(adjusted_available_space, result.sizes))
                    .clamp_between_extremums(min_size, max_size)
                    .to_f32_px()
            });

            // Return early if only inline content sizes are requested
            if inputs.run_mode == RunMode::ComputeSize && inputs.axis == RequestedAxis::Horizontal {
                return taffy::LayoutOutput::from_outer_size(taffy::Size {
                    width: inline_size + pb_sum.inline,
                    // If RequestedAxis is Horizontal then height will be ignored.
                    height: 0.0,
                });
            }

            let ratio_dependent_block_size = compute_ratio_dependent_block_size(
                preferred_aspect_ratio,
                Au::from_f32_px(inline_size),
            );
            let lazy_block_size_fixed = content_box_known_dimensions.height.map(Au::from_f32_px);
            let lazy_block_size = match lazy_block_size_fixed {
                None => LazySize::new(
                    &content_box_sizes.block,
                    LogicalAxis::Block,
                    Size::FitContent,
                    Au::zero,
                    None,
                    independent_context.layout_style().is_table(),
                    ratio_dependent_block_size,
                ),
                Some(height) => height.into(),
            };

            if inputs.run_mode == RunMode::ComputeSize {
                if let Some(height) = inputs.known_dimensions.height {
                    return taffy::LayoutOutput::from_outer_size(taffy::Size {
                        width: inline_size + pb_sum.inline,
                        height,
                    });
                }

                // When the height is unknown we can use a cached block size under default
                // constraints.
                //
                // Note: This throws away baselines, but that's okay because Taffy internally
                // performs a full layout of the item when sizing items for baseline alignment.
                // This is slow, but correct.
                let content_block_size = independent_context
                    .content_block_size_under_default_constraint(
                        layout_context,
                        &mut PositioningContext::default(),
                        Au::from_f32_px(inline_size),
                        containing_block,
                        preferred_aspect_ratio,
                        &lazy_block_size,
                    );
                let block_size = lazy_block_size.resolve(|| content_block_size).to_f32_px();
                return taffy::LayoutOutput::from_outer_size(taffy::Size {
                    width: inline_size + pb_sum.inline,
                    height: block_size + pb_sum.block,
                });
            }

            let content_box_size_override = ContainingBlock {
                size: ContainingBlockSize::new(Au::from_f32_px(inline_size), tentative_block_size),
                style,
            };

            child.positioning_context = PositioningContext::default();
            let layout = independent_context.layout(
                layout_context,
                &mut child.positioning_context,
                &content_box_size_override,
                containing_block,
                preferred_aspect_ratio,
                &lazy_block_size,
            );

            child.child_fragments = layout.fragments;
            specific_layout_info = layout.specific_layout_info;
            depends_on_block_constraints = layout.depends_on_block_constraints;

            let resolved_inline_size = Au::from_f32_px(inline_size);
            let resolved_block_size = lazy_block_size.resolve(|| layout.content_block_size);
            drop(lazy_block_size);
            let block_size = resolved_block_size.to_f32_px();

            in_flow_layout_record = Some(TaffyChildInFlowLayoutRecord {
                containing_block_for_children_size: content_box_size_override.size,
                preferred_aspect_ratio,
                lazy_block_size_fixed,
                block_sizes: content_box_sizes.block,
                ratio_dependent_block_size,
                old_content_size: LogicalVec2 {
                    inline: resolved_inline_size,
                    block: resolved_block_size,
                },
                old_content_block_size: layout.content_block_size,
                old_baselines: layout.baselines,
                old_depends_on_block_constraints: layout.depends_on_block_constraints,
            });

            let computed_size = taffy::Size {
                width: inline_size + pb_sum.inline,
                height: block_size + pb_sum.block,
            };
            let size = inputs.known_dimensions.unwrap_or(computed_size);

            taffy::LayoutOutput {
                size,
                baselines: taffy::Baselines {
                    first: layout.baselines.first.map(|baseline| {
                        (baseline + pbm.padding.block_start + pbm.border.block_start).to_f32_px()
                    }),
                    last: layout.baselines.last.map(|baseline| {
                        (baseline + pbm.padding.block_start + pbm.border.block_start).to_f32_px()
                    }),
                },
                ..taffy::LayoutOutput::DEFAULT
            }
        },
    );
    child.taffy_baselines = output.baselines;
    ChildLayout {
        output,
        specific_layout_info,
        depends_on_block_constraints,
        in_flow_layout_record,
    }
}

impl taffy::LayoutGridContainer for TaffyContainerContext<'_> {
    type GridContainerStyle<'a>
        = TaffyStyloStyle<&'a ComputedValues>
    where
        Self: 'a;
    type GridItemStyle<'a>
        = TaffyStyloStyle<AtomicRef<'a, ComputedValues>>
    where
        Self: 'a;

    fn get_grid_container_style(
        &self,
        _node_id: taffy::prelude::NodeId,
    ) -> Self::GridContainerStyle<'_> {
        self.container_style()
    }

    fn get_grid_child_style(
        &self,
        child_node_id: taffy::prelude::NodeId,
    ) -> Self::GridItemStyle<'_> {
        let id = usize::from(child_node_id);
        let child = match id.checked_sub(self.source_child_nodes.len()) {
            Some(index) => (*self.items_of_subgrids[index]).borrow(),
            None => (*self.source_child_nodes[id]).borrow(),
        };
        let fragment_flags = child.with_base(|base| base.base_fragment_info.flags);
        let subgridded_axes = child.subgridded_axes();
        let stylo_style = AtomicRef::map(child, |c| &*c.style);
        let position = self.style.get_position();
        TaffyStyloStyle {
            subgridded_axes,
            place: self.places.get(id).copied().unwrap_or(NO_PLACE),
            alignment_of_items: taffy::Size {
                width: position.justify_items.computed.0.0,
                height: position.align_items.0,
            },
            ..TaffyStyloStyle::new(stylo_style, fragment_flags, self.style.writing_mode)
        }
    }

    fn set_detailed_grid_info(
        &mut self,
        _node_id: taffy::NodeId,
        specific_layout_info: taffy::DetailedGridInfo<Atom>,
    ) {
        self.specific_layout_info = Some(SpecificLayoutInfo::Grid(Box::new(
            SpecificTaffyGridInfo::from_detailed_grid_layout(
                specific_layout_info,
                self.container_style().subgridded_axes,
            ),
        )));
    }

    fn place_subgrid(
        &mut self,
        child: taffy::NodeId,
        area: taffy::SubgridArea,
        column_names: &taffy::GridLineNames<Atom>,
        row_names: &taffy::GridLineNames<Atom>,
    ) {
        self.place_subgrid_item(usize::from(child), area, column_names, row_names);
    }

    fn subgrid_items(
        &mut self,
        child: taffy::NodeId,
        axis: taffy::AbstractAxis,
        gap: f32,
        other_size: Option<f32>,
    ) -> Vec<taffy::SubgridItem> {
        if !self.purpose.needs(axis) {
            return Vec::new();
        }
        self.collect_subgrid_items(usize::from(child), axis, gap, other_size)
    }

    fn set_subgrid_tracks(
        &mut self,
        child: taffy::NodeId,
        axis: taffy::AbstractAxis,
        tracks: &[taffy::Line<f32>],
        area_width: f32,
    ) {
        if self.purpose.needs(axis) {
            // A subgrid measured before has other tracks now.
            self.look_ahead.measured.clear();
            self.set_tracks_of_subgrid(usize::from(child), axis, tracks, area_width);
        }
    }
}

impl Purpose {
    /// Whether the sizes of these tracks matter.
    fn needs(self, axis: taffy::AbstractAxis) -> bool {
        match self {
            Self::Layout => true,
            Self::PlaceItems => false,
            Self::SizeColumns => axis == taffy::AbstractAxis::Inline,
        }
    }
}

impl TaffyContainerContext<'_> {
    fn container_style(&self) -> TaffyStyloStyle<&ComputedValues> {
        TaffyStyloStyle {
            subgridded_axes: self.inherited_tracks.as_ref().map_or(
                taffy::Size {
                    width: false,
                    height: false,
                },
                |inherited| inherited.axes(),
            ),
            inherited_tracks: self.inherited_tracks.clone(),
            ..TaffyStyloStyle::new(self.style, self.fragment_flags, self.style.writing_mode)
        }
    }

    /// Sanderling: `compute_grid_layout` for a full layout, once more if it placed items outside of
    /// the tracks that a subgrid gets.
    fn compute_full_grid_layout(&mut self, inputs: taffy::LayoutInput) -> taffy::LayoutOutput {
        loop {
            let output = taffy::compute_grid_layout(self, DUMMY_NODE_ID, inputs);
            if !self.keep_items_in_subgrid() {
                return output;
            }
            self.look_ahead =
                LookAhead::new(self.layout_context, self.source_child_nodes.len());
            self.child_depends_on_block_constraints.fill(false);
            self.child_measured_intrinsic_block_size.fill(false);
            for slot in &mut self.child_in_flow_layout_records {
                *slot = None;
            }
        }
    }

    /// Sanderling: a subgrid cannot make new tracks, so items that would be outside of those that it
    /// gets go to the nearest one.
    ///
    /// First, this changes the lines that styles name, so that automatic placement knows of it.
    /// Then it moves what automatic placement has put outside. Returns whether anything changes.
    fn keep_items_in_subgrid(&mut self) -> bool {
        let Some(inherited) = &self.inherited_tracks else {
            return false;
        };
        let Some(SpecificLayoutInfo::Grid(info)) = &self.specific_layout_info else {
            return false;
        };
        let (columns, rows) = (&info.info.columns, &info.info.rows);
        let has_implicit_tracks = |tracks: &taffy::DetailedGridTracksInfo<Atom>| {
            tracks.negative_implicit_tracks > 0 || tracks.positive_implicit_tracks > 0
        };
        if !(inherited.columns.is_some() && has_implicit_tracks(columns) ||
            inherited.rows.is_some() && has_implicit_tracks(rows)) ||
            self.all_placed
        {
            return false;
        }

        // The numbers in `info` count from the first implicit track. Those in styles count from
        // the first explicit one, or backwards from the last.
        let place = |start: u16, end: u16, tracks: &taffy::DetailedGridTracksInfo<Atom>, clamp| {
            let explicit = tracks.explicit_tracks as i16;
            let [mut start, mut end] =
                [start, end].map(|line| line as i16 - 1 - tracks.negative_implicit_tracks as i16);
            if clamp {
                start = start.clamp(0, (explicit - 1).max(0));
                end = end.clamp(start + 1, explicit.max(start + 1));
            }
            let number = |line: i16| if line >= 0 { line + 1 } else { line - explicit - 1 };
            taffy::Line {
                start: number(start),
                end: number(end),
            }
        };
        let (clamp_columns, clamp_rows) = (inherited.columns.is_some(), inherited.rows.is_some());
        let mut items = info.info.items.iter();
        let mut has_named_lines = false;
        let mut named_places = Vec::with_capacity(self.source_child_nodes.len());
        let mut all_places = Vec::with_capacity(self.source_child_nodes.len());
        for index in 0..self.source_child_nodes.len() {
            let is_in_flow = matches!(
                self.source_child_nodes[index].borrow().taffy_level_box,
                TaffyItemBoxInner::InFlowBox(_)
            );
            let Some(item) = is_in_flow.then(|| items.next()).flatten() else {
                named_places.push(NO_PLACE);
                all_places.push(NO_PLACE);
                continue;
            };
            let place = taffy::Size {
                width: place(item.column_start, item.column_end, columns, clamp_columns),
                height: place(item.row_start, item.row_end, rows, clamp_rows),
            };
            all_places.push(place.map(Some));

            let style = self.get_grid_child_style(taffy::NodeId::from(index));
            let names_line = |line: taffy::Line<taffy::GridPlacement<Atom>>| {
                let is_line = |placement: &taffy::GridPlacement<Atom>| {
                    matches!(
                        placement,
                        taffy::GridPlacement::Line(_) | taffy::GridPlacement::NamedLine(..)
                    )
                };
                is_line(&line.start) || is_line(&line.end)
            };
            let named = taffy::Size {
                width: (clamp_columns && names_line(style.grid_column())).then_some(place.width),
                height: (clamp_rows && names_line(style.grid_row())).then_some(place.height),
            };
            has_named_lines |= named != NO_PLACE;
            named_places.push(named);
        }
        if has_named_lines && self.places.is_empty() {
            self.places = named_places;
        } else {
            self.places = all_places;
            self.all_placed = true;
        }
        true
    }
}

impl TaffyContainer {
    /// Sanderling: lays this subgrid out only as far as the grid around it needs.
    pub(super) fn lay_out_for(
        &self,
        purpose: Purpose,
        layout_context: &LayoutContext,
        content_width: Option<f32>,
    ) -> Option<taffy::DetailedGridInfo<Atom>> {
        let containing_block = &ContainingBlock {
            size: ContainingBlockSize::new(
                Au::from_f32_px(content_width.unwrap_or(0.0)),
                SizeConstraint::default(),
            ),
            style: &self.style,
        };
        let mut context = TaffyContainerContext {
            layout_context,
            positioning_context: &mut PositioningContext::default(),
            content_box_size_override: containing_block,
            style: &self.style,
            fragment_flags: self.fragment_flags,
            source_child_nodes: &self.children,
            specific_layout_info: None,
            child_specific_layout_infos: vec![None; self.children.len()],
            child_depends_on_block_constraints: vec![false; self.children.len()],
            child_measured_intrinsic_block_size: Vec::new(),
            child_in_flow_layout_records: Vec::new(),
            look_ahead: LookAhead::new(layout_context, self.children.len()),
            purpose,
            inherited_tracks: self.inherited_tracks(),
            places: Vec::new(),
            all_placed: false,
            items_of_subgrids: Vec::new(),
        };
        // Taffy takes the border and padding away again.
        let padding_and_border = self
            .layout_style()
            .padding_border_margin(containing_block)
            .padding_border_sums
            .inline
            .to_f32_px();
        let parent_size = taffy::Size {
            width: content_width,
            height: None,
        };
        context.compute_full_grid_layout(taffy::LayoutInput {
            run_mode: taffy::RunMode::PerformLayout,
            sizing_mode: taffy::SizingMode::InherentSize,
            axis: taffy::RequestedAxis::Both,
            vertical_margins_are_collapsible: taffy::Line::FALSE,
            known_dimensions_are_definite: taffy::Size {
                width: true,
                height: true,
            },
            known_dimensions: taffy::Size {
                width: content_width.map(|width| width + padding_and_border),
                height: None,
            },
            parent_size,
            available_space: taffy::Size {
                width: AvailableSpace::from(content_width),
                height: AvailableSpace::MaxContent,
            },
        });
        match context.specific_layout_info {
            Some(SpecificLayoutInfo::Grid(info)) => Some(info.info),
            _ => None,
        }
    }
}

impl ComputeInlineContentSizes for TaffyContainer {
    fn compute_inline_content_sizes(
        &self,
        layout_context: &LayoutContext,
        _constraint_space: &ConstraintSpace,
    ) -> InlineContentSizesResult {
        self.inline_content_sizes_with(layout_context, &self.children)
    }
}

impl TaffyContainer {
    /// Sanderling: for size containment.
    pub(crate) fn inline_sizes_without_items(&self, layout_context: &LayoutContext) -> ContentSizes {
        self.inline_content_sizes_with(layout_context, &[]).sizes
    }

    /// Sanderling: the same for the block size, if the grid is as wide as this.
    pub(crate) fn block_size_without_items(
        &self,
        layout_context: &LayoutContext,
        inline_size: Au,
    ) -> Au {
        let containing_block = &ContainingBlock {
            size: ContainingBlockSize::new(inline_size, SizeConstraint::default()),
            style: &self.style,
        };
        let pb_sums = self
            .layout_style()
            .padding_border_margin(containing_block)
            .padding_border_sums;
        let inputs = taffy::LayoutInput {
            run_mode: taffy::RunMode::ComputeSize,
            sizing_mode: taffy::SizingMode::InherentSize,
            axis: taffy::RequestedAxis::Vertical,
            vertical_margins_are_collapsible: taffy::Line::FALSE,
            known_dimensions_are_definite: taffy::Size {
                width: true,
                height: true,
            },
            known_dimensions: taffy::Size {
                width: Some((inline_size + pb_sums.inline).to_f32_px()),
                height: None,
            },
            parent_size: taffy::Size::NONE,
            available_space: taffy::Size::MAX_CONTENT,
        };
        let mut positioning_context = PositioningContext::default();
        let mut context = self.context_with(
            layout_context,
            &mut positioning_context,
            containing_block,
            &[],
        );
        let output = taffy::compute_grid_layout(&mut context, DUMMY_NODE_ID, inputs);
        Au::from_f32_px(output.size.height) - pb_sums.block
    }

    fn context_with<'a>(
        &'a self,
        layout_context: &'a LayoutContext,
        positioning_context: &'a mut PositioningContext,
        containing_block: &'a ContainingBlock<'a>,
        children: &'a [ArcRefCell<TaffyItemBox>],
    ) -> TaffyContainerContext<'a> {
        TaffyContainerContext {
            layout_context,
            positioning_context,
            content_box_size_override: containing_block,
            style: &self.style,
            fragment_flags: self.fragment_flags,
            source_child_nodes: children,
            specific_layout_info: None,
            child_specific_layout_infos: vec![None; children.len()],
            child_depends_on_block_constraints: vec![false; children.len()],
            child_measured_intrinsic_block_size: Vec::new(),
            child_in_flow_layout_records: Vec::new(),
            look_ahead: LookAhead::new(layout_context, children.len()),
            purpose: Purpose::Layout,
            inherited_tracks: self.inherited_tracks(),
            places: Vec::new(),
            all_placed: false,
            items_of_subgrids: Vec::new(),
        }
    }

    fn inline_content_sizes_with(
        &self,
        layout_context: &LayoutContext,
        children: &[ArcRefCell<TaffyItemBox>],
    ) -> InlineContentSizesResult {
        let style = &self.style;

        let max_content_inputs = taffy::LayoutInput {
            run_mode: taffy::RunMode::ComputeSize,
            sizing_mode: taffy::SizingMode::InherentSize,
            axis: taffy::RequestedAxis::Horizontal,
            vertical_margins_are_collapsible: taffy::Line::FALSE,

            known_dimensions_are_definite: taffy::Size {
                width: true,
                height: true,
            },
            known_dimensions: taffy::Size::NONE,
            parent_size: taffy::Size::NONE,
            available_space: taffy::Size::MAX_CONTENT,
        };

        let min_content_inputs = taffy::LayoutInput {
            available_space: taffy::Size::MIN_CONTENT,
            ..max_content_inputs
        };

        let containing_block = &ContainingBlock {
            size: ContainingBlockSize::new(
                Au::zero(),                /* inline_size */
                SizeConstraint::default(), /* block_size */
            ),
            style,
        };

        let mut positioning_context = PositioningContext::default();
        let mut grid_context = self.context_with(
            layout_context,
            &mut positioning_context,
            containing_block,
            children,
        );

        let (max_content_output, min_content_output) = match style.get_display().inside() {
            DisplayInside::Grid => {
                let max_content_output = taffy::compute_grid_layout(
                    &mut grid_context,
                    DUMMY_NODE_ID,
                    max_content_inputs,
                );
                let min_content_output = taffy::compute_grid_layout(
                    &mut grid_context,
                    DUMMY_NODE_ID,
                    min_content_inputs,
                );
                (max_content_output, min_content_output)
            },
            _ => panic!("Servo is only configured to use Taffy for CSS Grid layout"),
        };

        let pb_sums = self
            .layout_style()
            .padding_border_margin(containing_block)
            .padding_border_sums;

        InlineContentSizesResult {
            sizes: ContentSizes {
                max_content: Au::from_f32_px(max_content_output.size.width) - pb_sums.inline,
                min_content: Au::from_f32_px(min_content_output.size.width) - pb_sums.inline,
            },

            // TODO: determine this accurately
            //
            // "true" is a safe default as it will prevent Servo from performing optimizations based
            // on the assumption that the node's size does not depend on block constraints.
            depends_on_block_constraints: true,
        }
    }
}

impl TaffyContainer {
    /// <https://drafts.csswg.org/css-grid/#layout-algorithm>
    pub(crate) fn layout(
        &self,
        layout_context: &LayoutContext,
        positioning_context: &mut PositioningContext,
        content_box_size_override: &ContainingBlock,
        containing_block: &ContainingBlock,
    ) -> IndependentFormattingContextLayoutResult {
        let mut container_ctx = TaffyContainerContext {
            layout_context,
            positioning_context,
            content_box_size_override,
            style: content_box_size_override.style,
            fragment_flags: self.fragment_flags,
            source_child_nodes: &self.children,
            specific_layout_info: None,
            child_specific_layout_infos: vec![None; self.children.len()],
            child_depends_on_block_constraints: vec![false; self.children.len()],
            child_measured_intrinsic_block_size: vec![false; self.children.len()],
            child_in_flow_layout_records: (0..self.children.len()).map(|_| None).collect(),
            look_ahead: LookAhead::new(layout_context, self.children.len()),
            purpose: Purpose::Layout,
            inherited_tracks: self.inherited_tracks(),
            places: Vec::new(),
            all_placed: false,
            items_of_subgrids: Vec::new(),
        };

        let container_style = &content_box_size_override.style;
        let align_items = container_style.get_align_items();
        let justify_items = container_style.get_justify_items();
        let pbm = self.layout_style().padding_border_margin(containing_block);

        let known_dimensions = taffy::Size {
            width: Some(
                (content_box_size_override.inline_size() + pbm.padding_border_sums.inline)
                    .to_f32_px(),
            ),
            height: content_box_size_override
                .block_size()
                .map(Au::to_f32_px)
                .maybe_add(pbm.padding_border_sums.block.to_f32_px()),
        };

        let taffy_containing_block = taffy::Size {
            width: Some(containing_block.inline_size().to_f32_px()),
            height: containing_block.block_size().map(Au::to_f32_px),
        };

        let layout_input = taffy::LayoutInput {
            run_mode: taffy::RunMode::PerformLayout,
            sizing_mode: taffy::SizingMode::InherentSize,
            axis: taffy::RequestedAxis::Vertical,
            vertical_margins_are_collapsible: taffy::Line::FALSE,

            known_dimensions_are_definite: taffy::Size {
                width: true,
                height: true,
            },
            known_dimensions,
            parent_size: taffy_containing_block,
            available_space: taffy::Size {
                width: AvailableSpace::from(taffy_containing_block.width),
                height: AvailableSpace::MaxContent,
            },
        };

        let output = match container_ctx.style.get_display().inside() {
            DisplayInside::Grid => container_ctx.compute_full_grid_layout(layout_input),
            _ => panic!("Servo is only configured to use Taffy for CSS Grid layout"),
        };

        let writing_mode = containing_block.style.writing_mode;
        let grid_mode = container_style.writing_mode;
        let padding_and_border = pbm.padding + pbm.border;
        // The writing mode of the grid is parallel to that of the block around it here, or the
        // latter is that of the grid itself.
        let content_box_offset = {
            let sides = padding_and_border.to_physical(writing_mode);
            let sides = line_relative_sides(
                taffy::Rect {
                    left: sides.left,
                    right: sides.right,
                    top: sides.top,
                    bottom: sides.bottom,
                },
                grid_mode,
            );
            PhysicalVec::new(sides.left, sides.top)
        };
        let mut out_of_flow_candidates = output.oof_candidates.iter();
        let container_content_size = LogicalVec2 {
            inline: content_box_size_override.inline_size(),
            block: Au::from_f32_px(output.size.height) - pbm.padding_border_sums.block,
        };

        // Convert `taffy::Layout` into Servo `Fragment`s
        // with container_ctx.child_specific_layout_infos will also moved to the corresponding `Fragment`s
        let mut has_abspos_children = false;
        let mut any_child_depends_on_block_constraints = false;
        let fragments_and_rects = self
            .children
            .iter()
            .map(|child| (**child).borrow_mut())
            .enumerate()
            .map(|(child_id, mut child)| {
                fn size_and_pos_to_physical_rect<T: Default>(
                    position: taffy::Point<T>,
                    size: taffy::Size<T>,
                ) -> PhysicalRect<T> {
                    PhysicalRect::new(
                        PhysicalPoint::new(position.x, position.y),
                        PhysicalSize::new(size.width, size.height),
                    )
                }

                let layout = &child.taffy_layout;

                let padding = physical_sides(layout.padding.map(Au::from_f32_px), grid_mode);
                let border = physical_sides(layout.border.map(Au::from_f32_px), grid_mode);
                let margin = physical_sides(layout.margin.map(Au::from_f32_px), grid_mode);

                // Compute content box size and position.
                //
                // For the x/y position we have to correct for the difference between the
                // content box and the border box for both the parent and the child.
                let content_rect = size_and_pos_to_physical_rect(
                    taffy::Point {
                        x: Au::from_f32_px(
                            layout.location.x + layout.padding.left + layout.border.left,
                        ) - content_box_offset.x,
                        y: Au::from_f32_px(
                            layout.location.y + layout.padding.top + layout.border.top,
                        ) - content_box_offset.y,
                    },
                    taffy::Size {
                        width: layout.size.width -
                            layout.padding.left -
                            layout.padding.right -
                            layout.border.left -
                            layout.border.right,
                        height: layout.size.height -
                            layout.padding.top -
                            layout.padding.bottom -
                            layout.border.top -
                            layout.border.bottom,
                    }
                    .map(Au::from_f32_px),
                );
                // Sanderling: the place and the size are rounded each on its own, so the end could
                // be 1/60 of a pixel before the start of the next item, which it touches. On an
                // enlarged display, that can become a whole pixel. The child has its layout already.
                let missing = |start: f32, size: f32| {
                    let end = Au::from_f32_px(start + size);
                    (end - Au::from_f32_px(start) - Au::from_f32_px(size)).max(Au::zero())
                };
                let mut content_rect = content_rect;
                content_rect.size.width += missing(layout.location.x, layout.size.width);
                content_rect.size.height += missing(layout.location.y, layout.size.height);
                let content_rect = physical_rect(content_rect, grid_mode, container_content_size);
                let padding_and_border_above =
                    Au::from_f32_px(layout.padding.top) + Au::from_f32_px(layout.border.top);

                let child_specific_layout_info: Option<SpecificLayoutInfo> =
                    std::mem::take(&mut container_ctx.child_specific_layout_infos[child_id]);
                let child_subgridded_axes = child.subgridded_axes();
                let child_subgridded_height = child_subgridded_axes.height;
                let child_is_subgrid = child_subgridded_axes.width || child_subgridded_axes.height;

                let child = &mut *child;
                let fragment_and_rect = match &mut child.taffy_level_box {
                    TaffyItemBoxInner::InFlowBox(independent_box) => {
                        let child_style = independent_box.style();
                        any_child_depends_on_block_constraints |=
                            container_ctx.child_depends_on_block_constraints[child_id] ||
                                child_subgridded_height ||
                                !child_style.writing_mode.is_horizontal() ||
                                style_block_sizing_depends_on_block_constraints(
                                    child_style,
                                    container_style.writing_mode,
                                );
                        let mut fragment_info = independent_box.base_fragment_info();
                        fragment_info
                            .flags
                            .insert(FragmentFlags::IS_FLEX_OR_GRID_ITEM);
                        let mut box_fragment = BoxFragment::new(
                            fragment_info,
                            independent_box.style().clone(),
                            std::mem::take(&mut child.child_fragments),
                            content_rect,
                            PhysicalBoxSides {
                                padding,
                                border,
                                margin,
                            },
                            child_specific_layout_info,
                        )
                        .with_baselines(Baselines {
                            first: child.taffy_baselines.first.map(|baseline| {
                                Au::from_f32_px(baseline) - padding_and_border_above
                            }),
                            last: child.taffy_baselines.last.map(|baseline| {
                                Au::from_f32_px(baseline) - padding_and_border_above
                            }),
                        });

                        child.positioning_context.layout_collected_children(
                            container_ctx.layout_context,
                            &mut box_fragment,
                        );

                        // Sanderling: wrap eligible non-subgrid in-flow grid items as
                        // `Fragment::LayoutRoot` so inner mutations can re-lay out in place
                        // without laying out sibling grid items when outputs match.
                        let child_in_flow_record =
                            container_ctx.child_in_flow_layout_records[child_id].take();
                        let is_in_flow_layout_root = container_ctx.inherited_tracks.is_none() &&
                            !child_is_subgrid &&
                            child.positioning_context.is_empty() &&
                            independent_box.can_be_in_flow_layout_root() &&
                            child_in_flow_record.is_some();

                        let flags = box_fragment.base.flags;
                        let (
                            establishes_cb_for_abs,
                            establishes_cb_for_all,
                            establishes_scroll_container,
                            writing_mode,
                        ) = {
                            let child_style = independent_box.style();
                            (
                                child_style
                                    .establishes_containing_block_for_absolute_descendants(flags),
                                child_style
                                    .establishes_containing_block_for_all_descendants(flags),
                                child_style.establishes_scroll_container(flags),
                                child_style.writing_mode,
                            )
                        };
                        *independent_box.layout_root_layout_inputs.borrow_mut() =
                            if is_in_flow_layout_root && let Some(record) = child_in_flow_record {
                                let measured_intrinsic_block =
                                    container_ctx.child_measured_intrinsic_block_size[child_id];
                                let block_size_policy = match record.lazy_block_size_fixed {
                                    Some(fixed) if !measured_intrinsic_block => {
                                        InFlowBlockSizePolicy::ExtrinsicFixed(fixed)
                                    },
                                    Some(fixed) => InFlowBlockSizePolicy::StretchedFixed {
                                        fixed,
                                        old_content_block_size: record.old_content_block_size,
                                    },
                                    None => InFlowBlockSizePolicy::Deferred {
                                        sizes: record.block_sizes,
                                        automatic_size: Size::FitContent,
                                        stretch_size: None,
                                        ratio_dependent_block_size: record
                                            .ratio_dependent_block_size,
                                        old_content_block_size: record.old_content_block_size,
                                        must_match_raw_content_block_size: true,
                                    },
                                };
                                Some(Box::new(LayoutRootInputs::InFlow(InFlowLayoutRootInputs {
                                    containing_block_for_children_size: record
                                        .containing_block_for_children_size,
                                    containing_block_size: content_box_size_override.size.clone(),
                                    containing_block_style: Some(self.style.clone()),
                                    preferred_aspect_ratio: record.preferred_aspect_ratio,
                                    block_size_policy,
                                    establishes_cb_for_abs,
                                    establishes_cb_for_all,
                                    establishes_scroll_container,
                                    writing_mode,
                                    store_baselines_on_fragment: true,
                                    old_content_size: record.old_content_size,
                                    old_baselines: record.old_baselines,
                                    old_depends_on_block_constraints: record
                                        .old_depends_on_block_constraints,
                                    old_cached_inline_content_size: None,
                                })))
                            } else {
                                None
                            };

                        let logical_content_rect = LogicalRect::from_physical(
                            content_rect,
                            container_style.writing_mode,
                            container_content_size,
                        );
                        child
                            .positioning_context
                            .adjust_static_position_of_hoisted_fragments(
                                &logical_content_rect,
                                container_style.writing_mode,
                                PositioningContextLength::zero(),
                            );
                        container_ctx
                            .positioning_context
                            .append(std::mem::take(&mut child.positioning_context));

                        let box_fragment = box_fragment.into_arc();
                        let fragment = if is_in_flow_layout_root {
                            Fragment::LayoutRoot(LayoutRootFragment::new_in_flow(box_fragment))
                        } else {
                            Fragment::Box(box_fragment)
                        };
                        FragmentAndLogicalRect::new(fragment, logical_content_rect)
                    },
                    TaffyItemBoxInner::OutOfFlowAbsolutelyPositionedBox(abs_pos_box) => {
                        has_abspos_children = true;
                        fn resolve_alignment(value: AlignFlags, auto: AlignFlags) -> AlignFlags {
                            match value {
                                AlignFlags::AUTO => auto,
                                AlignFlags::NORMAL => AlignFlags::STRETCH,
                                value => value,
                            }
                        }

                        let candidate = out_of_flow_candidates.next();
                        debug_assert_eq!(
                            candidate.map(|candidate| usize::from(candidate.node)),
                            Some(child_id)
                        );
                        let static_position_rect = candidate
                            .map(|candidate| {
                                let taffy::Point { x, y } = candidate.static_position;
                                PhysicalRect::new(
                                    PhysicalPoint::new(
                                        Au::from_f32_px(x.area.start),
                                        Au::from_f32_px(y.area.start),
                                    ) - content_box_offset,
                                    PhysicalSize::new(
                                        Au::from_f32_px(x.area.end - x.area.start),
                                        Au::from_f32_px(y.area.end - y.area.start),
                                    ),
                                )
                            })
                            .map(|rect| physical_rect(rect, grid_mode, container_content_size))
                            .unwrap_or_default();

                        let static_position_rect = LogicalRect::from_physical(
                            static_position_rect,
                            container_style.writing_mode,
                            container_content_size,
                        );

                        let hoisted_box = AbsolutelyPositionedBox::to_hoisted(
                            abs_pos_box.clone(),
                            StaticPositionRect::new(
                                static_position_rect,
                                container_style.writing_mode,
                            ),
                            LogicalVec2 {
                                inline: resolve_alignment(
                                    child.style.get_justify_self().0,
                                    justify_items.computed.0.0,
                                ),
                                block: resolve_alignment(
                                    child.style.get_align_self().0,
                                    align_items.0,
                                ),
                            },
                            container_ctx.style.writing_mode,
                        );
                        let hoisted_fragment = hoisted_box.fragment.clone();
                        container_ctx.positioning_context.push(hoisted_box);
                        FragmentAndLogicalRect::new(
                            Fragment::AbsoluteOrFixedPositionedPlaceholder(hoisted_fragment),
                            // The fragment is a `Fragment::AbsoluteOrFixedPositionedPlaceholder`
                            // with no `BaseFragment`, so the rect is unused.
                            LogicalRect::default(),
                        )
                    },
                };

                if let TaffyItemBoxInner::InFlowBox(independent_formatting_context) =
                    &child.taffy_level_box
                {
                    independent_formatting_context
                        .base
                        .set_fragment(fragment_and_rect.fragment.clone());
                }
                fragment_and_rect
            })
            .collect();
        debug_assert!(out_of_flow_candidates.next().is_none());

        // Sanderling: compute accurate block-constraint dependence for CSS Grid containers so
        // nested grids without `%`/`fr`/auto-repeat rows or block-dependent children can reuse
        // their cached layout across sizing and final layout passes.
        let container_pos = container_style.get_position();
        let container_writing_mode = container_style.writing_mode;
        let container_has_definite_block_size = content_box_size_override.block_size().is_some();
        let has_subgrid =
            container_ctx.inherited_tracks.is_some() || !container_ctx.items_of_subgrids.is_empty();
        let has_aspect_ratio = !matches!(container_pos.aspect_ratio.ratio, PreferredRatio::None);
        let container_sizing_depends_on_block_constraints =
            style_block_sizing_depends_on_block_constraints(
                container_style,
                container_writing_mode,
            );
        let row_gap_depends_on_block_size = match &container_pos.row_gap {
            GenericLengthPercentageOrNormal::Normal => false,
            GenericLengthPercentageOrNormal::LengthPercentage(lp) => lp.0.has_percentage(),
        };
        let template_rows_depend_on_block_size = match &container_pos.grid_template_rows {
            GenericGridTemplateComponent::None => false,
            GenericGridTemplateComponent::Subgrid(_) => true,
            GenericGridTemplateComponent::TrackList(list) => list.values.iter().any(|value| {
                match value {
                    TrackListValue::TrackSize(size) => track_size_depends_on_block_size(size),
                    TrackListValue::TrackRepeat(repeat) => {
                        !matches!(repeat.count, RepeatCount::Number(_)) ||
                            repeat
                                .track_sizes
                                .iter()
                                .any(track_size_depends_on_block_size)
                    },
                }
            }),
        };
        let auto_rows_depend_on_block_size = container_pos
            .grid_auto_rows
            .0
            .iter()
            .any(track_size_depends_on_block_size);
        let row_tracks_depend_on_block_size =
            template_rows_depend_on_block_size || auto_rows_depend_on_block_size;

        let independent_of_block_definiteness = container_writing_mode.is_horizontal() &&
            !has_subgrid &&
            !has_aspect_ratio &&
            !has_abspos_children &&
            !container_sizing_depends_on_block_constraints &&
            !row_gap_depends_on_block_size &&
            !row_tracks_depend_on_block_size &&
            !any_child_depends_on_block_constraints;

        let align_content_is_start = matches!(
            container_pos.align_content.primary().value(),
            AlignFlags::START | AlignFlags::FLEX_START | AlignFlags::LEFT
        );

        let (depends_on_block_constraints, block_size_dependence) =
            if independent_of_block_definiteness &&
                align_content_is_start &&
                !container_has_definite_block_size
            {
                (false, BlockSizeDependence::Full)
            } else if independent_of_block_definiteness && !container_has_definite_block_size {
                (true, BlockSizeDependence::FixedSizeOnly)
            } else {
                (true, BlockSizeDependence::Full)
            };
        record_last_layout_block_size_dependence(&self.style, block_size_dependence);

        IndependentFormattingContextLayoutResult {
            fragments: FragmentChildren::Logical(fragments_and_rects),
            content_block_size: container_content_size.block,
            content_inline_size_for_table: None,
            baselines: Baselines {
                first: output
                    .baselines
                    .first
                    .map(|baseline| Au::from_f32_px(baseline) - content_box_offset.y),
                last: output
                    .baselines
                    .last
                    .map(|baseline| Au::from_f32_px(baseline) - content_box_offset.y),
            },

            depends_on_block_constraints,
            specific_layout_info: container_ctx.specific_layout_info,
            collapsible_margins_in_children: CollapsedBlockMargins::zero(),
        }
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

    pub(crate) fn subtree_size(&self) -> usize {
        self.children
            .iter()
            .map(|child| child.borrow().with_base(|base| base.subtree_size()))
            .sum()
    }
}
