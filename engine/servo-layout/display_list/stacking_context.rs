/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use app_units::Au;
use embedder_traits::ViewportDetails;
use euclid::{Point2D, Rect, SideOffsets2D, Size2D, Vector2D};
use layout_api::{ClipPaths, SvgFilters, TransitionCapture, TransitionCaptures};
use malloc_size_of_derive::MallocSizeOf;
use rustc_hash::FxHashSet;
use paint_api::display_list::{
    AxesScrollSensitivity, PaintDisplayListInfo, ReferenceFrameNodeInfo, ScrollType,
    ScrollableNodeInfo, SpatialTreeNodeInfo, StickyNodeInfo, TouchAction,
};
use servo_base::id::ScrollTreeNodeId;
use servo_base::print_tree::PrintTree;
use servo_config::opts::{DiagnosticsLogging, DiagnosticsLoggingOption};
use servo_config::pref;
use servo_geometry::MaxRect;
use style::Zero;
use style::color::AbsoluteColor;
use style::computed_values::overflow_x::T as ComputedOverflow;
use style::computed_values::position::T as ComputedPosition;
use style::computed_values::text_decoration_style::T as TextDecorationStyle;
use style::computed_values::text_decoration_thickness::T as TextDecorationThickness;
use style::dom::OpaqueNode;
use style::properties::ComputedValues;
use style::selector_parser::PseudoElement;
use style::values::computed::angle::Angle;
use style::values::computed::motion::OffsetPath;
use style::values::computed::{ClipRectOrAuto, Length, TextDecorationLine, TransformBox};
use style::values::generics::box_::{OverflowClipMarginBox, Perspective};
use style::values::generics::transform::{
    self, GenericRotate, GenericScale, GenericTranslate, get_normalized_vector_and_angle,
};
use style::values::specified::OverscrollBehavior;
use style::values::specified::box_::DisplayInside;
use style_traits::CSSPixel;
use webrender_api::units::{LayoutPoint, LayoutRect, LayoutTransform, LayoutVector2D};
use webrender_api::{self as wr, BorderRadius};
use wr::StickyOffsetBounds;
use wr::units::{LayoutPixel, LayoutSize};

use super::ClipId;
use super::clip::StackingContextTreeClipStore;
use super::masks::MaskedBox;
use super::svg_filters;
use crate::display_list::conversions::ToWebRender;
use crate::display_list::{
    BuilderForBoxFragment, ContainerTimingRootChain, ContainerTimingRoots, offset_radii,
};
use crate::fragment_tree::{
    BoxFragment, BoxFragmentWithStyle, BoxStyleFlags, ContainingBlockManager,
    CumulativeContentRectCalculation, Fragment, FragmentFlags, FragmentTree, PositioningFragment,
};
use crate::geom::{
    AuOrAuto, LengthPercentageOrAuto, PhysicalPoint, PhysicalRect, PhysicalSides, PhysicalSize,
    PhysicalVec,
};
use crate::motion::{self, PathBoxes};
use crate::scroll_anchoring::Scroller;
use crate::style_ext::{ComputedValuesExt, TransformExt};

#[derive(Clone)]
pub(crate) struct ContainingBlock<'a> {
    /// The SpatialId of the spatial node that contains the children
    /// of this containing block.
    scroll_node_id: ScrollTreeNodeId,

    /// The size of the parent scroll frame of this containing block, used for resolving
    /// sticky margins. If this is None, then this is a direct descendant of a reference
    /// frame and sticky positioning isn't taken into account.
    scroll_frame_size: Option<LayoutSize>,

    /// The [`ClipId`] to use for the children of this containing block.
    clip_id: ClipId,

    /// The physical rect of this containing block.
    rect: PhysicalRect<Au>,

    /// Normally containing block offsets and display list items are positioned relative
    /// to their parent reference frame, but cumulative containing block boundaries on
    /// fragments need to disregard reference frames entirely. This value tracks the
    /// accumulated offset from the origin of the parent reference frame of this
    /// containing block.
    accumulated_reference_frame_offset: PhysicalVec<Au>,

    /// Whether current containing block established a scroll frame.
    established_scroll_frame: bool,

    /// Sanderling: the box whose edges `offset-path` goes along, and where it is. Few boxes ask for
    /// the edges, so they are only worked out then.
    path_box: Option<(&'a Arc<BoxFragment>, PhysicalVec<Au>)>,

    /// Sanderling: the area that sticky boxes stay in. For inline boxes, that is the content area of
    /// the block around the lines, and for the parts of a table the whole table.
    sticky_rect: PhysicalRect<Au>,

    /// Sanderling: whether its contents start at the left and at the top.
    starts_at: (bool, bool),
}

impl ContainingBlock<'_> {
    pub(crate) fn new(
        rect: PhysicalRect<Au>,
        scroll_node_id: ScrollTreeNodeId,
        scroll_frame_size: Option<LayoutSize>,
        clip_id: ClipId,
        accumulated_reference_frame_offset: PhysicalVec<Au>,
        established_scroll_frame: bool,
    ) -> Self {
        ContainingBlock {
            path_box: None,
            scroll_node_id,
            scroll_frame_size,
            clip_id,
            rect,
            accumulated_reference_frame_offset,
            established_scroll_frame,
            sticky_rect: rect,
            starts_at: (true, true),
        }
    }

    pub(crate) fn new_replacing_rect(&self, rect: &PhysicalRect<Au>) -> Self {
        ContainingBlock {
            rect: *rect,
            ..*self
        }
    }

    fn without_clip(&self) -> Self {
        ContainingBlock {
            clip_id: ClipId::INVALID,
            ..*self
        }
    }

    fn path_boxes(&self) -> PathBoxes {
        let Some((fragment, origin)) = self.path_box else {
            let edges = self.rect.to_webrender();
            return PathBoxes {
                border: edges,
                padding: edges,
                content: edges,
                radii: BorderRadius::zero(),
            };
        };
        let border = fragment.border_rect().translate(origin).to_webrender();
        PathBoxes {
            border,
            padding: fragment.padding_rect().translate(origin).to_webrender(),
            content: fragment.content_rect().translate(origin).to_webrender(),
            radii: if border.is_empty() {
                BorderRadius::zero()
            } else {
                fragment.with_style().border_radius()
            },
        }
    }
}

pub(crate) type ContainingBlockInfo<'a> = ContainingBlockManager<'a, ContainingBlock<'a>>;

/// Information that is passed down during stacking context tree construction
/// that does not apply per-containing block, but per-box.
#[derive(Clone, Default)]
pub(crate) struct StackingContextParentInfo {
    /// The inherited [`FragmentTextDecoration`]s passed down by the parent.
    /// Sanderling: `None` represents no decorations, avoiding `Rc` allocs & refcount traffic.
    text_decorations: Option<Rc<Vec<FragmentTextDecoration>>>,
    /// Whether or not the parent participates in a 3D rendering context. This is used
    /// to determine if its children do as well.
    participates_in_a_3d_rendering_context: bool,
    /// If the parent establishes a perspective node, this is its [`ScrollTreeNodeId`].
    perspective_node: Option<ScrollTreeNodeId>,
    /// The [`ContainerTimingRoots`] established by the parent box.
    container_timing_roots: ContainerTimingRoots,
}

impl StackingContextParentInfo {
    fn without_text_decorations(&self) -> Self {
        Self {
            text_decorations: None,
            participates_in_a_3d_rendering_context: self.participates_in_a_3d_rendering_context,
            perspective_node: self.perspective_node,
            container_timing_roots: self.container_timing_roots.clone(),
        }
    }

    /// Determine the [`StackingContextParentInfo`] to use for a [`BoxFragment`]'s children, given
    /// the fragment and the id of a perspective spatial node it created, if any.
    fn for_children(
        &self,
        fragment: &BoxFragment,
        sf: BoxStyleFlags,
        perspective_node: Option<ScrollTreeNodeId>,
        container_timing_enabled: bool,
    ) -> Self {
        // Text decorations are not propagated to atomic inline-level descendants.
        // From https://drafts.csswg.org/css2/#lining-striking-props:
        // > Note that text decorations are not propagated to floating and absolutely
        // > positioned descendants, nor to the contents of atomic inline-level descendants
        // > such as inline blocks and inline tables.
        let inherited_text_decorations = if sf.contains(BoxStyleFlags::IS_ATOMIC_INLINE) ||
            fragment
                .base
                .flags
                .contains(FragmentFlags::IS_OUTSIDE_LIST_ITEM_MARKER)
        {
            None
        } else {
            self.text_decorations.clone()
        };

        let text_decorations = if !sf.contains(BoxStyleFlags::HAS_TEXT_DECORATION) {
            inherited_text_decorations
        } else {
            let style = fragment.style();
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

        let participates_in_a_3d_rendering_context = if fragment.base.is_anonymous() {
            self.participates_in_a_3d_rendering_context
        } else {
            sf.contains(BoxStyleFlags::EXTENDS_3D)
        };

        // A new perspective node always overrides any perspective nodes from ancestors.
        // If there is no new perspective node, the ancestor's node may be inherited when
        // the fragment is anonymous or it extends the 3D rendering context. It *isn't*
        // inherited when this fragment creates its own transform reference frame because
        // the perspective gets baked into the spatial node hierarchy.
        let perspective_node = perspective_node.or_else(|| {
            self.perspective_node.filter(|_| {
                fragment.base.is_anonymous() ||
                    (participates_in_a_3d_rendering_context &&
                        !sf.contains(BoxStyleFlags::HAS_EFFECTIVE_TRANSFORM))
            })
        });

        let container_timing_roots = if container_timing_enabled {
            ContainerTimingRootChain::for_contents_of(&self.container_timing_roots, &fragment.base)
        } else {
            None
        };

        Self {
            text_decorations,
            participates_in_a_3d_rendering_context,
            perspective_node,
            container_timing_roots,
        }
    }
}

#[derive(MallocSizeOf)]
pub(crate) struct StackingContextTree {
    /// The root [`StackingContext`] of this [`StackingContextTree`].
    pub root_stacking_context: StackingContext,

    /// The information about the WebRender display list that `Paint`
    /// consumes. This currently contains the out-of-band hit testing information
    /// data structure that `Paint` uses to map hit tests to information
    /// about the item hit.
    pub paint_info: PaintDisplayListInfo,

    /// All of the clips collected for this [`StackingContextTree`]. These are added
    /// for things like `overflow`. More clips may be created later during WebRender
    /// display list construction, but they are never added here.
    pub clip_store: StackingContextTreeClipStore,

    /// Sanderling: where in the scroll tree elements are missing that a transform hides. Two trees
    /// in which another element is hidden could look the same otherwise, see [`crate::moves`].
    pub hidden_at: Vec<usize>,

    /// Sanderling: the elements that scroll, for [`crate::scroll_anchoring`], which takes them out
    /// once the tree is complete.
    #[ignore_malloc_size_of = "Always empty but while this is built"]
    pub scrollers: Vec<Scroller>,

    /// Sanderling: the boxes whose contents are left out now, see `skipping`.
    pub skipped: Vec<Weak<BoxFragment>>,

    /// Sanderling: the boxes whose sizes have to be remembered, see `skipping`.
    pub remembered: Vec<Weak<BoxFragment>>,

    /// Sanderling: cached `container_timing_enabled` preference for this tree build.
    container_timing_enabled: bool,

    /// Sanderling: set when a repaint-only restyle ran `repair_style` on fragments without
    /// rebuilding this `StackingContextTree`, so `mix-blend-mode` on existing stacking
    /// contexts must be checked via `BoxStyleFlags` instead of trusting `has_mix_blend_mode_child`.
    pub(crate) may_have_repaired_styles: bool,

    /// Sanderling: what is painted into pictures for a view transition.
    #[ignore_malloc_size_of = "Kept by the layout"]
    pub(crate) captures: Option<Arc<TransitionCaptures>>,

    /// Sanderling: the `<filter>` elements that the script thread has looked at.
    #[ignore_malloc_size_of = "Shared with the layout"]
    pub(crate) svg_filters: SvgFilters,

    /// The ids of those that are used.
    pub(crate) wanted_filters: FxHashSet<String>,

    /// Sanderling: the elements that have their picture. One in several parts has only its first part in it.
    captured_elements: FxHashSet<OpaqueNode>,

    /// Sanderling: the `LayoutThread::layout_generation` this tree was built for, used to
    /// pre-warm fragment cumulative parent content origins during construction.
    layout_generation: u64,
}

impl StackingContextTree {
    /// Create a new [DisplayList] given the dimensions of the layout and the WebRender
    /// pipeline id.
    #[expect(clippy::too_many_arguments)]
    pub fn new(
        fragment_tree: &FragmentTree,
        viewport_details: ViewportDetails,
        pipeline_id: wr::PipelineId,
        top_layer_contents: TopLayerContents<'_>,
        first_reflow: bool,
        clip_paths: ClipPaths,
        svg_filters: SvgFilters,
        layout_generation: u64,
        captures: Option<Arc<TransitionCaptures>>,
        prev_scroll_nodes_cap: usize,
        prev_clips_cap: usize,
        debug: &DiagnosticsLogging,
    ) -> Self {
        let scrollable_overflow = fragment_tree.scrollable_overflow();
        let scroll_area = scrollable_overflow.union(&fragment_tree.initial_containing_block);
        let scroll_area = LayoutRect::from_origin_and_size(
            Point2D::new(
                scroll_area.origin.x.to_f32_px(),
                scroll_area.origin.y.to_f32_px(),
            ),
            Size2D::new(
                scroll_area.size.width.to_f32_px(),
                scroll_area.size.height.to_f32_px(),
            ),
        );

        let viewport_size = viewport_details.layout_size();
        let mut paint_info = PaintDisplayListInfo::new(
            viewport_details,
            scroll_area,
            pipeline_id,
            // This epoch is set when the WebRender display list is built. For now use a dummy value.
            Default::default(),
            fragment_tree.viewport_scroll_sensitivity,
            first_reflow,
        );
        // Sanderling: pre-reserve capacities from the previous tree to avoid Vec growth copies.
        if prev_scroll_nodes_cap > paint_info.scroll_tree.nodes.len() {
            paint_info
                .scroll_tree
                .nodes
                .reserve(prev_scroll_nodes_cap - paint_info.scroll_tree.nodes.len());
        }

        let root_scroll_node_id = paint_info.root_scroll_node_id;
        // Sanderling: in a frame, the root element says whether the page around it scrolls on.
        if let Some(root) = fragment_tree.root_box_fragment() &&
            let SpatialTreeNodeInfo::Scroll(info) = &mut paint_info
                .scroll_tree
                .get_node_mut(root_scroll_node_id)
                .info
        {
            info.keeps_scrolling = keeps_scrolling(&root.style());
        }
        let cb_for_non_fixed_descendants = ContainingBlock::new(
            fragment_tree.initial_containing_block,
            root_scroll_node_id,
            Some(viewport_size),
            ClipId::INVALID,
            PhysicalVec::zero(),
            true,
        );
        let cb_for_fixed_descendants = ContainingBlock::new(
            fragment_tree.initial_containing_block,
            paint_info.root_reference_frame_id,
            None,
            ClipId::INVALID,
            PhysicalVec::zero(),
            false,
        );

        // We need to specify all three containing blocks here, because absolute
        // descendants of the root cannot share the containing block we specify
        // for fixed descendants. In this case, they need to have the spatial
        // id of the root scroll frame, whereas fixed descendants need the
        // spatial id of the root reference frame so that they do not scroll with
        // page content.
        let containing_block_info = ContainingBlockInfo {
            for_non_absolute_descendants: &cb_for_non_fixed_descendants,
            for_absolute_descendants: Some(&cb_for_non_fixed_descendants),
            for_absolute_and_fixed_descendants: &cb_for_fixed_descendants,
        };

        let mut stacking_context_tree = Self {
            // This is just a temporary value that will be replaced once we have finished
            // building the tree.
            root_stacking_context: StackingContext::root(root_scroll_node_id),
            paint_info,
            clip_store: StackingContextTreeClipStore {
                clip_paths,
                clips: Vec::with_capacity(prev_clips_cap),
                wanted_clip_paths: Default::default(),
            },
            hidden_at: Default::default(),
            scrollers: Vec::new(),
            skipped: Vec::new(),
            remembered: Vec::new(),
            container_timing_enabled: pref!(container_timing_enabled),
            may_have_repaired_styles: false,
            captures,
            svg_filters,
            wanted_filters: Default::default(),
            captured_elements: Default::default(),
            layout_generation,
        };

        let mut root_stacking_context = StackingContext::root(root_scroll_node_id);
        if let Some(root_box_fragment) = fragment_tree.root_box_fragment() {
            root_box_fragment.build_stacking_context_tree(
                &mut stacking_context_tree,
                &containing_block_info,
                &mut root_stacking_context,
                &StackingContextParentInfo::default(),
            );
        }

        top_layer_contents.build_stacking_context(
            fragment_tree,
            &containing_block_info,
            &mut stacking_context_tree,
            &mut root_stacking_context,
        );

        root_stacking_context.sort();
        stacking_context_tree.root_stacking_context = root_stacking_context;

        if debug.is_enabled(DiagnosticsLoggingOption::StackingContextTree) {
            stacking_context_tree
                .root_stacking_context
                .print(&mut PrintTree::new("Stacking Context Tree"));
        }

        stacking_context_tree
    }

    /// Sanderling: how a box is painted into a picture, if it is.
    pub(crate) fn capture_of(&mut self, fragment: &BoxFragment) -> Option<TransitionCapture> {
        self.captures.as_ref()?;
        let capture = captured(self.captures.as_deref(), fragment)?;
        let node = fragment.base.tag.as_ref()?.node;
        self.captured_elements.insert(node).then_some(capture)
    }

    /// Sanderling: the boxes with a `view-transition-name`, in the order in which they are painted.
    pub(crate) fn boxes_with_transition_names(&self) -> Vec<(&StackingContext, &Arc<BoxFragment>)> {
        fn visit<'a>(
            stacking_context: &'a StackingContext,
            found: &mut Vec<(&'a StackingContext, &'a Arc<BoxFragment>)>,
        ) {
            if let Some(fragment) = stacking_context.fragment() &&
                stacking_context.context_type == StackingContextType::StackingContext &&
                (stacking_context.capture.is_some() || fragment.style().has_transition_name())
            {
                found.push((stacking_context, fragment));
            }
            for child in &stacking_context.children {
                visit(child, found);
            }
        }
        let mut found = Vec::new();
        visit(&self.root_stacking_context, &mut found);
        found
    }

    fn push_reference_frame(
        &mut self,
        origin: LayoutPoint,
        frame_origin_for_query: LayoutPoint,
        parent_scroll_node_id: ScrollTreeNodeId,
        transform_style: wr::TransformStyle,
        transform: LayoutTransform,
        kind: wr::ReferenceFrameKind,
    ) -> ScrollTreeNodeId {
        self.paint_info.scroll_tree.add_scroll_tree_node(
            Some(parent_scroll_node_id),
            SpatialTreeNodeInfo::ReferenceFrame(ReferenceFrameNodeInfo {
                origin,
                frame_origin_for_query,
                transform_style,
                transform: transform.into(),
                kind,
            }),
        )
    }

    fn define_scroll_frame(
        &mut self,
        parent_scroll_node_id: ScrollTreeNodeId,
        external_id: wr::ExternalScrollId,
        content_rect: LayoutRect,
        clip_rect: LayoutRect,
        scroll_sensitivity: AxesScrollSensitivity,
        touch_action: TouchAction,
        keeps_scrolling: (bool, bool),
    ) -> ScrollTreeNodeId {
        self.paint_info.scroll_tree.add_scroll_tree_node(
            Some(parent_scroll_node_id),
            SpatialTreeNodeInfo::Scroll(ScrollableNodeInfo {
                external_id,
                content_rect,
                clip_rect,
                scroll_sensitivity,
                touch_action,
                keeps_scrolling,
                offset: LayoutVector2D::zero(),
                adjusted: 0.,
                offset_changed: Cell::new(false),
            }),
        )
    }

    fn define_sticky_frame(
        &mut self,
        parent_scroll_node_id: ScrollTreeNodeId,
        frame_rect: LayoutRect,
        margins: SideOffsets2D<Option<f32>, LayoutPixel>,
        vertical_offset_bounds: StickyOffsetBounds,
        horizontal_offset_bounds: StickyOffsetBounds,
    ) -> ScrollTreeNodeId {
        self.paint_info.scroll_tree.add_scroll_tree_node(
            Some(parent_scroll_node_id),
            SpatialTreeNodeInfo::Sticky(StickyNodeInfo {
                frame_rect,
                margins,
                vertical_offset_bounds,
                horizontal_offset_bounds,
            }),
        )
    }

    /// Given a [`Fragment`] and a point in the viewport of the page, return the point in
    /// the [`Fragment`]'s content rectangle in its transformed coordinate system
    /// (untransformed CSS pixels). Note that the point may be outside the [`Fragment`]'s
    /// boundaries.
    ///
    /// TODO: Currently, this only works for [`BoxFragment`], but we should extend it to
    /// other types of [`Fragment`]s in the future.
    pub(crate) fn offset_in_fragment(
        &self,
        fragment: &Fragment,
        point_in_viewport: PhysicalPoint<Au>,
    ) -> Option<Point2D<Au, CSSPixel>> {
        let spatial_tree_node = fragment.spatial_tree_node()?;
        let transform = self
            .paint_info
            .scroll_tree
            .cumulative_root_to_node_transform(spatial_tree_node)?;
        let transformed_point = transform
            .project_point2d(point_in_viewport.map(Au::to_f32_px).cast_unit())?
            .map(Au::from_f32_px)
            .cast_unit();

        // Find the origin of the fragment relative to its reference frame in the same coordinate system.
        let fragment = fragment.retrieve_box_fragment()?;
        let reference_frame_origin = self
            .paint_info
            .scroll_tree
            .reference_frame_offset(spatial_tree_node)
            .map(Au::from_f32_px);
        let fragment_origin = fragment
            .cumulative_content_box_rect(
                CumulativeContentRectCalculation::AlreadyDoneWithStackingContextTree,
            )
            .origin -
            reference_frame_origin.cast_unit();

        // Use that to find the offset from the fragment origin.
        Some(transformed_point - fragment_origin)
    }

    /// Sanderling: How far the content of this fragment has been scrolled in it.
    pub(crate) fn scroll_offset_in(&self, fragment: &Fragment) -> Vector2D<Au, CSSPixel> {
        let Some(fragment) = fragment.retrieve_box_fragment() else {
            return Vector2D::zero();
        };
        let Some(tag) = fragment.base.tag.filter(|_| {
            fragment
                .ensure_style_flags()
                .contains(BoxStyleFlags::ESTABLISHES_SCROLL_CONTAINER)
        }) else {
            return Vector2D::zero();
        };
        let id = wr::ExternalScrollId(
            tag.to_display_list_fragment_id(),
            self.paint_info.pipeline_id,
        );
        self.paint_info
            .scroll_tree
            .scroll_offset(id)
            .unwrap_or_default()
            .map(Au::from_f32_px)
            .cast_unit()
    }
}

/// The text decorations for a Fragment, collecting during [`StackingContextTree`] construction.
#[derive(Clone, Debug, MallocSizeOf)]
pub(crate) struct FragmentTextDecoration {
    pub line: TextDecorationLine,
    pub color: AbsoluteColor,
    pub style: TextDecorationStyle,
    pub thickness: TextDecorationThickness,
    pub underline_offset: AuOrAuto,
}

/// Sanderling: whether scrolling stays with the box of this style, in x and in y.
fn keeps_scrolling(style: &ComputedValues) -> (bool, bool) {
    let style = style.get_box();
    (
        style.overscroll_behavior_x != OverscrollBehavior::Auto,
        style.overscroll_behavior_y != OverscrollBehavior::Auto,
    )
}

/// Resolve the `text-underline-offset` against the used font-size of the element
///
/// <https://drafts.csswg.org/css-text-decor-4/#underline-offset>:
pub(crate) fn resolve_underline_offset(style: &ComputedValues) -> AuOrAuto {
    style.get_text_underline_offset().map(|offset| {
        let font_size = style.get_font().font_size.computed_size.0;
        offset.resolve(font_size).into()
    })
}

#[derive(Clone, Copy, Debug, Eq, MallocSizeOf, PartialEq)]
pub(crate) enum StackingContextType {
    StackingContext,
    StackingContainer,
}

#[derive(MallocSizeOf)]
pub(crate) enum StackingContextFragments {
    Root,
    Fragment(#[conditional_malloc_size_of] Arc<BoxFragment>),
}

#[derive(MallocSizeOf)]
pub(crate) struct StackingContextReferenceFrameInfo {
    pub(crate) parent_spatial_node_id: ScrollTreeNodeId,
    pub(crate) captured_clip_id: ClipId,
}

/// Either a stacking context or a stacking container, per the definitions in
/// <https://drafts.csswg.org/css-position-4/#painting-order>.
///
/// We use the term “real stacking context” in situations that call for a stacking context
/// but not a stacking container. Only positioned stacking containers every get a
/// `StackingContext`. The rest are handled inline during the `PaintTraversal`.
#[derive(MallocSizeOf)]
pub struct StackingContext {
    /// The [`BoxFragment`] that established this stacking context. This is used to paint this
    /// [`StackingContext`] and traverse its descendants for painting.
    ///
    /// This is `None` for the root stacking context.
    pub(crate) fragment: StackingContextFragments,

    /// The [`StackingContextType`] of this [`StackingContet`], which determines if it
    /// a stacking context or a stacking container.
    pub(crate) context_type: StackingContextType,

    /// Child [`StackingContext`]s of this [`StackingContext`].
    pub(crate) children: Vec<StackingContext>,

    /// The offset of the containing block, used to properly paint child fragments of this
    /// stacking context or stacking container.
    pub(crate) containing_block_origin: PhysicalPoint<Au>,

    /// The spatial id of this [`StackingContext`].
    pub(crate) scroll_tree_node_id: ScrollTreeNodeId,

    /// The clip id of this [`StackingContext`] if it has one.
    pub(crate) clip_id: ClipId,

    /// The z-index of this [`StackingContext`]. Note that `auto` is represented as 0.
    pub(crate) z_index: i32,

    /// The text decorations that apply to this [`StackingContext`] propagated via the box tree.
    #[conditional_malloc_size_of]
    pub(crate) text_decorations: Option<Rc<Vec<FragmentTextDecoration>>>,

    /// The Container Timing roots that enclose this [`StackingContext`] in tree order,
    /// not including its own root fragment. Stacking contexts are painted out of tree
    /// order, so these are captured while building the stacking context tree.
    #[conditional_malloc_size_of]
    pub(crate) container_timing_roots: ContainerTimingRoots,

    /// If this [`StackingContext`] also created a WebRender reference frame, this field
    /// holds information about that reference frame.
    pub(crate) reference_frame_info: Option<StackingContextReferenceFrameInfo>,

    /// Whether or not this [`StackingContext`] participates in a 3D rendering context.
    /// See <https://www.w3.org/TR/css-transforms-2/#3d-rendering-contexts>
    pub(crate) participates_in_a_3d_rendering_context: bool,

    /// Sanderling: whether any direct child stacking context had a non-normal `mix-blend-mode`
    /// when this stacking context was constructed.
    pub(crate) has_mix_blend_mode_child: bool,

    /// Sanderling: for view transitions.
    pub(crate) capture: Option<CapturedContext>,

    /// Sanderling: whether `children` may be out of `z_index` order and requires sorting.
    pub(crate) needs_sort: bool,
}

/// Sanderling: how a stacking context is painted into a picture.
#[derive(MallocSizeOf)]
pub(crate) struct CapturedContext {
    #[ignore_malloc_size_of = "Has nothing on the heap"]
    pub(crate) capture: TransitionCapture,
    /// Where the border box is in the spatial node of the stacking context.
    pub(crate) origin: LayoutPoint,
    /// The clips around it, which the picture doesn't have.
    pub(crate) clip_id_outside: ClipId,
}

/// Sanderling: what `captures` say about a box.
pub(crate) fn captured(
    captures: Option<&TransitionCaptures>,
    fragment: &BoxFragment,
) -> Option<TransitionCapture> {
    let captures = captures?;
    let tag = fragment.base.tag.as_ref()?;
    if !tag.pseudo_element_chain.is_empty() {
        return None;
    }
    captures.elements.get(&tag.node).copied()
}

impl StackingContext {
    fn root(scroll_tree_node_id: ScrollTreeNodeId) -> Self {
        Self {
            fragment: StackingContextFragments::Root,
            context_type: StackingContextType::StackingContext,
            children: Default::default(),
            containing_block_origin: Default::default(),
            scroll_tree_node_id,
            clip_id: ClipId::INVALID,
            z_index: 0,
            text_decorations: None,
            container_timing_roots: None,
            reference_frame_info: None,
            participates_in_a_3d_rendering_context: false,
            has_mix_blend_mode_child: false,
            capture: None,
            needs_sort: false,
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn create_descendant(
        &self,
        context_type: StackingContextType,
        containing_block_offset: PhysicalPoint<Au>,
        spatial_id: ScrollTreeNodeId,
        clip_id: ClipId,
        z_index: i32,
        initializing_fragment: Arc<BoxFragment>,
        reference_frame_info: Option<StackingContextReferenceFrameInfo>,
        parent_info: &StackingContextParentInfo,
    ) -> Self {
        Self {
            fragment: StackingContextFragments::Fragment(initializing_fragment),
            context_type,
            containing_block_origin: containing_block_offset,
            children: Default::default(),
            scroll_tree_node_id: spatial_id,
            clip_id,
            z_index,
            text_decorations: parent_info.text_decorations.clone(),
            container_timing_roots: parent_info.container_timing_roots.clone(),
            reference_frame_info,
            participates_in_a_3d_rendering_context: parent_info
                .participates_in_a_3d_rendering_context,
            has_mix_blend_mode_child: false,
            capture: None,
            needs_sort: false,
        }
    }

    #[inline]
    fn push_child(&mut self, child: StackingContext, child_has_mix_blend_mode: bool) {
        if child_has_mix_blend_mode {
            self.has_mix_blend_mode_child = true;
        }
        if !self.needs_sort &&
            self.children
                .last()
                .is_some_and(|prev| prev.z_index > child.z_index)
        {
            self.needs_sort = true;
        }
        self.children.push(child);
    }

    pub(crate) fn fragment(&self) -> Option<&Arc<BoxFragment>> {
        match &self.fragment {
            StackingContextFragments::Root => None,
            StackingContextFragments::Fragment(box_fragment) => Some(box_fragment),
        }
    }

    fn sort(&mut self) {
        if self.needs_sort && self.children.len() > 1 {
            self.children.sort_by_key(|child| child.z_index);
        }
        self.needs_sort = false;
    }

    fn print(&self, tree: &mut PrintTree) {
        let fragment_string = match &self.fragment {
            StackingContextFragments::Root => "Root".into(),
            StackingContextFragments::Fragment(box_fragment) => format!(
                "{:?} rect={:?}",
                box_fragment.base.tag,
                box_fragment.content_rect()
            ),
        };

        tree.new_level(format!(
            "{fragment_string} z-index={:?} spatial={:?} clip={:?}",
            self.z_index, self.scroll_tree_node_id, self.clip_id
        ));

        for child in self.children.iter() {
            child.print(tree);
        }

        tree.end_level();
    }
}

impl Fragment {
    pub(crate) fn build_stacking_context_tree(
        &self,
        stacking_context_tree: &mut StackingContextTree,
        containing_block_info: &ContainingBlockInfo,
        stacking_context: &mut StackingContext,
        parent_info: &StackingContextParentInfo,
    ) {
        match self {
            Fragment::Box(fragment) | Fragment::Float(fragment) => {
                // Absolutely positioned elements are processed when their originating
                // `Fragment::AbsoluteOrFixedPositionedPlaceholder` placeholder is
                // processed.
                let sf = fragment.ensure_style_flags();
                if sf.intersects(BoxStyleFlags::IS_ABS_POS | BoxStyleFlags::IS_FIXED_POS) {
                    return;
                }

                let parent_info = match self {
                    Fragment::Float(..) => &parent_info.without_text_decorations(),
                    _ => parent_info,
                };

                fragment.build_stacking_context_tree_with_flags(
                    sf,
                    stacking_context_tree,
                    containing_block_info,
                    stacking_context,
                    parent_info,
                );
            },
            Fragment::LayoutRoot(layout_root) => {
                // Sanderling: out-of-flow layout roots are processed at their originating
                // `Fragment::AbsoluteOrFixedPositionedPlaceholder` position; in-flow layout roots
                // are processed here just like `Fragment::Box`.
                let inner = layout_root.inner_box_fragment().clone();
                let sf = inner.ensure_style_flags();
                if !sf.intersects(BoxStyleFlags::IS_ABS_POS | BoxStyleFlags::IS_FIXED_POS) {
                    inner.build_stacking_context_tree_with_flags(
                        sf,
                        stacking_context_tree,
                        containing_block_info,
                        stacking_context,
                        parent_info,
                    );
                }
            },
            Fragment::AbsoluteOrFixedPositionedPlaceholder(fragment) => {
                let shared_fragment = fragment.borrow();
                let box_fragment = match shared_fragment.fragment.as_ref() {
                    Some(Fragment::Box(box_fragment)) => box_fragment,
                    _ => unreachable!("Found hoisted box with missing or non-BoxFragment."),
                };

                // Top layer elements are handled separately at the stacking tree root, so their
                // placeholder is ignored.
                let sf = box_fragment.ensure_style_flags();
                if sf.contains(BoxStyleFlags::IN_TOP_LAYER) {
                    return;
                }

                box_fragment.build_stacking_context_tree_with_flags(
                    sf,
                    stacking_context_tree,
                    containing_block_info,
                    stacking_context,
                    &parent_info.without_text_decorations(),
                );
            },
            Fragment::Positioning(fragment) => {
                fragment.build_stacking_context_tree(
                    stacking_context_tree,
                    containing_block_info,
                    stacking_context,
                    parent_info,
                );
            },
            Fragment::Text(_) | Fragment::Image(_) | Fragment::IFrame(_) => {},
        }
    }
}

struct ReferenceFrameData {
    origin: PhysicalPoint<Au>,
    transform: LayoutTransform,
    kind: wr::ReferenceFrameKind,
}
struct ScrollFrameData {
    scroll_tree_node_id: ScrollTreeNodeId,
    scroll_frame_rect: LayoutRect,
}

struct OverflowFrameData {
    clip_id: ClipId,
    scroll_frame_data: Option<ScrollFrameData>,
}

impl BoxFragment {
    #[inline]
    pub(crate) fn stacking_context_type_from_flags(
        sf: BoxStyleFlags,
    ) -> Option<StackingContextType> {
        if sf.contains(BoxStyleFlags::ESTABLISHES_SC) {
            Some(StackingContextType::StackingContext)
        } else if sf.contains(BoxStyleFlags::IS_STACKING_CONTAINER) {
            Some(StackingContextType::StackingContainer)
        } else {
            None
        }
    }

    fn build_stacking_context_tree(
        self: &Arc<Self>,
        stacking_context_tree: &mut StackingContextTree,
        containing_block_info: &ContainingBlockInfo,
        parent_stacking_context: &mut StackingContext,
        parent_info: &StackingContextParentInfo,
    ) {
        let sf = self.ensure_style_flags();
        self.build_stacking_context_tree_with_flags(
            sf,
            stacking_context_tree,
            containing_block_info,
            parent_stacking_context,
            parent_info,
        );
    }

    fn build_stacking_context_tree_with_flags(
        self: &Arc<Self>,
        sf: BoxStyleFlags,
        stacking_context_tree: &mut StackingContextTree,
        containing_block_info: &ContainingBlockInfo,
        parent_stacking_context: &mut StackingContext,
        parent_info: &StackingContextParentInfo,
    ) {
        let containing_block = containing_block_info.containing_block_for_box(sf);
        let cumulative_origin =
            containing_block.rect.origin + containing_block.accumulated_reference_frame_offset;
        self.set_cumulative_parent_content_origin(
            cumulative_origin,
            stacking_context_tree.layout_generation,
        );

        if self.base.flags.contains(FragmentFlags::IS_COLLAPSED) {
            return;
        }

        self.clear_stacking_context_tree_traversal_data();

        // Sanderling: this is not painted, so nobody gets to know the stacking context that it is in.
        // The places are still needed.
        let mut nowhere;
        let parent_stacking_context = if self
            .base
            .flags
            .contains(FragmentFlags::HIDDEN_FOR_ANCHORS)
        {
            nowhere = StackingContext::root(containing_block.scroll_node_id);
            &mut nowhere
        } else {
            parent_stacking_context
        };
        self.build_stacking_context_tree_maybe_creating_reference_frames(
            sf,
            stacking_context_tree,
            containing_block,
            containing_block_info,
            parent_stacking_context,
            parent_info,
        );
    }

    fn build_stacking_context_tree_maybe_creating_reference_frames(
        self: &Arc<Self>,
        sf: BoxStyleFlags,
        stacking_context_tree: &mut StackingContextTree,
        containing_block: &ContainingBlock,
        containing_block_info: &ContainingBlockInfo,
        parent_stacking_context: &mut StackingContext,
        parent_info: &StackingContextParentInfo,
    ) {
        let reference_frame_data = if !sf.contains(BoxStyleFlags::HAS_EFFECTIVE_TRANSFORM) {
            None
        } else {
            self.transform_reference_frame_data_if_necessary(containing_block)
        };
        let Some(reference_frame_data) = reference_frame_data else {
            return self.build_stacking_context_tree_maybe_creating_stacking_context(
                sf,
                stacking_context_tree,
                containing_block,
                containing_block_info,
                parent_stacking_context,
                None, /* reference_frame_info */
                parent_info,
            );
        };

        // <https://drafts.csswg.org/css-transforms/#transform-function-lists>
        // > If a transform function causes the current transformation matrix of an object
        // > to be non-invertible, the object and its content do not get displayed.
        if !reference_frame_data.transform.is_invertible() {
            stacking_context_tree
                .hidden_at
                .push(stacking_context_tree.paint_info.scroll_tree.nodes.len());
            self.clear_stacking_context_tree_traversal_data_recursively();
            return;
        }

        // Sanderling: a sticky box moves before it is transformed.
        let sticky_node = self.with_style().build_sticky_frame_if_necessary(
            stacking_context_tree,
            parent_info
                .perspective_node
                .unwrap_or(containing_block.scroll_node_id),
            containing_block,
            &containing_block_info
                .for_non_absolute_descendants
                .scroll_frame_size,
        );

        let style = self.style();
        let frame_origin_for_query = self
            .cumulative_border_box_rect(
                CumulativeContentRectCalculation::AlreadyDoneWithStackingContextTree,
            )
            .origin
            .to_webrender();
        let new_spatial_id = stacking_context_tree.push_reference_frame(
            reference_frame_data.origin.to_webrender(),
            frame_origin_for_query,
            sticky_node
                .or(parent_info.perspective_node)
                .unwrap_or(containing_block.scroll_node_id),
            style.used_transform_style(self.base.flags).to_webrender(),
            reference_frame_data.transform,
            reference_frame_data.kind,
        );
        drop(style);

        // WebRender reference frames establish a new coordinate system at their
        // origin (the border box of the fragment). We need to ensure that any
        // coordinates we give to WebRender in this reference frame are relative
        // to the fragment border box. We do this by adjusting the containing
        // block origin. Note that the `for_absolute_descendants` and
        // `for_all_absolute_and_fixed_descendants` properties are now bogus,
        // but all fragments that establish reference frames also establish
        // containing blocks for absolute and fixed descendants, so those
        // properties will be replaced before recursing into children.
        assert!(sf.contains(BoxStyleFlags::CB_FOR_ALL));
        let reference_frame_offset = reference_frame_data.origin.to_vector();
        let mut adjusted_containing_block = ContainingBlock::new(
            containing_block.rect.translate(-reference_frame_offset),
            new_spatial_id,
            // Changed for Sanderling: sticky boxes stick as if nothing around them was transformed.
            containing_block.scroll_frame_size,
            ClipId::INVALID,
            containing_block.accumulated_reference_frame_offset + reference_frame_offset,
            false,
        );
        adjusted_containing_block.sticky_rect =
            containing_block.sticky_rect.translate(-reference_frame_offset);
        adjusted_containing_block.starts_at = containing_block.starts_at;
        let new_containing_block_info =
            containing_block_info.new_for_non_absolute_descendants(&adjusted_containing_block);

        let reference_frame_info = StackingContextReferenceFrameInfo {
            parent_spatial_node_id: sticky_node.unwrap_or(containing_block.scroll_node_id),
            captured_clip_id: containing_block.clip_id,
        };

        self.build_stacking_context_tree_maybe_creating_stacking_context(
            sf,
            stacking_context_tree,
            &adjusted_containing_block,
            &new_containing_block_info,
            parent_stacking_context,
            Some(reference_frame_info),
            parent_info,
        );
    }

    #[expect(clippy::too_many_arguments)]
    fn build_stacking_context_tree_maybe_creating_stacking_context(
        self: &Arc<Self>,
        sf: BoxStyleFlags,
        stacking_context_tree: &mut StackingContextTree,
        containing_block: &ContainingBlock,
        containing_block_info: &ContainingBlockInfo,
        parent_stacking_context: &mut StackingContext,
        reference_frame_info: Option<StackingContextReferenceFrameInfo>,
        parent_info: &StackingContextParentInfo,
    ) {
        let Some(stacking_context_type) = Self::stacking_context_type_from_flags(sf) else {
            self.build_stacking_context_tree_for_children(
                sf,
                stacking_context_tree,
                containing_block,
                containing_block_info,
                parent_stacking_context,
                parent_info,
            );
            return;
        };

        // Sanderling: a picture of this box for a view transition has nothing of the clips around it.
        let (unclipped_block, unclipped_info);
        let mut reference_frame_info = reference_frame_info;
        let capture = stacking_context_tree.capture_of(self);
        let clip_id_outside = reference_frame_info
            .as_ref()
            .map_or(containing_block.clip_id, |info| info.captured_clip_id);
        let (containing_block, containing_block_info) = if capture.is_some() {
            if let Some(info) = &mut reference_frame_info {
                info.captured_clip_id = ClipId::INVALID;
            }
            unclipped_block = (
                containing_block.without_clip(),
                containing_block_info
                    .for_non_absolute_descendants
                    .without_clip(),
                containing_block_info
                    .for_absolute_descendants
                    .map(ContainingBlock::without_clip),
                containing_block_info
                    .for_absolute_and_fixed_descendants
                    .without_clip(),
            );
            unclipped_info = ContainingBlockInfo {
                for_non_absolute_descendants: &unclipped_block.1,
                for_absolute_descendants: unclipped_block.2.as_ref(),
                for_absolute_and_fixed_descendants: &unclipped_block.3,
            };
            (&unclipped_block.0, &unclipped_info)
        } else {
            (containing_block, containing_block_info)
        };

        let with_style = self.with_style();
        let style = with_style.style();

        let new_scroll_frame_size = containing_block_info
            .for_non_absolute_descendants
            .scroll_frame_size;
        let spatial_id = match reference_frame_info {
            Some(_) => None,
            None => with_style.build_sticky_frame_if_necessary(
                stacking_context_tree,
                containing_block.scroll_node_id,
                containing_block,
                &new_scroll_frame_size,
            ),
        };

        let clip_id = if sf.intersects(BoxStyleFlags::IS_ABS_POS | BoxStyleFlags::IS_FIXED_POS) {
            with_style.build_clip_frame_if_necessary(
                stacking_context_tree,
                spatial_id.unwrap_or(containing_block.scroll_node_id),
                containing_block.clip_id,
                &containing_block.rect,
            )
        } else {
            None
        };

        let clip_id = stacking_context_tree
            .clip_store
            .add_for_clip_path(
                &style.get_svg().clip_path,
                spatial_id.unwrap_or(containing_block.scroll_node_id),
                clip_id.unwrap_or(containing_block.clip_id),
                &with_style,
                containing_block.rect.origin,
            )
            .or(clip_id);
        let clip_id = if style.has_mask() {
            Some(stacking_context_tree.clip_store.add_for_mask(
                MaskedBox::new(self.clone(), containing_block.rect.origin),
                spatial_id.unwrap_or(containing_block.scroll_node_id),
                clip_id.unwrap_or(containing_block.clip_id),
            ))
        } else {
            clip_id
        };
        let z_index = style.effective_z_index(self.base.flags);
        let effects = style.get_effects();
        for filters in [&effects.filter.0, &effects.backdrop_filter.0] {
            for id in svg_filters::wanted_ids(filters) {
                if !stacking_context_tree.wanted_filters.contains(id) {
                    stacking_context_tree.wanted_filters.insert(id.to_owned());
                }
            }
        }
        drop(with_style);

        let updated_containing_block;
        let containing_block = if clip_id.is_some() || spatial_id.is_some() {
            if let Some(clip_id) = clip_id {
                self.set_generated_clip_id(clip_id);
            }
            if let Some(spatial_id) = spatial_id {
                self.set_generated_scroll_tree_node_id(spatial_id);
            }
            updated_containing_block = ContainingBlock {
                scroll_node_id: spatial_id.unwrap_or(containing_block.scroll_node_id),
                clip_id: clip_id.unwrap_or(containing_block.clip_id),
                ..*containing_block
            };
            &updated_containing_block
        } else {
            containing_block
        };

        let box_fragment = self.clone();
        let has_mix_blend_mode = sf.contains(BoxStyleFlags::HAS_MIX_BLEND_MODE);
        let mut child_stacking_context = parent_stacking_context.create_descendant(
            stacking_context_type,
            containing_block.rect.origin,
            containing_block.scroll_node_id,
            containing_block.clip_id,
            z_index,
            box_fragment,
            reference_frame_info,
            parent_info,
        );
        child_stacking_context.capture = capture.map(|capture| {
            let origin = self
                .border_rect()
                .origin
                .to_webrender()
                .add_size(&containing_block.rect.origin.to_webrender().to_vector().to_size());
            CapturedContext {
                capture,
                origin,
                clip_id_outside,
            }
        });

        if stacking_context_type == StackingContextType::StackingContainer {
            // Sanderling: push StackingContainer directly onto parent before recursing into
            // children so descendant stacking contexts append in-place with zero intermediate Vec.
            parent_stacking_context.push_child(child_stacking_context, has_mix_blend_mode);
            self.build_stacking_context_tree_for_children(
                sf,
                stacking_context_tree,
                containing_block,
                containing_block_info,
                parent_stacking_context,
                parent_info,
            );
        } else {
            self.build_stacking_context_tree_for_children(
                sf,
                stacking_context_tree,
                containing_block,
                containing_block_info,
                &mut child_stacking_context,
                parent_info,
            );
            child_stacking_context.sort();
            parent_stacking_context.push_child(child_stacking_context, has_mix_blend_mode);
        }
    }

    fn build_stacking_context_tree_for_children(
        self: &Arc<Self>,
        sf: BoxStyleFlags,
        stacking_context_tree: &mut StackingContextTree,
        containing_block: &ContainingBlock,
        containing_block_info: &ContainingBlockInfo,
        stacking_context: &mut StackingContext,
        parent_info: &StackingContextParentInfo,
    ) {
        let original_scroll_node_id = containing_block.scroll_node_id;
        let mut new_scroll_node_id = original_scroll_node_id;
        self.spatial_tree_node.set(Some(new_scroll_node_id));

        // We want to build the scroll frame after the background and border, because
        // they shouldn't scroll with the rest of the box content.
        let mut new_scroll_frame_size = containing_block_info
            .for_non_absolute_descendants
            .scroll_frame_size;

        let mut established_scroll_frame = containing_block.established_scroll_frame;
        // We want to skip leaving scroll frame for anonymous fragments,
        // because anonymous fragment belong to same node as its closest non-anonymous child.
        if established_scroll_frame && !self.base.is_anonymous() {
            established_scroll_frame = false;
        }
        let mut new_clip_id = containing_block.clip_id;
        if sf.contains(BoxStyleFlags::HAS_NON_VIS_OVERFLOW) &&
            let Some(overflow_frame_data) = self
                .with_style()
                .build_overflow_frame_if_necessary(
                    stacking_context_tree,
                    new_scroll_node_id,
                    new_clip_id,
                    &containing_block.rect,
                )
        {
            new_clip_id = overflow_frame_data.clip_id;
            self.set_generated_clip_id(new_clip_id);

            if let Some(scroll_frame_data) = overflow_frame_data.scroll_frame_data {
                new_scroll_node_id = scroll_frame_data.scroll_tree_node_id;
                new_scroll_frame_size = Some(scroll_frame_data.scroll_frame_rect.size());
                established_scroll_frame = true;
                self.set_generated_scroll_tree_node_id(new_scroll_node_id);
                let node = stacking_context_tree
                    .paint_info
                    .scroll_tree
                    .get_node(new_scroll_node_id);
                if let Some(id) = node.external_id() {
                    stacking_context_tree
                        .scrollers
                        .push((id, Arc::downgrade(self)));
                }
            }
        }

        if self.base.flags.contains(FragmentFlags::SKIPS_CONTENTS) {
            stacking_context_tree.skipped.push(Arc::downgrade(self));
        } else if sf.contains(BoxStyleFlags::REMEMBERS_SIZE) {
            stacking_context_tree.remembered.push(Arc::downgrade(self));
        }

        // Sanderling: leaf early-exit — with no children, no perspective node, descendant
        // containing block, or child parent info is needed.
        if self.children.is_empty() {
            return;
        }

        let new_perspective_node = if sf.contains(BoxStyleFlags::HAS_PERSPECTIVE) {
            self.with_style().build_perspective_frame_if_necessary(
                stacking_context_tree,
                containing_block,
                new_scroll_node_id,
                original_scroll_node_id,
                established_scroll_frame,
            )
        } else {
            None
        };

        let content_rect = self
            .content_rect()
            .translate(containing_block.rect.origin.to_vector());
        let mut containing_block_for_descendants = ContainingBlock::new(
            content_rect,
            new_scroll_node_id,
            new_scroll_frame_size,
            new_clip_id,
            containing_block.accumulated_reference_frame_offset,
            established_scroll_frame,
        );
        let origin = containing_block.rect.origin.to_vector();
        let style = self.style();
        let is_part_of_table = matches!(
            style.get_box().display.inside(),
            DisplayInside::TableRow |
                DisplayInside::TableRowGroup |
                DisplayInside::TableHeaderGroup |
                DisplayInside::TableFooterGroup
        );
        // The contents of a sticky row move with it, and would leave the table if they could move the
        // same distance once more.
        let moves_itself = style.get_box().position == ComputedPosition::Sticky;
        if !moves_itself && (is_part_of_table || sf.contains(BoxStyleFlags::IS_INLINE_BOX)) {
            containing_block_for_descendants.sticky_rect = containing_block.sticky_rect;
        }
        let writing_mode = style.writing_mode;
        containing_block_for_descendants.starts_at = match writing_mode.is_horizontal() {
            true => (writing_mode.is_bidi_ltr(), true),
            false => (writing_mode.is_vertical_lr(), writing_mode.is_bidi_ltr()),
        };
        containing_block_for_descendants.path_box = Some((self, origin));
        drop(style);

        // Create a new `ContainingBlockInfo` for descendants depending on
        // whether or not this fragment establishes a containing block for
        // absolute and fixed descendants.
        let new_containing_block_info = if sf.contains(BoxStyleFlags::CB_FOR_ALL) {
            containing_block_info
                .new_for_absolute_and_fixed_descendants(&containing_block_for_descendants)
        } else if sf.contains(BoxStyleFlags::CB_FOR_ABS) {
            containing_block_info.new_for_absolute_descendants(&containing_block_for_descendants)
        } else {
            containing_block_info
                .new_for_non_absolute_descendants(&containing_block_for_descendants)
        };

        let parent_info_for_children = parent_info.for_children(
            self,
            sf,
            new_perspective_node,
            stacking_context_tree.container_timing_enabled,
        );
        for child in &self.children {
            child.build_stacking_context_tree(
                stacking_context_tree,
                &new_containing_block_info,
                stacking_context,
                &parent_info_for_children,
            );
        }
    }
}

impl BoxFragmentWithStyle<'_> {
    fn build_perspective_frame_if_necessary(
        &self,
        stacking_context_tree: &mut StackingContextTree,
        containing_block: &ContainingBlock,
        new_scroll_node_id: ScrollTreeNodeId,
        original_scroll_node_id: ScrollTreeNodeId,
        established_scroll_frame: bool,
    ) -> Option<ScrollTreeNodeId> {
        if !self.style().is_transformable(self.base.flags) {
            return None;
        }

        let border_rect = self
            .border_rect()
            .translate(containing_block.rect.origin.to_vector());
        let perspective = self.calculate_perspective_matrix(&border_rect)?;

        let perspective = perspective.change_basis(
            border_rect.origin.x.to_f32_px(),
            border_rect.origin.y.to_f32_px(),
            0.0,
        );
        let frame_origin_for_query = self
            .cumulative_border_box_rect(
                CumulativeContentRectCalculation::AlreadyDoneWithStackingContextTree,
            )
            .origin -
            border_rect.origin.to_vector();
        let scrolling_relative_to = if established_scroll_frame {
            Some(
                stacking_context_tree
                    .paint_info
                    .external_scroll_id_for_scroll_tree_node(original_scroll_node_id),
            )
        } else {
            None
        };

        Some(stacking_context_tree.push_reference_frame(
            LayoutPoint::zero(),
            frame_origin_for_query.to_webrender(),
            new_scroll_node_id,
            wr::TransformStyle::Flat,
            perspective,
            wr::ReferenceFrameKind::Perspective {
                scrolling_relative_to,
            },
        ))
    }

    fn build_clip_frame_if_necessary(
        &self,
        stacking_context_tree: &mut StackingContextTree,
        parent_scroll_node_id: ScrollTreeNodeId,
        parent_clip_id: ClipId,
        containing_block_rect: &PhysicalRect<Au>,
    ) -> Option<ClipId> {
        let style = self.style();
        let position = style.get_box().position;
        // https://drafts.csswg.org/css2/#clipping
        // The clip property applies only to absolutely positioned elements
        if !position.is_absolutely_positioned() {
            return None;
        }

        // Only rectangles are supported for now.
        let clip_rect = match style.get_effects().clip {
            ClipRectOrAuto::Rect(rect) => rect,
            _ => return None,
        };

        let border_rect = self.border_rect();
        let clip_rect = clip_rect
            .for_border_rect(border_rect)
            .translate(containing_block_rect.origin.to_vector())
            .to_webrender();
        Some(stacking_context_tree.clip_store.add(
            BorderRadius::zero(),
            clip_rect,
            parent_scroll_node_id,
            parent_clip_id,
        ))
    }

    fn build_overflow_frame_if_necessary(
        &self,
        stacking_context_tree: &mut StackingContextTree,
        parent_scroll_node_id: ScrollTreeNodeId,
        parent_clip_id: ClipId,
        containing_block_rect: &PhysicalRect<Au>,
    ) -> Option<OverflowFrameData> {
        let style = self.style();
        let overflow = style.effective_overflow(self.base.flags);

        if overflow.x == ComputedOverflow::Visible && overflow.y == ComputedOverflow::Visible {
            return None;
        }

        // Non-scrollable overflow path
        if overflow.x == ComputedOverflow::Clip || overflow.y == ComputedOverflow::Clip {
            let overflow_clip_margin = style.get_margin().overflow_clip_margin;
            let mut overflow_clip_rect = match overflow_clip_margin.visual_box {
                OverflowClipMarginBox::ContentBox => self.content_rect(),
                OverflowClipMarginBox::PaddingBox => self.padding_rect(),
                OverflowClipMarginBox::BorderBox => self.border_rect(),
            }
            .translate(containing_block_rect.origin.to_vector())
            .to_webrender();

            // Adjust by the overflow clip margin.
            // https://drafts.csswg.org/css-overflow-3/#overflow-clip-margin
            let clip_margin_offset = overflow_clip_margin.offset.px();
            overflow_clip_rect = overflow_clip_rect.inflate(clip_margin_offset, clip_margin_offset);

            // The clipping region only gets rounded corners if both axes have `overflow: clip`.
            // https://drafts.csswg.org/css-overflow-3/#corner-clipping
            let mut outline = None;
            let radii =
                if overflow.x == ComputedOverflow::Clip && overflow.y == ComputedOverflow::Clip {
                    let builder = BuilderForBoxFragment::new(self, containing_block_rect.origin);
                    let mut offsets_from_border = SideOffsets2D::new_all_same(clip_margin_offset);
                    match overflow_clip_margin.visual_box {
                        OverflowClipMarginBox::ContentBox => {
                            offsets_from_border -= (self.border() + self.padding()).to_webrender();
                        },
                        OverflowClipMarginBox::PaddingBox => {
                            offsets_from_border -= self.border().to_webrender();
                        },
                        OverflowClipMarginBox::BorderBox => {},
                    };
                    outline = builder.shaped_outline(offsets_from_border);
                    offset_radii(builder.border_radius(), offsets_from_border)
                } else if overflow.x != ComputedOverflow::Clip {
                    let max = LayoutRect::max_rect();
                    overflow_clip_rect.min.x = max.min.x;
                    overflow_clip_rect.max.x = max.max.x;
                    BorderRadius::zero()
                } else {
                    let max = LayoutRect::max_rect();
                    overflow_clip_rect.min.y = max.min.y;
                    overflow_clip_rect.max.y = max.max.y;
                    BorderRadius::zero()
                };

            let clip_id = if let Some(outline) = outline {
                stacking_context_tree.clip_store.add_outline(
                    outline,
                    parent_scroll_node_id,
                    parent_clip_id,
                )
            } else {
                stacking_context_tree.clip_store.add(
                    radii,
                    overflow_clip_rect,
                    parent_scroll_node_id,
                    parent_clip_id,
                )
            };

            return Some(OverflowFrameData {
                clip_id,
                scroll_frame_data: None,
            });
        }

        let scroll_frame_rect = self
            .padding_rect()
            .translate(containing_block_rect.origin.to_vector())
            .to_webrender();
        let scroll_frame_content_rect = self
            .scrollable_overflow()
            .translate(containing_block_rect.origin.to_vector())
            .to_webrender();

        let builder = BuilderForBoxFragment::new(self, containing_block_rect.origin);
        let clip_id = if let Some(outline) = builder.shaped_outline(-self.border().to_webrender()) {
            stacking_context_tree.clip_store.add_outline(
                outline,
                parent_scroll_node_id,
                parent_clip_id,
            )
        } else {
            stacking_context_tree.clip_store.add(
                builder.border_radius(),
                scroll_frame_rect,
                parent_scroll_node_id,
                parent_clip_id,
            )
        };

        let tag = self.base.tag?;
        let external_scroll_id = wr::ExternalScrollId(
            tag.to_display_list_fragment_id(),
            stacking_context_tree.paint_info.pipeline_id,
        );

        let mut x_sensitivity: ScrollType = overflow.x.into();
        let mut y_sensitivity: ScrollType = overflow.y.into();
        let touch_action = TouchAction::from(style.get_box().touch_action);
        // `touch-action` only restricts direct touch manipulation; mouse wheel
        // (`InputEvents`) and script-driven scrolling are unaffected, so we only
        // strip `ScrollType::Touch` from the excluded axis.
        match touch_action {
            TouchAction::PanX => {
                y_sensitivity.remove(ScrollType::Touch);
            },
            TouchAction::PanY => {
                x_sensitivity.remove(ScrollType::Touch);
            },
            TouchAction::None => {
                x_sensitivity.remove(ScrollType::Touch);
                y_sensitivity.remove(ScrollType::Touch);
            },
            TouchAction::Auto => {},
        }
        let sensitivity = AxesScrollSensitivity {
            x: x_sensitivity,
            y: y_sensitivity,
        };

        let scroll_tree_node_id = stacking_context_tree.define_scroll_frame(
            parent_scroll_node_id,
            external_scroll_id,
            scroll_frame_content_rect,
            scroll_frame_rect,
            sensitivity,
            touch_action,
            keeps_scrolling(&style),
        );

        Some(OverflowFrameData {
            clip_id,
            scroll_frame_data: Some(ScrollFrameData {
                scroll_tree_node_id,
                scroll_frame_rect,
            }),
        })
    }

    fn build_sticky_frame_if_necessary(
        &self,
        stacking_context_tree: &mut StackingContextTree,
        parent_scroll_node_id: ScrollTreeNodeId,
        containing_block: &ContainingBlock,
        scroll_frame_size: &Option<LayoutSize>,
    ) -> Option<ScrollTreeNodeId> {
        let containing_block_rect = &containing_block.rect;
        let style = self.style();
        if style.get_box().position != ComputedPosition::Sticky {
            return None;
        }

        let scroll_frame_size_for_resolve = match scroll_frame_size {
            Some(size) => size,
            None => {
                // This is a direct descendant of a reference frame.
                &stacking_context_tree
                    .paint_info
                    .viewport_details
                    .layout_size()
            },
        };

        // Percentages sticky positions offsets are resovled against the size of the
        // nearest scroll frame instead of the containing block like for other types
        // of positioning.
        let mut scroll_frame_height = Au::from_f32_px(scroll_frame_size_for_resolve.height);
        let mut scroll_frame_width = Au::from_f32_px(scroll_frame_size_for_resolve.width);
        // Sanderling: without the padding of that, if it is at hand.
        if containing_block.established_scroll_frame {
            scroll_frame_height = containing_block_rect.size.height;
            scroll_frame_width = containing_block_rect.size.width;
        }
        let offsets = style.physical_box_offsets();
        let offsets = PhysicalSides::<AuOrAuto>::new(
            offsets.top.map(|v| v.to_used_value(scroll_frame_height)),
            offsets.right.map(|v| v.to_used_value(scroll_frame_width)),
            offsets.bottom.map(|v| v.to_used_value(scroll_frame_height)),
            offsets.left.map(|v| v.to_used_value(scroll_frame_width)),
        );
        self.set_resolved_sticky_insets(offsets);

        if scroll_frame_size.is_none() {
            return None;
        }

        if offsets.top.is_auto() &&
            offsets.right.is_auto() &&
            offsets.bottom.is_auto() &&
            offsets.left.is_auto()
        {
            return None;
        }

        // https://drafts.csswg.org/css-position/#stickypos-insets
        // > For each side of the box, if the corresponding inset property is not `auto`, and the
        // > corresponding border edge of the box would be outside the corresponding edge of the
        // > sticky view rectangle, the box must be visually shifted (as for relative positioning)
        // > to be inward of that sticky view rectangle edge, insofar as it can while its position
        // > box remains contained within its containing block.
        // > The *position box* is its margin box, except that for any side for which the distance
        // > between its margin edge and the corresponding edge of its containing block is less
        // > than its corresponding margin, that distance is used in place of that margin.
        //
        // Amendments:
        // - Using the "margin edge" seems nonsensical, the spec must mean "border edge" instead:
        //   https://github.com/w3c/csswg-drafts/issues/12833
        // - `auto` margins need to be treated as zero:
        //   https://github.com/w3c/csswg-drafts/issues/12852
        //
        // We implement this by enforcing a minimum negative offset and a maximum positive offset.
        // The logic below is a simplified (but equivalent) version of the description above.
        let border_rect = self.border_rect();
        // Changed for Sanderling: the area to stay in is not always that of the parent.
        let mut border_rect_in_boundary = border_rect
            .translate(containing_block_rect.origin - containing_block.sticky_rect.origin);
        let mut padding = PhysicalSides::<Au>::default();
        let computed_margin = style.physical_margin();
        let parent_scroll_node = stacking_context_tree
            .paint_info
            .scroll_tree
            .get_node(parent_scroll_node_id);
        let sticky_offset_boundary = match parent_scroll_node.info {
            SpatialTreeNodeInfo::Scroll(ref scrollable_node_info)
                if containing_block.established_scroll_frame =>
            {
                // The area that can be scrolled to starts and ends at the edges of the padding.
                let padding_box = containing_block.path_boxes().padding;
                padding = PhysicalSides::new(
                    containing_block_rect.min_y() - Au::from_f32_px(padding_box.min.y),
                    Au::from_f32_px(padding_box.max.x) - containing_block_rect.max_x(),
                    Au::from_f32_px(padding_box.max.y) - containing_block_rect.max_y(),
                    containing_block_rect.min_x() - Au::from_f32_px(padding_box.min.x),
                );
                let content_rect = &scrollable_node_info.content_rect;
                // It starts further away if it can be scrolled upwards or to the left.
                border_rect_in_boundary = border_rect.translate(PhysicalVec::new(
                    Au::from_f32_px(padding_box.min.x - content_rect.min.x),
                    Au::from_f32_px(padding_box.min.y - content_rect.min.y),
                ));
                &PhysicalRect::new(
                    PhysicalPoint::new(
                        Au::from_f32_px(content_rect.min.x),
                        Au::from_f32_px(content_rect.min.y),
                    ),
                    PhysicalSize::new(
                        Au::from_f32_px(content_rect.max.x - content_rect.min.x),
                        Au::from_f32_px(content_rect.max.y - content_rect.min.y),
                    ),
                )
            },
            _ => &containing_block.sticky_rect,
        };
        // Signed distance between each side of the border box to the corresponding side of the
        // containing block.
        let distance_from_border_box_to_cb = PhysicalSides::new(
            border_rect_in_boundary.min_y(),
            sticky_offset_boundary.width() - padding.horizontal() - border_rect_in_boundary.max_x(),
            sticky_offset_boundary.height() - padding.vertical() - border_rect_in_boundary.max_y(),
            border_rect_in_boundary.min_x(),
        );
        // Shrinks the signed distance by the margin, producing a limit on how much we can shift
        // the sticky positioned box without forcing the margin to move outside of the containing
        // block.
        let offset_bound = |distance, used_margin, computed_margin: LengthPercentageOrAuto| {
            let used_margin = if computed_margin.is_auto() {
                Au::zero()
            } else {
                used_margin
            };
            Au::zero().max(distance - used_margin).to_f32_px()
        };

        // This is the minimum negative offset and then the maximum positive offset. We specify
        // all sides, but they will have no effect if the corresponding inset property is `auto`.
        let vertical_offset_bounds = wr::StickyOffsetBounds::new(
            -offset_bound(
                distance_from_border_box_to_cb.top,
                self.margin().top,
                computed_margin.top,
            ),
            offset_bound(
                distance_from_border_box_to_cb.bottom,
                self.margin().bottom,
                computed_margin.bottom,
            ),
        );
        let horizontal_offset_bounds = wr::StickyOffsetBounds::new(
            -offset_bound(
                distance_from_border_box_to_cb.left,
                self.margin().left,
                computed_margin.left,
            ),
            offset_bound(
                distance_from_border_box_to_cb.right,
                self.margin().right,
                computed_margin.right,
            ),
        );

        let frame_rect = border_rect
            .translate(containing_block_rect.origin.to_vector())
            .to_webrender();

        // Sanderling: if the box does not fit between two of the insets, the one at its end gives way.
        // <https://drafts.csswg.org/css-position-3/#stickypos-insets>
        let mut offsets = offsets;
        let size = border_rect.size;
        let (starts_left, starts_above) = containing_block.starts_at;
        let give_way = |start: AuOrAuto, end: &mut AuOrAuto, view: f32, size: Au| {
            if let (AuOrAuto::LengthPercentage(start), AuOrAuto::LengthPercentage(inset)) =
                (start, &mut *end)
            {
                *inset = (*inset).min(Au::from_f32_px(view) - start - size);
            }
        };
        let (width, height) = (
            scroll_frame_size_for_resolve.width,
            scroll_frame_size_for_resolve.height,
        );
        match starts_left {
            true => give_way(offsets.left, &mut offsets.right, width, size.width),
            false => give_way(offsets.right, &mut offsets.left, width, size.width),
        }
        match starts_above {
            true => give_way(offsets.top, &mut offsets.bottom, height, size.height),
            false => give_way(offsets.bottom, &mut offsets.top, height, size.height),
        }

        // These are the "margins" between the scrollport and |frame_rect|. They are not the same
        // as CSS margins.
        let margins = SideOffsets2D::new(
            offsets.top.non_auto().map(|v| v.to_f32_px()),
            offsets.right.non_auto().map(|v| v.to_f32_px()),
            offsets.bottom.non_auto().map(|v| v.to_f32_px()),
            offsets.left.non_auto().map(|v| v.to_f32_px()),
        );

        let sticky_node_id = stacking_context_tree.define_sticky_frame(
            parent_scroll_node_id,
            frame_rect,
            margins,
            vertical_offset_bounds,
            horizontal_offset_bounds,
        );

        Some(sticky_node_id)
    }
}

impl BoxFragment {
    /// Optionally returns the data for building a transform reference frame, without yet
    /// building it.
    fn transform_reference_frame_data_if_necessary(
        &self,
        containing_block: &ContainingBlock,
    ) -> Option<ReferenceFrameData> {
        if !self.style().has_effective_transform(self.base.flags) {
            return None;
        }

        let relative_border_rect = self.border_rect();
        let border_rect = relative_border_rect.translate(containing_block.rect.origin.to_vector());
        let boxes = match self.style().get_box().offset_path {
            OffsetPath::None => None,
            _ => Some(containing_block.path_boxes()),
        };
        let transform = self.calculate_transform_matrix(&border_rect, boxes.as_ref())?;
        Some(ReferenceFrameData {
            origin: border_rect.origin,
            transform,
            kind: wr::ReferenceFrameKind::Transform {
                is_2d_scale_translation: false,
                should_snap: false,
                // WebRender ignores this value, so it doesn't matter what it is set to.
                paired_with_perspective: false,
            },
        })
    }

    /// Returns the 4D matrix representing this fragment's transform.
    pub fn calculate_transform_matrix(
        &self,
        border_rect: &Rect<Au, CSSPixel>,
        path_boxes: Option<&PathBoxes>,
    ) -> Option<LayoutTransform> {
        let style = self.style();
        let list = &style.get_box().transform;
        // Changed for Sanderling: `transform-box`. For boxes of CSS there are only two of them.
        let (offset, reference) = match style.get_box().transform_box {
            TransformBox::ContentBox | TransformBox::FillBox => {
                let content = self.content_rect();
                let offset = content.origin - self.border_rect().origin;
                (offset, Rect::new(border_rect.origin + offset, content.size))
            },
            _ => (Vector2D::zero(), *border_rect),
        };
        let length_rect = au_rect_to_length_rect(&reference);
        // https://drafts.csswg.org/css-transforms-2/#individual-transforms
        let rotate = match style.get_rotate() {
            GenericRotate::Rotate(angle) => (0., 0., 1., *angle),
            GenericRotate::Rotate3D(x, y, z, angle) => {
                // These are the raw, unormalized values from CSS, but euclid expects
                // rotation input to be normalized, so we must do that first.
                get_normalized_vector_and_angle(*x, *y, *z, *angle)
            },
            GenericRotate::None => (0., 0., 1., Angle::zero()),
        };
        let scale = match style.get_scale() {
            GenericScale::Scale(sx, sy, sz) => (*sx, *sy, *sz),
            GenericScale::None => (1., 1., 1.),
        };
        let translation = match style.get_translate() {
            GenericTranslate::Translate(x, y, z) => LayoutTransform::translation(
                x.resolve(length_rect.size.width).px(),
                y.resolve(length_rect.size.height).px(),
                z.px(),
            ),
            GenericTranslate::None => LayoutTransform::identity(),
        };

        let angle = euclid::Angle::radians(rotate.3.radians());
        let transform_base = list
            .to_transform_3d_matrix(Some(&length_rect.to_untyped()))
            .ok()?;
        let transform_origin = &style.get_box().transform_origin;
        let transform_origin_x = transform_origin
            .horizontal
            .to_used_value(reference.size.width)
            .to_f32_px() +
            offset.x.to_f32_px();
        let transform_origin_y = transform_origin
            .vertical
            .to_used_value(reference.size.height)
            .to_f32_px() +
            offset.y.to_f32_px();
        let transform_origin_z = transform_origin.depth.px();

        // Changed for Sanderling: boxes on a path, and Servo turned them before it scaled them.
        let mut transform = LayoutTransform::from_untyped(&transform_base.0);
        let origin = LayoutPoint::new(transform_origin_x, transform_origin_y);
        if let Some(along_path) = motion::transform(&style, border_rect, origin, path_boxes) {
            transform = transform.then(&along_path);
        }
        let transform = transform
            .then_scale(scale.0, scale.1, scale.2)
            .then_rotate(rotate.0, rotate.1, rotate.2, angle)
            .then(&translation);

        Some(transform.change_basis(transform_origin_x, transform_origin_y, transform_origin_z))
    }

    /// Returns the 4D matrix representing this fragment's perspective.
    pub fn calculate_perspective_matrix(
        &self,
        border_rect: &Rect<Au, CSSPixel>,
    ) -> Option<LayoutTransform> {
        let style = self.style();
        match style.get_box().perspective {
            Perspective::Length(length) => {
                let perspective_origin = &style.get_box().perspective_origin;
                let perspective_origin = LayoutPoint::new(
                    perspective_origin
                        .horizontal
                        .percentage_relative_to(border_rect.size.width.into())
                        .px(),
                    perspective_origin
                        .vertical
                        .percentage_relative_to(border_rect.size.height.into())
                        .px(),
                );

                let perspective_matrix = LayoutTransform::from_untyped(
                    &transform::create_perspective_matrix(length.px()),
                );

                Some(perspective_matrix.change_basis(
                    perspective_origin.x,
                    perspective_origin.y,
                    0.0,
                ))
            },
            Perspective::None => None,
        }
    }

    fn clear_stacking_context_tree_traversal_data_recursively(&self) {
        fn clear_stacking_context_tree_traversal_data_on_fragments(fragments: &[Fragment]) {
            for fragment in fragments.iter() {
                match fragment {
                    Fragment::LayoutRoot(layout_root_fragment) => layout_root_fragment
                        .inner_box_fragment()
                        .clear_stacking_context_tree_traversal_data_recursively(),
                    Fragment::Box(box_fragment) | Fragment::Float(box_fragment) => {
                        box_fragment.clear_stacking_context_tree_traversal_data_recursively();
                    },
                    Fragment::Positioning(positioning_fragment) => {
                        positioning_fragment.spatial_tree_node.clear();
                        clear_stacking_context_tree_traversal_data_on_fragments(
                            &positioning_fragment.children,
                        );
                    },
                    _ => {},
                }
            }
        }

        self.spatial_tree_node.clear();
        self.clear_stacking_context_tree_traversal_data();
        clear_stacking_context_tree_traversal_data_on_fragments(&self.children);
    }
}

impl PositioningFragment {
    fn build_stacking_context_tree(
        &self,
        stacking_context_tree: &mut StackingContextTree,
        containing_block_info: &ContainingBlockInfo,
        stacking_context: &mut StackingContext,
        parent_info: &StackingContextParentInfo,
    ) {
        let containing_block = containing_block_info.for_non_absolute_descendants;
        let cumulative_origin =
            containing_block.rect.origin + containing_block.accumulated_reference_frame_offset;
        self.set_cumulative_parent_content_origin(
            cumulative_origin,
            stacking_context_tree.layout_generation,
        );
        self.spatial_tree_node
            .set(Some(containing_block.scroll_node_id));

        let rect = self
            .base
            .rect()
            .translate(containing_block.rect.origin.to_vector());
        let new_containing_block = containing_block.new_replacing_rect(&rect);
        let new_containing_block_info =
            containing_block_info.new_for_non_absolute_descendants(&new_containing_block);

        for child in &self.children {
            child.build_stacking_context_tree(
                stacking_context_tree,
                &new_containing_block_info,
                stacking_context,
                parent_info,
            );
        }
    }
}

pub(crate) struct TopLayerContents<'a>(&'a [OpaqueNode]);

impl<'a> TopLayerContents<'a> {
    pub(crate) fn new(top_layer_nodes: &'a [OpaqueNode]) -> Self {
        Self(top_layer_nodes)
    }

    fn position_key_inner(&self, fragment: &BoxFragment) -> Option<(usize, bool)> {
        let tag = fragment.base.tag?;
        Some((
            self.0
                .iter()
                .position(|opaque_node| *opaque_node == tag.node)?,
            // This causes backdrop pseudos to be sorted first in the stacking context tree.
            tag.pseudo_element_chain.primary != Some(PseudoElement::Backdrop),
        ))
    }

    /// Generate a key that can be used to sort the top layer contents into their render order.
    fn position_key(&self, fragment: &BoxFragment) -> (usize, bool) {
        self.position_key_inner(fragment)
            .unwrap_or((usize::MAX, true))
    }

    fn build_stacking_context(
        &self,
        fragment_tree: &FragmentTree,
        containing_block_info: &ContainingBlockManager<'_, ContainingBlock>,
        stacking_context_tree: &mut StackingContextTree,
        root_stacking_context: &mut StackingContext,
    ) {
        // From <https://drafts.csswg.org/css-position-4/#top-styling>:
        // > Every element rendered in the top layer, as well as its corresponding ::backdrop
        // > pseudo-element, are rendered with the following qualities:
        // > ...
        // > - It is rendered as an atomic unit as if it were a sibling of the document’s root.
        // > ...
        let mut top_layer_box_fragments = fragment_tree
            .root_fragments
            .iter()
            .filter_map(|fragment| {
                let box_fragment = fragment.retrieve_box_fragment()?;
                let in_top_layer = box_fragment
                    .ensure_style_flags()
                    .contains(BoxStyleFlags::IN_TOP_LAYER);
                in_top_layer.then(|| (self.position_key(&box_fragment), box_fragment))
            })
            .collect::<Vec<_>>();
        top_layer_box_fragments.sort_by_key(|(key, _)| *key);

        let first_top_layer_child = root_stacking_context.children.len();
        // Sanderling: the pictures of a view transition stay where they are when the page scrolls.
        let overlay = stacking_context_tree
            .captures
            .as_ref()
            .and_then(|captures| captures.overlay);
        let info_for_overlay = ContainingBlockInfo {
            for_non_absolute_descendants: containing_block_info.for_absolute_and_fixed_descendants,
            for_absolute_descendants: None,
            for_absolute_and_fixed_descendants: containing_block_info
                .for_absolute_and_fixed_descendants,
        };
        for (_, box_fragment) in top_layer_box_fragments {
            let is_overlay = overlay.is_some() &&
                box_fragment.base.tag.as_ref().map(|tag| tag.node) == overlay;
            box_fragment.build_stacking_context_tree(
                stacking_context_tree,
                match is_overlay {
                    true => &info_for_overlay,
                    false => containing_block_info,
                },
                root_stacking_context,
                &StackingContextParentInfo::default(),
            );
        }

        // The top layer paints above everything else regardless of `z-index`. Since the sort is
        // stable and the top layer elements are the added in order to the end of the list are
        // added last, they keep the correct order.
        for child in &mut root_stacking_context.children[first_top_layer_child..] {
            child.z_index = i32::MAX;
        }
    }
}

pub(crate) fn au_rect_to_length_rect(rect: &Rect<Au, CSSPixel>) -> Rect<Length, CSSPixel> {
    Rect::new(
        Point2D::new(rect.origin.x.into(), rect.origin.y.into()),
        Size2D::new(rect.size.width.into(), rect.size.height.into()),
    )
}
