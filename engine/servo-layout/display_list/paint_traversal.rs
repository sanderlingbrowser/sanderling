/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::rc::Rc;
use std::sync::Arc;

use app_units::Au;
use rustc_hash::FxHashMap;
use servo_base::id::ScrollTreeNodeId;

use crate::display_list::{
    ClipId, ContainerTimingRootChain, ContainerTimingRoots, FragmentTextDecoration,
    PaintTimingTracking, StackingContext, StackingContextFragments, StackingContextType,
    resolve_underline_offset,
};
use crate::fragment_tree::{
    BoxFragment, BoxStyleFlags, Fragment, FragmentFlags, IFrameFragment, ImageFragment,
    PositioningFragment, Tag, TextFragment,
};
use crate::geom::{PhysicalPoint, PhysicalRect};

/// Sanderling: items discovered during Pass 1 (block-level decorations) that must be
/// painted in Step 8 (inlines, replaced elements, flex/grid items) without re-walking the
/// entire block subtree.
pub(crate) enum DeferredStep8Item {
    LineBox(Arc<PositioningFragment>),
    FlexOrGridItem(Arc<BoxFragment>),
    ReplacedBox(Arc<BoxFragment>),
    AtomicInline(Arc<BoxFragment>),
}

/// Sanderling: reusable scratch buffers for [`PaintTraversal`], stored across frames in
/// [`crate::display_list::DisplayListScratch`].
#[derive(Default)]
pub(crate) struct PaintTraversalScratch {
    pub(crate) outlines: Vec<(TraversalState, Arc<BoxFragment>)>,
    pub(crate) floats: Vec<Option<(TraversalState, Arc<BoxFragment>)>>,
    pub(crate) step8_items: Vec<Option<(TraversalState, DeferredStep8Item)>>,
}

impl PaintTraversalScratch {
    pub(crate) fn clear(&mut self) {
        self.outlines.clear();
        self.floats.clear();
        self.step8_items.clear();
    }
}

pub(crate) struct PaintTraversal<'a, 's, Handler: PaintTraversalHandler> {
    handler: &'a mut Handler,
    paint_timing_tracking: PaintTimingTracking,
    outlines: &'s mut Vec<(TraversalState, Arc<BoxFragment>)>,
    floats: &'s mut Vec<Option<(TraversalState, Arc<BoxFragment>)>>,
    step8_items: &'s mut Vec<Option<(TraversalState, DeferredStep8Item)>>,
    /// Sanderling: what scrolls and doesn't have its scroll bars yet.
    scrollers: Vec<ScrollerWithoutBars>,
}

/// Sanderling: scroll bars lie on top of all that scrolls below them. Some of it can be painted much
/// later, if it has a position: with the children of the stacking context.
struct ScrollerWithoutBars {
    state: TraversalState,
    fragment: Arc<BoxFragment>,
    /// The last child of the current stacking context that scrolls with it. `None` until that is
    /// known, and `Some(None)` if there is none.
    last_child: Option<Option<usize>>,
}

/// Sanderling: for each node of the scroll tree the last child of a stacking context that is in it.
/// Only made for a stacking context if something scrolls in it.
type LastChildren = Option<FxHashMap<usize, usize>>;

impl<Handler: PaintTraversalHandler> PaintTraversal<'_, '_, Handler> {
    pub(crate) fn traverse(root_stacking_context: &StackingContext, handler: &mut Handler) {
        let mut scratch = PaintTraversalScratch::default();
        Self::traverse_with_scratch(root_stacking_context, handler, &mut scratch);
    }

    pub(crate) fn traverse_with_scratch(
        root_stacking_context: &StackingContext,
        handler: &mut Handler,
        scratch: &mut PaintTraversalScratch,
    ) {
        scratch.clear();
        let paint_timing_tracking = handler.paint_timing_tracking();
        PaintTraversal {
            handler,
            paint_timing_tracking,
            outlines: &mut scratch.outlines,
            floats: &mut scratch.floats,
            step8_items: &mut scratch.step8_items,
            scrollers: Vec::new(),
        }
        .traverse_stacking_context(&TraversalState::default(), root_stacking_context);
        // Ensure no Arc<BoxFragment>/Arc<PositioningFragment>/Rc is retained across frames.
        scratch.clear();
    }
}

impl<'a, 's, Handler: PaintTraversalHandler> PaintTraversal<'a, 's, Handler> {
    /// <https://drafts.csswg.org/css-position-4/#paint-a-stacking-context>
    fn traverse_stacking_context(
        &mut self,
        state: &TraversalState,
        stacking_context: &StackingContext,
    ) {
        let old_outlines_length = self.outlines.len();
        let old_scrollers_length = self.scrollers.len();
        let mut last_children = None;
        if self.handler.skips(stacking_context) {
            return;
        }
        let state = state.push_stacking_context(stacking_context, self.paint_timing_tracking);
        if self.leaves_out_stacking_context(&state, stacking_context) {
            return;
        }
        let stacking_context_state = self.handler.visit_stacking_context(stacking_context);

        // > Step 1: If root is an element, paint a stacking context given root’s principal
        // > box and canvas, then return.
        // > Step 2: Assert: root is a box, and generates a stacking context.
        // > Ensured by the fact that `self` is a stacking context.

        // > Step 3: If root is a root element’s principal box, paint root’s background over
        // > the entire canvas, with the origin of the background positioning area being the
        // > position on canvas that would be used if root’s background was being painted
        // > normally.
        let is_root = matches!(stacking_context.fragment, StackingContextFragments::Root);
        if is_root {
            self.handler.start_of_page();
            self.handler.visit_box_for_root_background(&state);
        }

        // > Step 4: If root is a block-level box, paint a block’s decorations given root
        // > and canvas.
        let root_fragment = stacking_context.fragment();
        if let Some(root_fragment) = root_fragment {
            let root_sf = root_fragment.ensure_style_flags();
            if !root_sf.contains(BoxStyleFlags::IS_INLINE_BOX) {
                self.handle_box_with_flags(&state, root_fragment, root_sf);
            }
            // Sanderling: such a box contains all that is in it.
            if root_fragment
                .base
                .flags
                .contains(FragmentFlags::SKIPS_CONTENTS)
            {
                self.handler
                    .leave_stacking_context(&state, stacking_context_state);
                return;
            }
        }

        // > Step 5: For each of root’s positioned descendants with negative (non-zero) z-index
        // > values, sort those descendants by z-index order (most negative first) then tree
        // > order, and paint a stacking context given each descendant and canvas.
        let first_scroller_in_children = self.scrollers.len();
        let mut painted_children = None;
        let mut children = stacking_context.children.iter().enumerate().peekable();
        while let Some((index, child)) = children.next_if(|(_, child)| child.z_index < 0) {
            self.traverse_stacking_context(&state, child);
            painted_children = Some(index);
            self.visit_finished_scrollers(
                first_scroller_in_children,
                painted_children,
                stacking_context,
                &mut last_children,
            );
        }

        if let Some(root_fragment) = root_fragment {
            self.traverse_stacking_context_inner(&state, root_fragment);
        }
        self.visit_finished_scrollers(
            old_scrollers_length,
            painted_children,
            stacking_context,
            &mut last_children,
        );

        // > Step 9: For each of root’s positioned descendants with z-index: auto or
        // > z-index: 0, in tree order:
        // >   ↪ descendant has z-index: auto
        // >     Paint a stacking container given the descendant and canvas.
        // >   ↪ descendant has z-index: 0
        // >     Paint a stacking context given the descendant and canvas.
        //
        // > Step 10: For each of root’s positioned descendants with positive (non-zero)
        // > z-index values, sort those descendants by z-index order (smallest first) then
        // > tree order, and paint a stacking context given each descendant and canvas.
        for (index, child) in children {
            assert!(child.z_index >= 0);
            // Sanderling: the pictures of a view transition lie above the page and are not part of it.
            if is_root && self.handler.is_overlay(child) {
                self.handler.end_of_page();
            }
            self.traverse_stacking_context(&state, child);
            self.visit_finished_scrollers(
                old_scrollers_length,
                Some(index),
                stacking_context,
                &mut last_children,
            );
        }

        // > Step 11: If the UA uses out-of-band outlines, draw all of root’s outlines
        // > (those that it skipped drawing due to not using in-band outlines during the
        // > current invocation of this algorithm) into canvas.
        if old_outlines_length < self.outlines.len() {
            for (state, outline_fragment) in &self.outlines[old_outlines_length..] {
                self.handler.visit_box_for_outline(state, outline_fragment);
            }
            self.outlines.truncate(old_outlines_length);
        }

        if is_root {
            self.handler.end_of_page();
        }
        self.handler
            .leave_stacking_context(&state, stacking_context_state);
    }

    /// Sanderling: paints the scroll bars of what scrolls once all that scrolls in it is painted.
    /// `first` is the first of [`Self::scrollers`] to look at.
    fn visit_finished_scrollers(
        &mut self,
        first: usize,
        painted_children: Option<usize>,
        stacking_context: &StackingContext,
        last_children: &mut LastChildren,
    ) {
        // The children that are in a stacking container belong to the stacking context around it.
        if self.scrollers.len() == first ||
            stacking_context.context_type == StackingContextType::StackingContainer
        {
            return;
        }
        let last_children = last_children.get_or_insert_with(|| {
            let mut last_children = FxHashMap::default();
            for (index, child) in stacking_context.children.iter().enumerate() {
                let mut node = Some(child.scroll_tree_node_id);
                while let Some(id) = node {
                    // Then this also goes for all around it.
                    if last_children.insert(id.index, index) == Some(index) {
                        break;
                    }
                    node = self.handler.parent_in_scroll_tree(id);
                }
            }
            last_children
        });
        let mut waiting = Vec::new();
        for mut scroller in self.scrollers.split_off(first) {
            let last_child = *scroller.last_child.get_or_insert_with(|| {
                let node = scroller.fragment.generated_scroll_tree_node_id()?;
                last_children.get(&node.index).copied()
            });
            if last_child <= painted_children {
                self.handler
                    .visit_scroll_bars(&scroller.state, &scroller.fragment);
            } else {
                waiting.push(scroller);
            }
        }
        self.scrollers.append(&mut waiting);
    }

    /// Sanderling: Whether nothing of a stacking context matters to the handler.
    fn leaves_out_stacking_context(
        &mut self,
        state: &TraversalState,
        stacking_context: &StackingContext,
    ) -> bool {
        // The children may be anywhere, and so may the shadows and blurs that filters make.
        stacking_context.children.is_empty() &&
            stacking_context.capture.is_none() &&
            stacking_context.reference_frame_info.is_none() &&
            stacking_context.fragment().is_some_and(|fragment| {
                !fragment.base.flags.contains(FragmentFlags::IS_ROOT_ELEMENT) &&
                    fragment.style().get_effects().filter.0.is_empty() &&
                    self.handler.leaves_out(
                        state,
                        || fragment.painted_area_for_parent(),
                        Some(fragment),
                    )
            })
    }

    fn traverse_stacking_context_inner(
        &mut self,
        state: &TraversalState,
        root: &Arc<BoxFragment>,
    ) {
        let old_float_length = self.floats.len();
        let old_step8_length = self.step8_items.len();
        let root_sf = root.ensure_style_flags();
        let is_inline = root_sf.contains(BoxStyleFlags::IS_INLINE_BOX);
        let is_replaced = root.is_replaced();

        let inner_state = if !root.children.is_empty() || is_inline || is_replaced {
            Some(state.push_box_fragment(root, root_sf, self.paint_timing_tracking))
        } else {
            None
        };

        // > Step 6: For each of root’s in-flow, non-positioned, block-level descendants, in
        // > tree order, paint a block’s decorations given the descendant and canvas.
        if !is_replaced && let Some(ref inner_state) = inner_state {
            for child in root.children.iter() {
                self.traverse_block_level_descendants_decorations(
                    inner_state,
                    child,
                    is_inline, /* in_line_box */
                );
            }
        }

        // Collapsed table borders are painted after block-level descendants. This isn't
        // well specified, but is being discussed in <https://github.com/w3c/csswg-drafts/issues/11570>.
        if root_sf.contains(BoxStyleFlags::HAS_COLLAPSED_TABLE_BORDERS) {
            self.handler
                .visit_box_for_collapsed_table_borders(state, root);
        }

        // > Step 7: For each of root’s non-positioned floating descendants, in tree order,
        // > paint a stacking container given the descendant and canvas.
        let floats_end = self.floats.len();
        if old_float_length < floats_end {
            for i in old_float_length..floats_end {
                let (float_state, float_fragment) = self.floats[i]
                    .take()
                    .expect("Deferred float item should only be taken once");
                self.handle_box(&float_state, &float_fragment);
                self.traverse_stacking_context_inner(&float_state, &float_fragment);
            }
            self.floats.truncate(old_float_length);
        }

        // Step 8:
        if is_inline {
            // >  ↪ If root is an inline-level box
            // >     For each line box root is in, paint a box in a line box given root, the
            // >     line box, and canvas.

            // TODO(mrobinson): This is not actually the real line box, but the content rectangle
            // of the inline box. The real line box is hard to access when an inline box starts
            // a stacking container, so we fall back gracefully to this (perhaps smaller) rectangle.
            // To fix this, we'd need to put the containing line box rectangle on the `StackingContext`
            // data structure or onto the `TextFragment` itself somehow.
            let inner_state = inner_state.expect("Computed above when is_inline");
            let line_box_rect = PhysicalRect::new(inner_state.origin, root.content_rect().size);
            self.traverse_box_in_a_line_box(
                state,
                root,
                line_box_rect,
                true, /* at_stacking_context_root */
            );
            self.step8_items.truncate(old_step8_length);
        } else if is_replaced {
            let inner_state = inner_state.expect("Computed above when is_replaced");
            self.traverse_replaced_content(&inner_state, root);
            self.step8_items.truncate(old_step8_length);
        } else {
            // >  ↪ Otherwise
            // >    First for root, then for all its in-flow, non-positioned, block-level
            // >    descendant boxes, in tree order:
            // >    1. If the box is a replaced element, paint the replaced content into canvas,
            // >       atomically.
            // >    2. Otherwise, for each line box of the box, paint a box in a line box given the
            // >       box, the line box, and canvas.
            // >    3. If the UA uses in-band outlines, paint the outlines of the box into canvas.
            //
            // Sanderling: drain items collected during Pass 1 directly instead of re-traversing
            // the entire block subtree.
            let step8_end = self.step8_items.len();
            if old_step8_length < step8_end {
                for i in old_step8_length..step8_end {
                    let (item_state, item) = self.step8_items[i]
                        .take()
                        .expect("Deferred step 8 item should only be taken once");
                    match item {
                        DeferredStep8Item::LineBox(positioning_fragment) => {
                            let line_box_rect = PhysicalRect::new(
                                item_state.origin,
                                positioning_fragment.base.rect().size,
                            );
                            for child in &positioning_fragment.children {
                                self.traverse_fragment_in_a_line_box(
                                    &item_state,
                                    child,
                                    line_box_rect,
                                );
                            }
                        },
                        DeferredStep8Item::FlexOrGridItem(box_fragment) => {
                            if box_fragment.is_replaced() {
                                let sf = box_fragment.ensure_style_flags();
                                self.handle_box_with_flags(&item_state, &box_fragment, sf);
                                let inner_state = item_state.push_box_fragment(
                                    &box_fragment,
                                    sf,
                                    self.paint_timing_tracking,
                                );
                                self.traverse_replaced_content(&inner_state, &box_fragment);
                            } else {
                                self.traverse_stacking_container(
                                    &item_state,
                                    &box_fragment,
                                    true, /* is_block_level */
                                );
                            }
                        },
                        DeferredStep8Item::ReplacedBox(box_fragment) => {
                            self.traverse_replaced_content(&item_state, &box_fragment);
                        },
                        DeferredStep8Item::AtomicInline(box_fragment) => {
                            self.traverse_line_boxes_and_replaced_for_box(
                                &item_state,
                                &box_fragment,
                                false, /* at_root_of_stacking_context */
                            );
                        },
                    }
                }
                self.step8_items.truncate(old_step8_length);
            }
        }
    }

    /// An implementation of
    /// <https://drafts.csswg.org/css-position-4/#paint-a-stacking-context> that only
    /// implements the parts relevant to stacking containers. This is an optimization to
    /// avoid work when descending into positioned container and stacking context
    /// contents.
    fn traverse_stacking_container(
        &mut self,
        state: &TraversalState,
        root: &Arc<BoxFragment>,
        is_block_level: bool,
    ) {
        let old_outlines_length = self.outlines.len();

        // > Step 4: If root is a block-level box, paint a block’s decorations given root
        // > and canvas.
        if is_block_level {
            self.handle_box(state, root);
        }

        // This is steps 6 through 8.
        self.traverse_stacking_context_inner(state, root);

        // > Step 11: If the UA uses out-of-band outlines, draw all of root’s outlines
        // > (those that it skipped drawing due to not using in-band outlines during the
        // > current invocation of this algorithm) into canvas.
        if old_outlines_length < self.outlines.len() {
            for (state, outline_fragment) in &self.outlines[old_outlines_length..] {
                self.handler.visit_box_for_outline(state, outline_fragment);
            }
            self.outlines.truncate(old_outlines_length);
        }
    }

    fn traverse_block_level_descendants_decorations(
        &mut self,
        state: &TraversalState,
        fragment: &Fragment,
        in_line_box: bool,
    ) {
        match fragment {
            Fragment::LayoutRoot(layout_root_fragment) => {
                self.traverse_block_level_descendants_decorations(
                    state,
                    &layout_root_fragment.inner(),
                    in_line_box,
                );
            },
            Fragment::Box(box_fragment) => {
                // The stacking context tree traversal doesn't descend into collapsed block-level
                // fragments, so it is important not to do this here either.
                if box_fragment
                    .base
                    .flags
                    .contains(FragmentFlags::IS_COLLAPSED)
                {
                    return;
                }

                let sf = box_fragment.ensure_style_flags();

                // If this box establishes a stacking context or stacking container, do not paint
                // it during this phase. Instead it is painted when the stacking context or container
                // is processed.
                if sf.intersects(
                    BoxStyleFlags::ESTABLISHES_SC | BoxStyleFlags::IS_STACKING_CONTAINER,
                ) {
                    return;
                }

                if self
                    .handler
                    .leaves_out(state, || box_fragment.painted_area_for_parent(), None)
                {
                    return;
                }

                // We will process flex/grid items and inline atomics during Step 8.
                if box_fragment.is_flex_or_grid_item() {
                    if !in_line_box {
                        self.step8_items.push(Some((
                            state.clone(),
                            DeferredStep8Item::FlexOrGridItem(box_fragment.clone()),
                        )));
                    }
                    return;
                }
                if sf.contains(BoxStyleFlags::IS_ATOMIC_INLINE) {
                    if !in_line_box {
                        self.step8_items.push(Some((
                            state.clone(),
                            DeferredStep8Item::AtomicInline(box_fragment.clone()),
                        )));
                    }
                    return;
                }

                // Don't paint any inline boxes, but do descend into them, in case they contain floats.
                if !sf.contains(BoxStyleFlags::IS_INLINE_BOX) {
                    self.handle_box_with_flags(state, box_fragment, sf);
                }

                if box_fragment.is_replaced() {
                    if !in_line_box {
                        let inner_state =
                            state.push_box_fragment(box_fragment, sf, self.paint_timing_tracking);
                        self.step8_items.push(Some((
                            inner_state,
                            DeferredStep8Item::ReplacedBox(box_fragment.clone()),
                        )));
                    }
                    return;
                }

                if !box_fragment.children.is_empty() {
                    let state_for_children =
                        state.push_box_fragment(box_fragment, sf, self.paint_timing_tracking);
                    for child in box_fragment.children.iter() {
                        self.traverse_block_level_descendants_decorations(
                            &state_for_children,
                            child,
                            in_line_box,
                        );
                    }
                }

                // Collapsed table borders are painted after block-level descendants. This isn't
                // well specified, but is being discussed in <https://github.com/w3c/csswg-drafts/issues/11570>.
                if sf.contains(BoxStyleFlags::HAS_COLLAPSED_TABLE_BORDERS) {
                    self.handler
                        .visit_box_for_collapsed_table_borders(state, box_fragment);
                }
            },
            Fragment::Float(float_box_fragment) => {
                if !float_box_fragment.ensure_style_flags().intersects(
                    BoxStyleFlags::ESTABLISHES_SC | BoxStyleFlags::IS_STACKING_CONTAINER,
                ) {
                    self.floats.push(Some((
                        state.without_text_decorations(),
                        float_box_fragment.clone(),
                    )));
                }
            },
            Fragment::Positioning(positioning_fragment) => {
                if self.handler.leaves_out(
                    state,
                    || positioning_fragment.painted_area_for_parent(),
                    None,
                ) {
                    return;
                }

                self.handler.visit_positioning(state, positioning_fragment);

                if positioning_fragment.children.is_empty() {
                    return;
                }

                if positioning_fragment.is_line_box() {
                    let line_state = state.push_positioning_fragment(
                        positioning_fragment,
                        self.paint_timing_tracking,
                    );
                    // Sanderling: only recurse into line box children during Pass 1 when a
                    // non-text child is present (could contain floats or block-in-inline splits).
                    if positioning_fragment
                        .children
                        .iter()
                        .any(|child| !matches!(child, Fragment::Text(..)))
                    {
                        for child in positioning_fragment.children.iter() {
                            self.traverse_block_level_descendants_decorations(
                                &line_state,
                                child,
                                true, /* in_line_box */
                            );
                        }
                    }
                    if !in_line_box {
                        self.step8_items.push(Some((
                            line_state,
                            DeferredStep8Item::LineBox(positioning_fragment.clone()),
                        )));
                    }
                } else {
                    let child_state = state.push_positioning_fragment(
                        positioning_fragment,
                        self.paint_timing_tracking,
                    );
                    for child in positioning_fragment.children.iter() {
                        self.traverse_block_level_descendants_decorations(
                            &child_state,
                            child,
                            in_line_box,
                        );
                    }
                }
            },
            Fragment::AbsoluteOrFixedPositionedPlaceholder(..) |
            Fragment::Text(..) |
            Fragment::Image(..) |
            Fragment::IFrame(..) => {},
        }
    }

    fn traverse_line_boxes_and_replaced_for_box(
        &mut self,
        state: &TraversalState,
        fragment: &Arc<BoxFragment>,
        at_root_of_stacking_context: bool,
    ) {
        let sf = fragment.ensure_style_flags();
        let is_flex_or_grid = fragment.is_flex_or_grid_item();
        if fragment.is_replaced() {
            if is_flex_or_grid {
                self.handle_box_with_flags(state, fragment, sf);
            }

            let inner_state = state.push_box_fragment(fragment, sf, self.paint_timing_tracking);
            self.traverse_replaced_content(&inner_state, fragment);
            return;
        }

        if !at_root_of_stacking_context && is_flex_or_grid {
            self.traverse_stacking_container(state, fragment, true /* is_block_level */);
            return;
        }

        if fragment.children.is_empty() {
            return;
        }

        let inner_state = state.push_box_fragment(fragment, sf, self.paint_timing_tracking);
        for child in fragment.children.iter() {
            self.traverse_line_boxes_and_replaced(
                &inner_state,
                child,
                false, /* at_root_of_stacking_context */
            );
        }
    }

    fn traverse_line_boxes_and_replaced(
        &mut self,
        state: &TraversalState,
        fragment: &Fragment,
        at_root_of_stacking_context: bool,
    ) {
        match fragment {
            Fragment::LayoutRoot(layout_root_fragment) => self.traverse_line_boxes_and_replaced(
                state,
                &layout_root_fragment.inner(),
                at_root_of_stacking_context,
            ),
            Fragment::Box(box_fragment) => {
                // The stacking context tree traversal doesn't descend into collapsed block-level
                // fragments, so it is important not to do this here either.
                if box_fragment
                    .base
                    .flags
                    .contains(FragmentFlags::IS_COLLAPSED)
                {
                    return;
                }

                // If this box establishes a stacking context or stacking container, do not paint
                // it during this phase. Instead it is painted when the stacking context or container
                // is processed.
                if box_fragment.ensure_style_flags().intersects(
                    BoxStyleFlags::ESTABLISHES_SC | BoxStyleFlags::IS_STACKING_CONTAINER,
                ) {
                    return;
                }
                if self
                    .handler
                    .leaves_out(state, || box_fragment.painted_area_for_parent(), None)
                {
                    return;
                }
                self.traverse_line_boxes_and_replaced_for_box(
                    state,
                    box_fragment,
                    at_root_of_stacking_context,
                );
            },
            Fragment::Positioning(positioning_fragment)
                if self.handler.leaves_out(
                    state,
                    || positioning_fragment.painted_area_for_parent(),
                    None,
                ) => {},
            Fragment::Positioning(positioning_fragment) if positioning_fragment.is_line_box() => {
                if positioning_fragment.children.is_empty() {
                    return;
                }
                let state = state
                    .push_positioning_fragment(positioning_fragment, self.paint_timing_tracking);
                let line_box_rect =
                    PhysicalRect::new(state.origin, positioning_fragment.base.rect().size);
                for child in &positioning_fragment.children {
                    self.traverse_fragment_in_a_line_box(&state, child, line_box_rect);
                }
            },
            Fragment::Positioning(positioning_fragment) => {
                if !positioning_fragment.children.is_empty() {
                    let state = state.push_positioning_fragment(
                        positioning_fragment,
                        self.paint_timing_tracking,
                    );
                    for child in &positioning_fragment.children {
                        self.traverse_line_boxes_and_replaced(
                            &state, child, false, /* at at_root_of_stacking_context */
                        );
                    }
                }
            },
            Fragment::AbsoluteOrFixedPositionedPlaceholder(_) |
            Fragment::Float(..) |
            Fragment::IFrame(_) |
            Fragment::Image(_) |
            Fragment::Text(..) => {},
        }
    }

    fn traverse_fragment_in_a_line_box(
        &mut self,
        state: &TraversalState,
        fragment: &Fragment,
        line_box_rect: PhysicalRect<Au>,
    ) {
        match fragment {
            Fragment::LayoutRoot(layout_root_fragment) => self.traverse_fragment_in_a_line_box(
                state,
                &layout_root_fragment.inner(),
                line_box_rect,
            ),
            Fragment::Box(box_fragment) => self.traverse_box_in_a_line_box(
                state,
                box_fragment,
                line_box_rect,
                false, /* at_stacking_context_root */
            ),
            Fragment::Text(text_fragment) => {
                self.handler.visit_text(state, line_box_rect, text_fragment);
            },
            Fragment::AbsoluteOrFixedPositionedPlaceholder(..) | Fragment::Float(..) => {},
            // Sanderling: see `line_before_shortening`.
            Fragment::Positioning(..) => {},
            Fragment::Image(..) | Fragment::IFrame(..) => {
                unreachable!("Unexpected replaced content direct descendant of inline.")
            },
        }
    }

    /// <https://www.w3.org/TR/css-position-4/#paint-a-box-in-a-line-box>
    fn traverse_box_in_a_line_box(
        &mut self,
        state: &TraversalState,
        box_fragment: &Arc<BoxFragment>,
        line_box_rect: PhysicalRect<Au>,
        at_stacking_context_root: bool,
    ) {
        let sf = box_fragment.ensure_style_flags();
        // If this box establishes a stacking context or stacking container, do not paint
        // it during this phase. Instead it is painted when the stacking context or container
        // is processed.
        if !at_stacking_context_root &&
            sf.intersects(BoxStyleFlags::ESTABLISHES_SC | BoxStyleFlags::IS_STACKING_CONTAINER)
        {
            return;
        }

        // Block-in-inline split, return to block mode.
        let is_atomic_inline_level = sf.contains(BoxStyleFlags::IS_ATOMIC_INLINE);
        if !is_atomic_inline_level && !sf.contains(BoxStyleFlags::IS_INLINE_BOX) {
            self.traverse_line_boxes_and_replaced_for_box(
                state,
                box_fragment,
                at_stacking_context_root,
            );
            return;
        }

        // > Step 1: Paint the backgrounds of root’s fragments that are in line box into canvas.
        // > Step 2: Paint the borders of root’s fragments that are in line box into canvas.
        self.handle_box_with_flags(state, box_fragment, sf);

        // > Step 3:
        //
        // Note: The following steps are in a different order than the specification
        // due to the way we classify fragments.
        //
        // > ↪ If root is an inline-level replaced element
        // >   Paint the replaced content into canvas, atomically.
        if box_fragment.is_replaced() {
            let state = state.push_box_fragment(box_fragment, sf, self.paint_timing_tracking);
            self.traverse_replaced_content(&state, box_fragment);

        // > ↪ If root is an inline-level block or table wrapper box
        // >   Paint a stacking container given root and canvas.
        } else if is_atomic_inline_level || box_fragment.is_flex_or_grid_item() {
            self.traverse_stacking_container(state, box_fragment, false /* is_block_level */);

        // > ↪ If root is an inline box
        // Note: This is handled via recursion into `paint_a_fragment_in_a_line_box`.
        } else if !box_fragment.children.is_empty() {
            let state = state.push_box_fragment(box_fragment, sf, self.paint_timing_tracking);
            for child in &box_fragment.children {
                self.traverse_fragment_in_a_line_box(&state, child, line_box_rect);
            }
        }
    }

    fn traverse_replaced_content(
        &mut self,
        state: &TraversalState,
        box_fragment: &Arc<BoxFragment>,
    ) {
        for child in &box_fragment.children {
            match child {
                Fragment::LayoutRoot(layout_root_fragment) => {
                    // Sanderling: match `Fragment::Box` by skipping stacking contexts/containers
                    // (which are painted by their own stacking context entry).
                    let box_fragment = layout_root_fragment.inner_box_fragment();
                    if !box_fragment.ensure_style_flags().intersects(
                        BoxStyleFlags::ESTABLISHES_SC | BoxStyleFlags::IS_STACKING_CONTAINER,
                    ) {
                        self.traverse_stacking_container(
                            &state.without_text_decorations(),
                            &box_fragment,
                            true, /* is_block_level */
                        );
                    }
                },
                Fragment::Image(image_fragment) => {
                    let containing_block =
                        PhysicalRect::new(state.origin, box_fragment.content_rect().size);
                    self.handler
                        .visit_image(state, containing_block, image_fragment);
                },
                Fragment::IFrame(iframe_fragment) => {
                    self.handler.visit_iframe(state, iframe_fragment);
                },
                // Sanderling: the HTML in a drawing has a transform, and so a stacking context,
                // which is painted by itself.
                Fragment::Box(box_fragment)
                    if box_fragment.ensure_style_flags().intersects(
                        BoxStyleFlags::ESTABLISHES_SC | BoxStyleFlags::IS_STACKING_CONTAINER,
                    ) => {},
                Fragment::Box(box_fragment) => {
                    self.traverse_stacking_container(
                        &state.without_text_decorations(),
                        box_fragment,
                        true, /* is_block_level */
                    );
                },
                _ => {},
            }
        }
    }

    #[inline]
    fn handle_box(&mut self, state: &TraversalState, fragment: &Arc<BoxFragment>) {
        self.handle_box_with_flags(state, fragment, fragment.ensure_style_flags());
    }

    #[inline]
    fn handle_box_with_flags(
        &mut self,
        state: &TraversalState,
        fragment: &Arc<BoxFragment>,
        sf: BoxStyleFlags,
    ) {
        if sf.contains(BoxStyleFlags::HAS_OUTLINE) {
            self.outlines.push((state.clone(), fragment.clone()));
        }
        self.handler.visit_box(state, fragment);
        if sf.contains(BoxStyleFlags::HAS_NON_VIS_OVERFLOW) &&
            self.handler.has_scroll_bars(fragment)
        {
            self.scrollers.push(ScrollerWithoutBars {
                state: state.clone(),
                fragment: fragment.clone(),
                last_child: None,
            });
        }
    }
}

pub(crate) trait PaintTraversalHandler {
    type StackingContextState;

    /// Sanderling: which paint-timing fields need to be tracked during this traversal.
    /// Defaults to empty (e.g. `HitTest` skips all paint-timing bookkeeping).
    fn paint_timing_tracking(&self) -> PaintTimingTracking {
        PaintTimingTracking::empty()
    }

    fn visit_stacking_context(
        &mut self,
        stacking_context: &StackingContext,
    ) -> Self::StackingContextState;
    fn leave_stacking_context(
        &mut self,
        state: &TraversalState,
        stacking_context_state: Self::StackingContextState,
    );

    /// Sanderling: Whether nothing that is painted within `area` with this state matters.
    /// `stacking_context` is the box that established it, if this is asked for a whole one.
    /// The area is only worked out if it is needed: that takes time after each new layout.
    fn leaves_out(
        &mut self,
        state: &TraversalState,
        area: impl FnOnce() -> PhysicalRect<Au>,
        stacking_context: Option<&BoxFragment>,
    ) -> bool;

    /// Sanderling: whether to go on without this stacking context.
    fn skips(&self, _stacking_context: &StackingContext) -> bool {
        false
    }
    /// Sanderling: whether this is the element of `::view-transition`, which lies above the page and
    /// is not part of the picture of it.
    fn is_overlay(&self, _stacking_context: &StackingContext) -> bool {
        false
    }
    /// Sanderling: called before the background of the page.
    fn start_of_page(&mut self) {}
    /// Sanderling: called after all that belongs to the page, once more at the very end.
    fn end_of_page(&mut self) {}

    fn visit_box(&mut self, state: &TraversalState, fragment: &Arc<BoxFragment>);

    /// Sanderling: whether to call [`Self::visit_scroll_bars`] for a box.
    fn has_scroll_bars(&self, _fragment: &BoxFragment) -> bool {
        false
    }
    /// Sanderling: this comes after all that scrolls in the box.
    fn visit_scroll_bars(&mut self, _state: &TraversalState, _fragment: &Arc<BoxFragment>) {}
    /// Sanderling: the parent of a node of the scroll tree, if the handler has bars to paint.
    fn parent_in_scroll_tree(&self, _node: ScrollTreeNodeId) -> Option<ScrollTreeNodeId> {
        None
    }

    fn visit_iframe(&mut self, _state: &TraversalState, _fragment: &Arc<IFrameFragment>) {}
    fn visit_image(
        &mut self,
        _state: &TraversalState,
        _containing_block: PhysicalRect<Au>,
        _fragment: &Arc<ImageFragment>,
    ) {
    }
    fn visit_text(
        &mut self,
        state: &TraversalState,
        line_box_rect: PhysicalRect<Au>,
        fragment: &Arc<TextFragment>,
    );
    fn visit_positioning(&mut self, _state: &TraversalState, _fragment: &Arc<PositioningFragment>) {
    }

    fn visit_box_for_root_background(&mut self, _state: &TraversalState) {}
    fn visit_box_for_outline(&mut self, _state: &TraversalState, _fragment: &Arc<BoxFragment>) {}
    fn visit_box_for_collapsed_table_borders(
        &mut self,
        _state: &TraversalState,
        _fragment: &Arc<BoxFragment>,
    ) {
    }
}

#[derive(Clone, Debug)]
pub(crate) struct TraversalState {
    pub spatial_id: ScrollTreeNodeId,
    pub clip_id: ClipId,
    pub origin: PhysicalPoint<Au>,
    pub text_decorations: Option<Rc<Vec<FragmentTextDecoration>>>,
    /// The product of the used opacity of the fragments visited.
    pub accumulated_opacity: f32,
    /// <https://www.w3.org/TR/paint-timing/#sec-modifications-dom>:
    ///
    /// The tag of the nearest ancestor box that determines the containing block of
    /// text, used to group text fragments for LCP.
    pub containing_element_tag: Option<Tag>,
    /// The Container Timing roots enclosing this point in the traversal, nearest first.
    /// Note that this does not include the box currently being visited, see
    /// [`Self::container_timing_roots_including`].
    pub container_timing_roots: ContainerTimingRoots,
}

impl Default for TraversalState {
    fn default() -> Self {
        Self {
            spatial_id: Default::default(),
            clip_id: Default::default(),
            origin: Default::default(),
            text_decorations: None,
            accumulated_opacity: 1.0,
            containing_element_tag: Default::default(),
            container_timing_roots: Default::default(),
        }
    }
}

impl TraversalState {
    pub(crate) fn push_box_fragment(
        &self,
        box_fragment: &BoxFragment,
        sf: BoxStyleFlags,
        tracking: PaintTimingTracking,
    ) -> Self {
        // Text decorations are not propagated to atomic inline-level descendants.
        // From https://drafts.csswg.org/css2/#lining-striking-props:
        //
        // > Note that text decorations are not propagated to floating and absolutely
        // > positioned descendants, nor to the contents of atomic inline-level descendants
        // > such as inline blocks and inline tables.
        //
        // Also do not propagate text decorations to floats or replaced content.
        let inherited_text_decorations = if sf.contains(BoxStyleFlags::IS_ATOMIC_INLINE) ||
            box_fragment.base.flags.intersects(
                FragmentFlags::IS_OUTSIDE_LIST_ITEM_MARKER | FragmentFlags::IS_REPLACED,
            )
        {
            None
        } else {
            self.text_decorations.clone()
        };

        let text_decorations = if !sf.contains(BoxStyleFlags::HAS_TEXT_DECORATION) {
            inherited_text_decorations
        } else {
            let style = box_fragment.style();
            let line = *style.get_text_decoration_line();
            let mut new_vector = inherited_text_decorations
                .as_deref()
                .cloned()
                .unwrap_or_default();
            new_vector.push(FragmentTextDecoration {
                line,
                color: style.painted_color(|style| style.get_text_decoration_color()),
                style: style.slow_clone_text_decoration_style(),
                thickness: style.slow_clone_text_decoration_thickness(),
                underline_offset: resolve_underline_offset(&style),
            });
            Some(Rc::new(new_vector))
        };

        let accumulated_opacity = if tracking.contains(PaintTimingTracking::TRACK_OPACITY) &&
            sf.contains(BoxStyleFlags::HAS_OPACITY_LT_1)
        {
            self.accumulated_opacity * box_fragment.style().slow_clone_opacity()
        } else {
            self.accumulated_opacity
        };

        let container_timing_roots =
            if tracking.contains(PaintTimingTracking::TRACK_CONTAINER_TIMING) {
                self.container_timing_roots_including(box_fragment)
            } else {
                None
            };

        // From <https://www.w3.org/TR/paint-timing/#sec-modifications-dom>:
        // > Let element be the Element which determines the containing block of text.
        // > Append text to element’s set of owned text nodes.
        //
        // In the following cases this box establishes its own containing block,
        // so use its tag:
        // - Non-inline box
        // - Style establishes a containing block
        let containing_element_tag =
            if tracking.contains(PaintTimingTracking::TRACK_CONTAINING_TAG) {
                if !sf.contains(BoxStyleFlags::IS_INLINE_BOX) ||
                    sf.contains(BoxStyleFlags::CB_FOR_ABS)
                {
                    box_fragment.base.tag.or(self.containing_element_tag)
                } else {
                    self.containing_element_tag
                }
            } else {
                None
            };

        Self {
            origin: self.origin + box_fragment.content_rect().origin.to_vector(),
            spatial_id: box_fragment
                .generated_scroll_tree_node_id()
                .unwrap_or(self.spatial_id),
            clip_id: box_fragment.generated_clip_id().unwrap_or(self.clip_id),
            text_decorations,
            accumulated_opacity,
            container_timing_roots,
            containing_element_tag,
        }
    }

    /// The Container Timing roots that apply to the given box fragment, which is visited
    /// with this state, including the fragment itself if it is a root.
    pub(crate) fn container_timing_roots_including(
        &self,
        box_fragment: &BoxFragment,
    ) -> ContainerTimingRoots {
        ContainerTimingRootChain::for_contents_of(&self.container_timing_roots, &box_fragment.base)
    }

    pub(crate) fn without_text_decorations(&self) -> Self {
        Self {
            text_decorations: None,
            container_timing_roots: self.container_timing_roots.clone(),
            ..*self
        }
    }

    pub(crate) fn push_positioning_fragment(
        &self,
        positioning_fragment: &PositioningFragment,
        tracking: PaintTimingTracking,
    ) -> Self {
        let accumulated_opacity = if tracking.contains(PaintTimingTracking::TRACK_OPACITY) {
            self.accumulated_opacity * positioning_fragment.style.borrow().slow_clone_opacity()
        } else {
            self.accumulated_opacity
        };
        Self {
            origin: self.origin + positioning_fragment.base.rect().origin.to_vector(),
            spatial_id: self.spatial_id,
            clip_id: self.clip_id,
            text_decorations: self.text_decorations.clone(),
            accumulated_opacity,
            containing_element_tag: self.containing_element_tag,
            container_timing_roots: self.container_timing_roots.clone(),
        }
    }

    pub(crate) fn push_stacking_context(
        &self,
        stacking_context: &StackingContext,
        tracking: PaintTimingTracking,
    ) -> Self {
        let accumulated_opacity = if tracking.contains(PaintTimingTracking::TRACK_OPACITY) {
            stacking_context
                .fragment()
                .map_or(self.accumulated_opacity, |fragment| {
                    if fragment
                        .ensure_style_flags()
                        .contains(BoxStyleFlags::HAS_OPACITY_LT_1)
                    {
                        self.accumulated_opacity * fragment.style().slow_clone_opacity()
                    } else {
                        self.accumulated_opacity
                    }
                })
        } else {
            self.accumulated_opacity
        };
        let container_timing_roots =
            if tracking.contains(PaintTimingTracking::TRACK_CONTAINER_TIMING) {
                stacking_context.container_timing_roots.clone()
            } else {
                None
            };
        Self {
            origin: stacking_context.containing_block_origin,
            spatial_id: stacking_context.scroll_tree_node_id,
            clip_id: stacking_context.clip_id,
            text_decorations: stacking_context.text_decorations.clone(),
            accumulated_opacity,
            containing_element_tag: self.containing_element_tag,
            container_timing_roots,
        }
    }
}
