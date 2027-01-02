/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::atomic::Ordering;

use app_units::Au;
use atomic_refcell::AtomicRefCell;
use layout_api::LayoutNode;
use malloc_size_of_derive::MallocSizeOf;
use script::layout_dom::{ServoDangerousStyleElement, ServoLayoutNode};
use servo_arc::Arc;
use style::Zero;
use style::context::SharedStyleContext;
use style::logical_geometry::LogicalAxis;
use style::properties::ComputedValues;
use style::properties::longhands::box_sizing::computed_value::T as BoxSizing;
use style::selector_parser::PseudoElement;
use style::values::computed::{Contain, MaxSize as StyleMaxSize, Size as StyleSize};
use style::values::specified::align::AlignFlags;
use style::values::specified::length::ViewportVariant;

use crate::anchor_positioning::AnchoringState;
use crate::containing_block::{
    AvailableBlockSize, ConstraintSpace, ContainingBlock, ContainingBlockSize,
    IndefiniteContainingBlock, IndefiniteContainingBlockSize,
};
use crate::context::LayoutContext;
use crate::disposal::dispose;
use crate::dom::{LayoutBox, NodeExt, WeakLayoutBox};
use crate::dom_traversal::{Contents, NodeAndStyleInfo, NonReplacedContents};
use crate::flexbox::FlexContainer;
use crate::flow::inline::InlineFormattingContext;
use crate::flow::{BlockFormattingContext, ContentAlignment, columns};
use crate::foreign_objects::ForeignObjects;
use crate::fragment_tree::{BaseFragmentInfo, CollapsedBlockMargins, FragmentFlags};
use crate::geom::LogicalVec2;
use crate::layout_box_base::{IndependentFormattingContextLayoutResult, LayoutBoxBase};
use crate::layout_root::{LayoutRootAttempts, LayoutRootInputs};
use crate::math::MathContainer;
use crate::positioned::PositioningContext;
use crate::replaced::ReplacedContents;
use crate::sizing::{
    self, ComputeInlineContentSizes, ContentSizes, InlineContentSizesResult, LazySize, Size,
    SizeConstraint,
};
use crate::style_ext::{
    AspectRatio, Clamp, ComputedValuesExt, Display, DisplayInside, LayoutStyle,
};
use crate::table::Table;
use crate::taffy::TaffyContainer;
use crate::{ArcRefCell, PropagatedBoxTreeData};

/// <https://drafts.csswg.org/css-display/#independent-formatting-context>
#[derive(Debug, MallocSizeOf)]
pub(crate) struct IndependentFormattingContext {
    pub base: LayoutBoxBase,
    // Private so that code outside of this module cannot match variants; it should go
    // through methods instead. This reduces accidental layout-mode-specific behavior,
    // and avoids the risk of accidentally calling `layout()` on the inner contents,
    // which would bypass caching and be bad for performance.
    contents: IndependentFormattingContextContents,
    /// Data that was originally propagated down to this [`IndependentFormattingContext`]
    /// during creation. This is used during incremental layout.
    pub propagated_data: PropagatedBoxTreeData,
    /// If this [`IndependentFormattingContext`] was a layout root, this stores the data
    /// necessary to lay it out again.
    pub layout_root_layout_inputs: AtomicRefCell<Option<Box<LayoutRootInputs>>>,
    /// Sanderling: how laying this out alone has gone so far.
    pub layout_root_attempts: LayoutRootAttempts,
    /// Added for Sanderling: how this was placed the last time, if it is anchored to something.
    pub anchoring: AtomicRefCell<Option<Box<AnchoringState>>>,
}

#[derive(Debug, MallocSizeOf)]
pub(crate) enum IndependentFormattingContextContents {
    // Additionally to the replaced contents, replaced boxes may have an inner widget.
    Replaced(
        ReplacedContents,
        Option<ArcRefCell<IndependentFormattingContext>>,
    ),
    Flow(BlockFormattingContext),
    Flex(FlexContainer),
    Grid(TaffyContainer),
    Table(Table),
    /// Sanderling: a part of a formula.
    Math(MathContainer),
    // Other layout modes go here
}

impl IndependentFormattingContextContents {
    fn subtree_size(&self) -> usize {
        match self {
            IndependentFormattingContextContents::Replaced(replaced, widget) => {
                widget
                    .as_ref()
                    .map_or(0, |widget| widget.borrow().subtree_size()) +
                    replaced
                        .foreign_objects
                        .as_ref()
                        .map_or(0, |objects| objects.subtree_size())
            },
            IndependentFormattingContextContents::Flow(block_formatting_context) => {
                block_formatting_context.contents.subtree_size()
            },
            IndependentFormattingContextContents::Flex(flex_container) => {
                flex_container.subtree_size()
            },
            IndependentFormattingContextContents::Grid(taffy_container) => {
                taffy_container.subtree_size()
            },
            IndependentFormattingContextContents::Table(table) => table.subtree_size(),
            IndependentFormattingContextContents::Math(math) => math.subtree_size(),
        }
    }
}

/// The baselines of a layout or a [`crate::fragment_tree::BoxFragment`]. Some layout
/// uses the first and some layout uses the last.
#[derive(Clone, Copy, Default, Eq, MallocSizeOf, PartialEq)]
pub(crate) struct Baselines {
    pub first: Option<Au>,
    pub last: Option<Au>,
}

impl std::fmt::Debug for Baselines {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let as_string =
            |value: Option<Au>| value.map_or_else(|| "-".into(), |value| format!("{value:?}"));
        let first = as_string(self.first);
        let last = as_string(self.last);
        write!(f, "{first}/{last}")
    }
}

impl Baselines {
    pub(crate) fn offset(&self, block_offset: Au) -> Baselines {
        Self {
            first: self.first.map(|first| first + block_offset),
            last: self.last.map(|last| last + block_offset),
        }
    }
}

impl IndependentFormattingContext {
    pub(crate) fn new(
        base: LayoutBoxBase,
        contents: IndependentFormattingContextContents,
        propagated_data: PropagatedBoxTreeData,
    ) -> Self {
        base.set_subtree_size(contents.subtree_size() + 1);
        Self {
            base,
            contents,
            propagated_data,
            layout_root_layout_inputs: None.into(),
            layout_root_attempts: Default::default(),
            anchoring: None.into(),
        }
    }

    pub(crate) fn rebuild(
        &mut self,
        layout_context: &LayoutContext,
        node_and_style_info: &NodeAndStyleInfo,
    ) {
        let contents = Contents::for_element(node_and_style_info.node, layout_context);
        let display = match Display::from(node_and_style_info.style.get_box().display) {
            Display::None | Display::Contents => {
                unreachable!("Should never try to rebuild IndependentFormattingContext with no box")
            },
            Display::GeneratingBox(display) => {
                display.used_value_for_contents(&contents, node_and_style_info)
            },
        };

        // This ensures that the `FragmentFlags` of this `BaseFragmentInfo` reflect the
        // current layout and not the set that was calculated during previous layouts.
        self.base.base_fragment_info = node_and_style_info.into();

        let mut contents = Self::construct_contents(
            layout_context,
            node_and_style_info,
            &mut self.base.base_fragment_info,
            display.display_inside(),
            contents,
            self.propagated_data,
        );
        // Sanderling: without this, `vertical-align` stops working in a cell whose contents change.
        if let (
            IndependentFormattingContextContents::Flow(new),
            IndependentFormattingContextContents::Flow(old),
        ) = (&mut contents, &self.contents)
        {
            new.is_table_cell = old.is_table_cell;
        }
        dispose(
            std::mem::replace(&mut self.contents, contents),
            self.base.subtree_size(),
        );
        self.base.set_subtree_size(self.contents.subtree_size() + 1);

        self.base.clear_fragments_and_dirty_fragment_cache();
        *self.base.cached_inline_content_size.borrow_mut() = None;
        self.base.repair_style(&node_and_style_info.style);
    }

    pub(crate) fn construct(
        context: &LayoutContext,
        node_and_style_info: &NodeAndStyleInfo,
        display_inside: DisplayInside,
        contents: Contents,
        propagated_data: PropagatedBoxTreeData,
    ) -> Self {
        let mut base_fragment_info: BaseFragmentInfo = node_and_style_info.into();
        let contents = Self::construct_contents(
            context,
            node_and_style_info,
            &mut base_fragment_info,
            display_inside,
            contents,
            propagated_data,
        );

        let base = LayoutBoxBase::new(base_fragment_info, node_and_style_info.style.clone());
        base.set_subtree_size(contents.subtree_size() + 1);

        Self {
            base,
            contents,
            propagated_data,
            layout_root_layout_inputs: None.into(),
            layout_root_attempts: Default::default(),
            anchoring: None.into(),
        }
    }

    fn construct_contents(
        context: &LayoutContext,
        node_and_style_info: &NodeAndStyleInfo,
        base_fragment_info: &mut BaseFragmentInfo,
        display_inside: DisplayInside,
        contents: Contents,
        propagated_data: PropagatedBoxTreeData,
    ) -> IndependentFormattingContextContents {
        let non_replaced_contents = match contents {
            Contents::Replaced(mut contents) => {
                base_fragment_info.flags.insert(FragmentFlags::IS_REPLACED);

                // Some replaced elements can have inner widgets, e.g. `<video controls>`.
                let node = node_and_style_info.node;
                let should_make_widget = node.pseudo_element_chain().is_empty() &&
                    node.is_root_of_user_agent_widget() &&
                    !contents.is_content_replacement;
                let widget = should_make_widget.then(|| {
                    Self::construct_for_widget(context, node_and_style_info, propagated_data)
                });

                if contents.is_inline_svg() {
                    contents.foreign_objects =
                        ForeignObjects::construct(context, node, propagated_data);
                }

                return IndependentFormattingContextContents::Replaced(contents, widget);
            },
            Contents::Widget(non_replaced_contents) => {
                base_fragment_info.flags.insert(FragmentFlags::IS_WIDGET);
                non_replaced_contents
            },
            Contents::NonReplaced(non_replaced_contents) => non_replaced_contents,
        };

        match display_inside {
            DisplayInside::Flow { is_list_item } | DisplayInside::FlowRoot { is_list_item } => {
                IndependentFormattingContextContents::Flow(BlockFormattingContext::construct(
                    context,
                    node_and_style_info,
                    non_replaced_contents,
                    propagated_data,
                    is_list_item,
                    false, /* is_table_cell */
                ))
            },
            DisplayInside::Grid => {
                IndependentFormattingContextContents::Grid(TaffyContainer::construct(
                    context,
                    node_and_style_info,
                    non_replaced_contents,
                    propagated_data,
                    base_fragment_info.flags,
                ))
            },
            DisplayInside::Math if MathContainer::is_plain_token(node_and_style_info) => {
                IndependentFormattingContextContents::Flow(BlockFormattingContext::construct(
                    context,
                    node_and_style_info,
                    non_replaced_contents,
                    propagated_data,
                    false, /* is_list_item */
                    false, /* is_table_cell */
                ))
            },
            DisplayInside::Math => {
                IndependentFormattingContextContents::Math(MathContainer::construct(
                    context,
                    node_and_style_info,
                    non_replaced_contents,
                    propagated_data,
                ))
            },
            DisplayInside::Flex => {
                IndependentFormattingContextContents::Flex(FlexContainer::construct(
                    context,
                    node_and_style_info,
                    non_replaced_contents,
                    propagated_data,
                ))
            },
            DisplayInside::Table => {
                let table_grid_style = context
                    .style_context
                    .stylist
                    .style_for_anonymous::<ServoDangerousStyleElement>(
                        &context.style_context.guards,
                        &PseudoElement::ServoTableGrid,
                        &node_and_style_info.style,
                    );
                base_fragment_info.flags.insert(FragmentFlags::DO_NOT_PAINT);
                IndependentFormattingContextContents::Table(Table::construct(
                    context,
                    node_and_style_info,
                    table_grid_style,
                    non_replaced_contents,
                    propagated_data,
                ))
            },
        }
    }

    fn construct_for_widget(
        context: &LayoutContext,
        node_and_style_info: &NodeAndStyleInfo,
        propagated_data: PropagatedBoxTreeData,
    ) -> ArcRefCell<IndependentFormattingContext> {
        let widget_info = node_and_style_info
            .with_pseudo_element(context, PseudoElement::ServoAnonymousBox)
            .expect("Should always be able to construct info for anonymous boxes.");
        // Use a block formatting context for the widget, since the display inside is always flow.
        let widget_contents =
            IndependentFormattingContextContents::Flow(BlockFormattingContext::construct(
                context,
                &widget_info,
                NonReplacedContents::OfElement,
                propagated_data,
                false, /* is_list_item */
                false, /* is_table_cell */
            ));

        let box_slot = widget_info.node.box_slot();
        let widget_base = LayoutBoxBase::new((&widget_info).into(), widget_info.style);
        let widget = ArcRefCell::new(Self::new(widget_base, widget_contents, propagated_data));
        box_slot.set(LayoutBox::Widget(widget.clone()));
        widget
    }

    #[inline]
    pub fn style(&self) -> &Arc<ComputedValues> {
        &self.base.style
    }

    #[inline]
    pub fn base_fragment_info(&self) -> BaseFragmentInfo {
        self.base.base_fragment_info
    }

    pub(crate) fn inline_content_sizes(
        &self,
        layout_context: &LayoutContext,
        constraint_space: &ConstraintSpace,
    ) -> InlineContentSizesResult {
        if self.is_orthogonal_to_parent() {
            return self.orthogonal_content_sizes(layout_context, constraint_space);
        }

        let turned_constraint_space;
        let constraint_space = match self.base.is_container_turned.load(Ordering::Relaxed) {
            true => {
                turned_constraint_space = constraint_space.for_turned_container();
                &turned_constraint_space
            },
            false => constraint_space,
        };
        let mut result =
            self.base
                .inline_content_sizes(layout_context, constraint_space, &self.contents);
        // Sanderling
        if matches!(
            self.contents,
            IndependentFormattingContextContents::Flow(..)
        ) {
            result.sizes = columns::content_sizes(self.style(), result.sizes);
        }
        // Sanderling: the tracks of a grid count, also if what is in it does not.
        if let IndependentFormattingContextContents::Grid(grid) = &self.contents &&
            self.base.containment().contains(Contain::INLINE_SIZE) &&
            self.base.contained_size().inline.is_none()
        {
            result.sizes = grid.inline_sizes_without_items(layout_context);
            self.base
                .transfer_block_size(constraint_space, &mut result);
        }
        result
    }

    /// Sanderling: whether the lines in this box are perpendicular to those of its container.
    #[inline]
    pub(crate) fn is_orthogonal_to_parent(&self) -> bool {
        !self.is_replaced() && self.base.is_orthogonal()
    }

    /// Sanderling: how long the lines are in a box that is perpendicular to its container. All sizes
    /// that come in are block sizes for the container.
    /// <https://drafts.csswg.org/css-writing-modes/#orthogonal-auto>
    fn length_of_orthogonal_lines(
        &self,
        layout_context: &LayoutContext,
        block_size: SizeConstraint,
        available_block_size: AvailableBlockSize,
        own_block_size: SizeConstraint,
    ) -> Au {
        let own_content_sizes = || {
            let constraint_space = ConstraintSpace::new(own_block_size, &self.base.style, None);
            self.base
                .inline_content_sizes(layout_context, &constraint_space, &self.contents)
                .sizes
        };
        let (min, max) = match block_size {
            // A table is never smaller than what is in it.
            SizeConstraint::Definite(size) if self.is_table() => {
                return size.max(own_content_sizes().min_content);
            },
            SizeConstraint::Definite(size) => return size,
            SizeConstraint::MinMax(min, max) if self.is_table() => {
                let min = min.max(own_content_sizes().min_content);
                (min, max.map(|max| max.max(min)))
            },
            SizeConstraint::MinMax(min, max) => (min, max),
        };
        let from_viewport = || {
            let viewport = layout_context
                .style_context
                .stylist
                .device()
                .au_viewport_size_for_viewport_unit_resolution(ViewportVariant::Large);
            let is_vertical = self.base.style.writing_mode.is_vertical();
            let viewport_size = match is_vertical {
                true => viewport.height,
                false => viewport.width,
            };
            let whole_size = self
                .fixed_size_of_nearest_scroller(is_vertical)
                .map_or(viewport_size, |size| size.min(viewport_size));
            // The edges along its own lines, for which it is its own container here.
            let pbm = self
                .layout_style()
                .content_box_sizes_and_padding_border_margin(&IndefiniteContainingBlock {
                    size: IndefiniteContainingBlockSize::default(),
                    style: &self.base.style,
                })
                .pbm;
            let edges = pbm.padding_border_sums.inline +
                pbm.margin.map(|margin| margin.auto_is(Au::zero)).inline_sum();
            (whole_size, Au::zero().max(whole_size - edges), pbm)
        };
        let available = match available_block_size {
            AvailableBlockSize::Definite(size) => size,
            AvailableBlockSize::AtMost(size) => size.min(from_viewport().1),
            AvailableBlockSize::Unknown => from_viewport().1,
            AvailableBlockSize::Indefinite => {
                let (whole_size, available, pbm) = from_viewport();
                // A percentage has nothing else to refer to, either.
                let own_size = self.base.style.box_size(self.base.style.writing_mode).inline;
                if let Size::Numeric(size) = &own_size &&
                    size.has_percentage()
                {
                    let size = size.to_used_value(whole_size);
                    let size = match self.base.style.get_position().box_sizing {
                        BoxSizing::ContentBox => size,
                        BoxSizing::BorderBox => size - pbm.padding_border_sums.inline,
                    };
                    return size.clamp_between_extremums(min, max);
                }
                available
            },
        };
        let available = max.map_or(available, |max| available.min(max));
        own_content_sizes()
            .shrink_to_fit(available)
            .clamp_between_extremums(min, max)
    }

    /// Sanderling: how high (or wide) the nearest box around this one is that can be scrolled, if its
    /// style gives it a fixed size.
    fn fixed_size_of_nearest_scroller(&self, is_height: bool) -> Option<Au> {
        let fixed = |size: &StyleSize| match size {
            StyleSize::LengthPercentage(size) => size.0.to_length().map(Au::from),
            _ => None,
        };
        let fixed_max = |size: &StyleMaxSize| match size {
            StyleMaxSize::LengthPercentage(size) => size.0.to_length().map(Au::from),
            _ => None,
        };
        let mut ancestor = self.base.parent_box();
        while let Some(layout_box) = ancestor {
            // The items of a grid are being changed while they are laid out.
            if matches!(layout_box, LayoutBox::TaffyItemBox(_)) {
                return None;
            }
            let found = layout_box.with_base(|base| {
                if base
                    .style
                    .establishes_scroll_container(base.base_fragment_info.flags)
                {
                    let style = base.style.get_position();
                    let (size, min, max) = match is_height {
                        true => (&style.height, &style.min_height, &style.max_height),
                        false => (&style.width, &style.min_width, &style.max_width),
                    };
                    let max = fixed_max(max);
                    let size = match (fixed(size), max) {
                        (Some(size), Some(max)) => Some(size.min(max)),
                        (size, max) => size.or(max),
                    };
                    return Err(size.map(|size| size.max(fixed(min).unwrap_or_default())));
                }
                Ok(base.parent_box())
            });
            match found {
                Some(Ok(parent)) => ancestor = parent,
                Some(Err(size)) => return size,
                None => return None,
            }
        }
        None
    }

    /// Sanderling: the inline sizes that a box asks its container for are the height of its lines
    /// together, if these are perpendicular to those of the container.
    fn orthogonal_content_sizes(
        &self,
        layout_context: &LayoutContext,
        constraint_space: &ConstraintSpace,
    ) -> InlineContentSizesResult {
        let inline_size = self.length_of_orthogonal_lines(
            layout_context,
            constraint_space.maybe_quirky_block_size,
            constraint_space.available_block_size,
            SizeConstraint::default(),
        );
        let own_containing_block = ContainingBlock {
            size: ContainingBlockSize::new(inline_size, SizeConstraint::default()),
            style: &self.base.style,
        };
        let layout = self.layout(
            layout_context,
            &mut PositioningContext::default(),
            &own_containing_block,
            &own_containing_block,
            None,
            &LazySize::intrinsic(),
        );
        let mut result = InlineContentSizesResult {
            sizes: layout.content_block_size.into(),
            depends_on_block_constraints: true,
        };
        self.base.transfer_block_size(constraint_space, &mut result);
        result
    }

    /// Sanderling: lays out a box whose lines are perpendicular to those of its container. The
    /// sizes that come in and go out are those that the container sees.
    /// <https://drafts.csswg.org/css-writing-modes/#orthogonal-flows>
    fn layout_orthogonally(
        &self,
        layout_context: &LayoutContext,
        positioning_context: &mut PositioningContext,
        containing_block_for_children: &ContainingBlock,
        containing_block: &ContainingBlock,
        preferred_aspect_ratio: Option<AspectRatio>,
    ) -> (IndependentFormattingContextLayoutResult, bool) {
        let block_size = match containing_block_for_children.size.has_quirky_block_size.0 {
            true => SizeConstraint::default(),
            false => containing_block_for_children.maybe_quirky_block_size(),
        };
        let pbm = self
            .layout_style()
            .content_box_sizes_and_padding_border_margin(&containing_block.into())
            .pbm;
        let pbm_block_sum = pbm.padding_border_sums.block +
            pbm.margin.map(|margin| margin.auto_is(Au::zero)).block_sum();
        let own_block_size = containing_block_for_children.inline_size();
        let box_size = self
            .base
            .style
            .box_size(containing_block.style.writing_mode);
        let is_grid = containing_block.style.slow_clone_display().inside() ==
            style::values::specified::box_::DisplayInside::Grid;
        let is_stretched_in_grid = || {
            let position = self.base.style.get_position();
            let alignment = match position.justify_self.0.value() {
                AlignFlags::AUTO => containing_block
                    .style
                    .get_position()
                    .justify_items
                    .computed
                    .0
                    .0
                    .value(),
                alignment => alignment,
            };
            is_grid && matches!(alignment, AlignFlags::NORMAL | AlignFlags::STRETCH)
        };
        let specified_block_size = match box_size.inline {
            Size::Numeric(_) => SizeConstraint::Definite(own_block_size),
            _ if is_stretched_in_grid() => SizeConstraint::Definite(own_block_size),
            _ => SizeConstraint::default(),
        };
        let available_block_size = match containing_block.available_block_size(pbm_block_sum) {
            // The rows of a grid can still get a height, to which a percentage then refers.
            AvailableBlockSize::Indefinite
                if is_grid =>
            {
                AvailableBlockSize::Unknown
            },
            available_block_size => available_block_size,
        };
        let inline_size = self.length_of_orthogonal_lines(
            layout_context,
            block_size,
            available_block_size,
            specified_block_size,
        );
        let own_containing_block = ContainingBlock {
            size: ContainingBlockSize::new(
                inline_size,
                match self.is_table() {
                    // This size has room for the caption, which is not for the rows.
                    true => specified_block_size,
                    false => SizeConstraint::Definite(own_block_size),
                },
            ),
            style: &self.base.style,
        };
        let (mut result, is_cached) = self.layout_and_is_cached(
            layout_context,
            positioning_context,
            &own_containing_block,
            &own_containing_block,
            preferred_aspect_ratio,
            &LazySize::from(own_block_size),
        );
        result.content_block_size = result
            .content_inline_size_for_table
            .take()
            .unwrap_or(inline_size);
        // The container makes up a baseline from the edges of the box.
        result.baselines = Baselines::default();
        result.collapsible_margins_in_children = CollapsedBlockMargins::zero();
        result.depends_on_block_constraints = true;
        (result, is_cached)
    }

    /// Computes the tentative intrinsic block sizes that may be needed while computing
    /// the intrinsic inline sizes. Therefore, this ignores the values of the sizing
    /// properties in both axes.
    /// A return value of `None` indicates that there is no suitable tentative intrinsic
    /// block size, so intrinsic keywords in the block sizing properties will be ignored,
    /// possibly resulting in an indefinite [`SizeConstraint`] for computing the intrinsic
    /// inline sizes and laying out the contents.
    /// A return value of `Some` indicates that intrinsic keywords in the block sizing
    /// properties will be resolved as the contained value, guaranteeing a definite amount
    /// for computing the intrinsic inline sizes and laying out the contents.
    pub(crate) fn tentative_block_content_size(
        &self,
        preferred_aspect_ratio: Option<AspectRatio>,
        inline_stretch_size: Option<Au>,
    ) -> Option<ContentSizes> {
        let result = self.tentative_block_content_size_with_dependency(
            preferred_aspect_ratio,
            inline_stretch_size,
        );
        Some(result?.0)
    }

    /// Same as [`Self::tentative_block_content_size()`], but if there is a tentative intrinsic
    /// block size, it also includes a bool which will be true if the former depends on
    /// the provided `inline_stretch_size`.
    pub(crate) fn tentative_block_content_size_with_dependency(
        &self,
        preferred_aspect_ratio: Option<AspectRatio>,
        inline_stretch_size: Option<Au>,
    ) -> Option<(ContentSizes, bool)> {
        // See <https://github.com/w3c/csswg-drafts/issues/12333> regarding the difference
        // in behavior for the replaced and non-replaced cases.
        match &self.contents {
            IndependentFormattingContextContents::Replaced(contents, _) => {
                // For replaced elements with no ratio, the returned value doesn't matter.
                let ratio = preferred_aspect_ratio?;
                let writing_mode = self.base.writing_mode_of_sizes();
                let natural_sizes = contents.logical_natural_sizes(writing_mode);
                let (block_size, depends_on_inline_stretch_size) =
                    match (natural_sizes.block, natural_sizes.inline) {
                        (Some(block_size), None) => (block_size, false),
                        (_, Some(inline_size)) => (
                            ratio.compute_dependent_size(LogicalAxis::Block, inline_size),
                            false,
                        ),
                        (None, None) => (
                            ratio.compute_dependent_size(
                                LogicalAxis::Block,
                                inline_stretch_size.unwrap_or_default(),
                            ),
                            true,
                        ),
                    };
                Some((block_size.into(), depends_on_inline_stretch_size))
            },
            _ => None,
        }
    }

    pub(crate) fn outer_inline_content_sizes(
        &self,
        layout_context: &LayoutContext,
        containing_block: &IndefiniteContainingBlock,
        auto_minimum: &LogicalVec2<Au>,
        auto_block_size_stretches_to_containing_block: bool,
        skippable_for_block_percentage_quirk: bool,
    ) -> InlineContentSizesResult {
        sizing::outer_inline(
            &self.base,
            &self.layout_style(),
            containing_block,
            auto_minimum,
            auto_block_size_stretches_to_containing_block,
            self.is_replaced(),
            true, /* establishes_containing_block */
            skippable_for_block_percentage_quirk,
            |padding_border_sums| self.preferred_aspect_ratio(padding_border_sums),
            |constraint_space| self.inline_content_sizes(layout_context, constraint_space),
            |preferred_aspect_ratio| {
                self.tentative_block_content_size(preferred_aspect_ratio, None)
            },
        )
    }

    pub(crate) fn repair_style(
        &mut self,
        context: &SharedStyleContext,
        node: &ServoLayoutNode,
        new_style: &Arc<ComputedValues>,
    ) {
        self.base.repair_style(new_style);
        match &mut self.contents {
            IndependentFormattingContextContents::Replaced(replaced, ..) => {
                *replaced.selected_style.borrow_mut() = node.selected_style(context);
            },
            IndependentFormattingContextContents::Flow(block_formatting_context) => {
                block_formatting_context.repair_style(context, node, new_style);
            },
            IndependentFormattingContextContents::Flex(flex_container) => {
                flex_container.repair_style(new_style)
            },
            IndependentFormattingContextContents::Grid(taffy_container) => {
                taffy_container.repair_style(new_style)
            },
            IndependentFormattingContextContents::Table(table) => {
                table.repair_style(context, new_style, &self.base)
            },
            IndependentFormattingContextContents::Math(math) => math.repair_style(new_style),
        }
    }

    /// Added for Sanderling: lays out with another style for a while, which differs only in sizes,
    /// margins, insets and alignment. Returns the one that it had.
    pub(crate) fn swap_style(&mut self, new_style: Arc<ComputedValues>) -> Arc<ComputedValues> {
        match &mut self.contents {
            IndependentFormattingContextContents::Flex(flex_container) => {
                flex_container.repair_style(&new_style)
            },
            IndependentFormattingContextContents::Grid(taffy_container) => {
                taffy_container.repair_style(&new_style)
            },
            IndependentFormattingContextContents::Table(table) => table.set_style(&new_style),
            IndependentFormattingContextContents::Math(math) => math.repair_style(&new_style),
            IndependentFormattingContextContents::Flow(_) |
            IndependentFormattingContextContents::Replaced(..) => {},
        }
        std::mem::replace(&mut self.base.style, new_style)
    }

    #[inline]
    pub(crate) fn is_block_container(&self) -> bool {
        matches!(self.contents, IndependentFormattingContextContents::Flow(_))
    }

    #[inline]
    pub(crate) fn is_replaced(&self) -> bool {
        matches!(
            self.contents,
            IndependentFormattingContextContents::Replaced(_, _)
        )
    }

    #[inline]
    pub(crate) fn is_table(&self) -> bool {
        matches!(
            &self.contents,
            IndependentFormattingContextContents::Table(_)
        )
    }

    /// Sanderling: whether this is an inline `<svg>` with HTML in it.
    pub(crate) fn has_foreign_objects(&self) -> bool {
        matches!(
            &self.contents,
            IndependentFormattingContextContents::Replaced(replaced, _)
                if replaced.foreign_objects.is_some()
        )
    }

    /// Sanderling: the grid that this is, if it is one.
    #[inline]
    pub(crate) fn grid_container(&self) -> Option<&TaffyContainer> {
        match &self.contents {
            IndependentFormattingContextContents::Grid(container) => Some(container),
            _ => None,
        }
    }

    /// Sanderling: the part of a formula that this is, if it is one.
    #[inline]
    pub(crate) fn math_container(&self) -> Option<&MathContainer> {
        match &self.contents {
            IndependentFormattingContextContents::Math(container) => Some(container),
            _ => None,
        }
    }

    /// Sanderling: a flexbox whose items are below each other says that its contents are as high as it
    /// was made, so how high they want to be has to be asked for on its own.
    pub(crate) fn reports_used_block_size(&self) -> bool {
        match &self.contents {
            IndependentFormattingContextContents::Flex(flex) => flex.is_column(),
            _ => false,
        }
    }

    #[inline]
    pub(crate) fn is_grid(&self) -> bool {
        matches!(
            &self.contents,
            IndependentFormattingContextContents::Grid(_)
        )
    }

    /// Sanderling: whether this [`IndependentFormattingContext`] is eligible to be wrapped
    /// as an in-flow `Fragment::LayoutRoot` for speculative in-place re-layout.
    pub(crate) fn can_be_in_flow_layout_root(&self) -> bool {
        if self.layout_root_attempts.are_paused() {
            return false;
        }
        let is_eligible_contents = match &self.contents {
            IndependentFormattingContextContents::Flow(bfc) => bfc.textarea_size.is_none(),
            IndependentFormattingContextContents::Flex(_) => true,
            IndependentFormattingContextContents::Grid(_) => {
                let axes = crate::taffy::subgrid::subgridded_axes(&self.base.style);
                !axes.width && !axes.height
            },
            IndependentFormattingContextContents::Replaced(..) |
            IndependentFormattingContextContents::Table(_) |
            IndependentFormattingContextContents::Math(_) => false,
        };
        if !is_eligible_contents {
            return false;
        }
        if self.base.base_fragment_info.is_anonymous() {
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
        !self.is_orthogonal_to_parent() &&
            !style.in_top_layer() &&
            !style.get_box().position.is_absolutely_positioned()
    }

    #[servo_tracing::instrument(
        name = "IndependentFormattingContext::layout_without_caching",
        skip_all
    )]
    fn layout_without_caching(
        &self,
        layout_context: &LayoutContext,
        positioning_context: &mut PositioningContext,
        containing_block_for_children: &ContainingBlock,
        containing_block: &ContainingBlock,
        preferred_aspect_ratio: Option<AspectRatio>,
        lazy_block_size: &LazySize,
    ) -> IndependentFormattingContextLayoutResult {
        match &self.contents {
            IndependentFormattingContextContents::Replaced(replaced, widget) => {
                let mut replaced_layout = replaced.layout(
                    layout_context,
                    containing_block_for_children,
                    preferred_aspect_ratio,
                    &self.base,
                    lazy_block_size,
                );
                // Widget should know the size of the replaced contents.
                let resolved_block_size =
                    lazy_block_size.resolve(|| replaced_layout.content_block_size);
                let widget_containing_block = ContainingBlock {
                    size: ContainingBlockSize::new(
                        containing_block_for_children.inline_size(),
                        SizeConstraint::Definite(resolved_block_size),
                    ),
                    style: &self.base.style,
                };
                if let Some(widget) = widget {
                    let widget_layout = widget.borrow().layout(
                        layout_context,
                        positioning_context,
                        &widget_containing_block,
                        &widget_containing_block,
                        None,
                        &LazySize::intrinsic(),
                    );

                    replaced_layout.fragments.append(widget_layout.fragments);
                }
                replaced_layout
            },
            IndependentFormattingContextContents::Flow(bfc) => bfc.layout(
                layout_context,
                positioning_context,
                containing_block_for_children,
                lazy_block_size,
                Some(&self.base),
            ),
            IndependentFormattingContextContents::Flex(fc) => fc.layout(
                layout_context,
                positioning_context,
                containing_block_for_children,
                lazy_block_size,
            ),
            IndependentFormattingContextContents::Grid(fc) => fc.layout(
                layout_context,
                positioning_context,
                containing_block_for_children,
                containing_block,
            ),
            IndependentFormattingContextContents::Table(table) => table.layout(
                layout_context,
                positioning_context,
                containing_block_for_children,
                containing_block,
            ),
            IndependentFormattingContextContents::Math(math) => math.layout(
                layout_context,
                positioning_context,
                containing_block_for_children,
                lazy_block_size,
            ),
        }
    }

    pub(crate) fn layout_and_is_cached(
        &self,
        layout_context: &LayoutContext,
        positioning_context: &mut PositioningContext,
        containing_block_for_children: &ContainingBlock,
        containing_block: &ContainingBlock,
        preferred_aspect_ratio: Option<AspectRatio>,
        lazy_block_size: &LazySize,
    ) -> (IndependentFormattingContextLayoutResult, bool) {
        if !self.is_replaced() &&
            containing_block.style.writing_mode.is_vertical() !=
                self.base.style.writing_mode.is_vertical()
        {
            return self.layout_orthogonally(
                layout_context,
                positioning_context,
                containing_block_for_children,
                containing_block,
                preferred_aspect_ratio,
            );
        }

        // Sanderling: a flex item can have been given its block size already, see
        // `applicable_for_fixed_block_size()`.
        let fixed_block_size = lazy_block_size.resolved();
        let content_block_size_under_default_constraint = match self
            .base
            .cached_independent_formatting_context_layout_if_applicable(
                positioning_context,
                containing_block_for_children,
                fixed_block_size,
            ) {
            Ok(cached_layout_result) => return (cached_layout_result, true),
            Err(v) => v,
        };

        #[cfg(feature = "tracing")]
        tracing::debug!(
            name: "IndependentFormattingContext::layout cache miss",
            required = ?containing_block_for_children.size,
        );
        let mut child_positioning_context = PositioningContext::default();
        // Sanderling: the height of a container with `container-type: size` does not depend on what is
        // in it.
        let has_contained_block_size = self.base.containment().contains(Contain::BLOCK_SIZE);
        let contained_block_size = || {
            let size = self.base.contained_size().block;
            size.unwrap_or_else(|| match &self.contents {
                IndependentFormattingContextContents::Grid(grid) => grid.block_size_without_items(
                    layout_context,
                    containing_block_for_children.size.inline_size,
                ),
                _ => Au::zero(),
            })
        };
        if has_contained_block_size {
            lazy_block_size.resolve(contained_block_size);
        }
        let mut result = self.layout_without_caching(
            layout_context,
            &mut child_positioning_context,
            containing_block_for_children,
            containing_block,
            preferred_aspect_ratio,
            lazy_block_size,
        );
        if has_contained_block_size {
            result.content_block_size = contained_block_size();
        }
        // Sanderling: <https://drafts.csswg.org/css-contain-2/#containment-layout>
        if self.base.containment().contains(Contain::LAYOUT) {
            result.baselines = Baselines::default();
        }
        self.base.cache_independent_formatting_context_layout(
            containing_block_for_children,
            &child_positioning_context,
            content_block_size_under_default_constraint,
            fixed_block_size,
            lazy_block_size.resolved(),
            &result,
        );
        positioning_context.append(child_positioning_context);
        (result, false)
    }

    pub(crate) fn layout(
        &self,
        layout_context: &LayoutContext,
        positioning_context: &mut PositioningContext,
        containing_block_for_children: &ContainingBlock,
        containing_block: &ContainingBlock,
        preferred_aspect_ratio: Option<AspectRatio>,
        lazy_block_size: &LazySize,
    ) -> IndependentFormattingContextLayoutResult {
        self.layout_and_is_cached(
            layout_context,
            positioning_context,
            containing_block_for_children,
            containing_block,
            preferred_aspect_ratio,
            lazy_block_size,
        )
        .0
    }

    pub(crate) fn content_block_size_under_default_constraint(
        &self,
        layout_context: &LayoutContext,
        positioning_context: &mut PositioningContext,
        inline_size: Au,
        containing_block: &ContainingBlock,
        preferred_aspect_ratio: Option<AspectRatio>,
        lazy_block_size: &LazySize,
    ) -> Au {
        if !self.is_orthogonal_to_parent() &&
            let Some(content_block_size) = self
            .base
            .cached_content_block_size_under_default_constraint_if_applicable(inline_size)
        {
            return content_block_size;
        }
        self.layout(
            layout_context,
            positioning_context,
            &ContainingBlock {
                size: ContainingBlockSize::new(
                    inline_size,
                    SizeConstraint::default(), /* block_size */
                ),
                style: self.style(),
            },
            containing_block,
            preferred_aspect_ratio,
            lazy_block_size,
        )
        .content_block_size
    }

    #[inline]
    pub(crate) fn layout_style(&self) -> LayoutStyle<'_> {
        match &self.contents {
            IndependentFormattingContextContents::Replaced(replaced, _) => {
                replaced.layout_style(&self.base)
            },
            IndependentFormattingContextContents::Flow(fc) => fc.layout_style(&self.base),
            IndependentFormattingContextContents::Flex(fc) => fc.layout_style(),
            IndependentFormattingContextContents::Grid(fc) => fc.layout_style(),
            IndependentFormattingContextContents::Table(fc) => fc.layout_style(None),
            IndependentFormattingContextContents::Math(math) => math.layout_style(),
        }
    }

    #[inline]
    pub(crate) fn preferred_aspect_ratio(
        &self,
        padding_border_sums: &LogicalVec2<Au>,
    ) -> Option<AspectRatio> {
        let mut ratio = self.preferred_aspect_ratio_below_parent(padding_border_sums);
        if self.base.is_container_turned.load(Ordering::Relaxed) {
            ratio = ratio.map(AspectRatio::turned);
        }
        ratio
    }

    /// Sanderling: as if the axes of the container were those of the parent.
    fn preferred_aspect_ratio_below_parent(
        &self,
        padding_border_sums: &LogicalVec2<Au>,
    ) -> Option<AspectRatio> {
        match &self.contents {
            IndependentFormattingContextContents::Replaced(replaced, _) => {
                replaced.preferred_aspect_ratio(self.style(), padding_border_sums)
            },
            // `aspect-ratio` doesn't apply to internal table boxes.
            // Note: Widgets ignore `display`, so check whether this actually is a
            // table cell in layout instead of checking the computed `display`.
            IndependentFormattingContextContents::Flow(bfc) if bfc.is_table_cell => None,
            // Aspect ratio on tables is underspecified.
            // https://github.com/w3c/csswg-drafts/issues/11419
            IndependentFormattingContextContents::Table(_) |
            IndependentFormattingContextContents::Math(_) => None,
            IndependentFormattingContextContents::Flow(_) |
            IndependentFormattingContextContents::Flex(_) |
            IndependentFormattingContextContents::Grid(_) => self
                .style()
                .preferred_aspect_ratio_for_non_replaced(padding_border_sums),
        }
    }

    pub(crate) fn attached_to_tree(&self, layout_box: WeakLayoutBox) {
        match &self.contents {
            IndependentFormattingContextContents::Replaced(replaced, widget) => {
                if let Some(objects) = &replaced.foreign_objects {
                    objects.attached_to_tree(layout_box.clone());
                }
                if let Some(widget) = widget {
                    widget.borrow_mut().base.parent_box.replace(layout_box);
                }
            },
            IndependentFormattingContextContents::Flow(contents) => {
                contents.attached_to_tree(layout_box)
            },
            IndependentFormattingContextContents::Flex(contents) => {
                contents.attached_to_tree(layout_box)
            },
            IndependentFormattingContextContents::Grid(contents) => {
                contents.attached_to_tree(layout_box)
            },
            IndependentFormattingContextContents::Table(contents) => {
                contents.attached_to_tree(layout_box)
            },
            IndependentFormattingContextContents::Math(contents) => {
                contents.attached_to_tree(layout_box)
            },
        }
    }

    pub(crate) fn subtree_size(&self) -> usize {
        self.base.subtree_size()
    }

    /// Set whether this [`IndependentFormattingContext`] is selected. Returns `true` if
    /// anything changed.
    pub(crate) fn set_selection(&self, selected: bool) -> bool {
        match &self.contents {
            IndependentFormattingContextContents::Replaced(replaced_contents, ..) => {
                replaced_contents.set_selection(selected)
            },
            _ => false,
        }
    }

    pub(crate) fn inline_formatting_context(&self) -> Option<&InlineFormattingContext> {
        match &self.contents {
            IndependentFormattingContextContents::Flow(block_formatting_context) => {
                block_formatting_context.inline_formatting_context()
            },
            _ => None,
        }
    }

    pub(crate) fn content_alignment_for_block_formatting_context(&self) -> ContentAlignment {
        match &self.contents {
            IndependentFormattingContextContents::Flow(block_formatting_context) => {
                block_formatting_context.content_alignment(&self.base)
            },
            _ => panic!("Not a block formattign context"),
        }
    }
}

impl ComputeInlineContentSizes for IndependentFormattingContextContents {
    fn compute_inline_content_sizes(
        &self,
        layout_context: &LayoutContext,
        constraint_space: &ConstraintSpace,
    ) -> InlineContentSizesResult {
        match self {
            Self::Replaced(inner, _) => {
                inner.compute_inline_content_sizes(layout_context, constraint_space)
            },
            Self::Flow(inner) => {
                inner.compute_inline_content_sizes(layout_context, constraint_space)
            },
            Self::Flex(inner) => {
                inner.compute_inline_content_sizes(layout_context, constraint_space)
            },
            Self::Grid(inner) => {
                inner.compute_inline_content_sizes(layout_context, constraint_space)
            },
            Self::Table(inner) => {
                inner.compute_inline_content_sizes(layout_context, constraint_space)
            },
            Self::Math(inner) => {
                inner.compute_inline_content_sizes(layout_context, constraint_space)
            },
        }
    }
}
