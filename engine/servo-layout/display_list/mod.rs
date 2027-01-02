/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::ops::Range;
use std::cell::{OnceCell, RefCell};
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock};

use app_units::{AU_PER_PX, Au};
use clip::Clip;
pub(crate) use clip::{ClipId, outline_of_float, rounded_rect_of_shape};
use euclid::{Box2D, Point2D, Rect, Scale, SideOffsets2D, Size2D, UnknownUnit, Vector2D};
use fonts::{FontMetrics, ShapedTextSlice};
use gradient::WebRenderGradient;
use layout_api::{
    CaretPlace, ReflowStatistics, SvgFilters, TransitionCaptures, TransitionPicture,
};
use paint_api::display_list::{PaintDisplayListInfo, SpatialTreeNodeInfo};
use servo_arc::Arc as ServoArc;
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_base::id::{PipelineId, ScrollTreeNodeId};
use servo_base::text::{RangeAny, Utf32CodeUnits};
use servo_config::opts::{DiagnosticsLogging, DiagnosticsLoggingOption};
use servo_config::{pref, prefs};
use servo_url::ServoUrl;
use smallvec::{SmallVec, smallvec};
use style::Zero;
use style::color::{AbsoluteColor, ColorSpace};
use style::computed_values::background_blend_mode::SingleComputedValue as BackgroundBlendMode;
use style::computed_values::border_image_outset::T as BorderImageOutset;
use style::computed_values::mix_blend_mode::T as ComputedMixBlendMode;
use style::computed_values::pointer_events::T as PointerEvents;
use style::computed_values::text_decoration_style::T as ComputedTextDecorationStyle;
use style::computed_values::text_decoration_thickness::T as TextDecorationThickness;
use style::computed_values::text_decoration_skip_ink::T as TextDecorationSkipInk;
use style::dom::OpaqueNode;
use style::logical_geometry::WritingMode;
use style::properties::ComputedValues;
use style::properties::longhands::visibility::computed_value::T as Visibility;
use style::properties::style_structs::Border;
use style::selector_parser::PseudoElement;
use style::values::computed::basic_shape::ClipPath as ComputedClipPath;
use style::values::computed::{
    BorderImageSideWidth, BorderImageWidth, BorderStyle, Filter as ComputedFilter, LengthPercentage,
    NonNegativeLengthOrNumber, NumberOrPercentage, OutlineStyle,
};
use style::values::computed::effects::BoxShadow;
use style::values::generics::NonNegative;
use style::values::computed::Color;
use style::values::generics::color::ColorOrAuto;
use style::values::generics::rect::Rect as StyleRect;
use style::values::specified::svg::PaintOrder;
use style::values::specified::color::ColorSchemeFlags;
use style::values::specified::text::TextDecorationLine;
use style_traits::{CSSPixel as StyloCSSPixel, DevicePixel as StyloDevicePixel};
use webrender_api::units::{
    DeviceIntSize, DevicePixel, LayoutPixel, LayoutPoint, LayoutRect, LayoutSideOffsets, LayoutSize,
};
use webrender_api::{
    self as wr, BorderDetails, BorderRadius, BorderSide, BoxShadowClipMode, BuiltDisplayList,
    ClipChainId, ClipMode, ColorF, CommonItemProperties, ComplexClipRegion, GlyphInstance,
    MixBlendMode, NinePatchBorder, NinePatchBorderSource, NormalBorder, PrimitiveFlags,
    PropertyBinding, PropertyBindingKey, RasterSpace, SpatialId, StackingContextFlags,
    TransformStyle, units,
};
use wr::units::LayoutVector2D;

use crate::context::{ImageResolver, ResolvedImage};
use crate::display_list::background::BackgroundPainter;
use crate::display_list::conversions::FilterToWebRender;
pub(crate) use crate::display_list::conversions::ToWebRender;
use crate::display_list::paint_traversal::{
    PaintTraversal, PaintTraversalHandler, PaintTraversalScratch, TraversalState,
};
use crate::fades::{self, FadingFragment, Names};
use crate::fragment_tree::{
    BackgroundMode, BaseFragment, BoxFragment, BoxFragmentWithStyle, BoxStyleFlags,
    CumulativeContentRectCalculation, Fragment, FragmentFlags, FragmentStatus, FragmentTree,
    IFrameFragment, ImageFragment, PositioningFragment, SpecificLayoutInfo, Tag, TextFragment,
    goes_upwards,
};
use crate::moves::MovingNodes;
use crate::geom::{
    AuOrAuto, LengthPercentageOrAuto, PhysicalPoint, PhysicalRect, PhysicalSides, PhysicalSize,
};
use crate::replaced::NaturalSizes;
use crate::shapes::{CornerShapes, Outline};
use crate::style_ext::{BorderStyleColor, ComputedValuesExt};

mod background;
mod clip;
mod conversions;
mod gradient;
mod hit_test;
mod masks;
mod svg_filters;
mod paint_timing_handler;
mod paint_traversal;
mod painted_region;
mod scroll_bars;
mod scrolled_away;
mod stacking_context;
pub(crate) mod widgets;

pub(crate) use hit_test::{ClosestFragmentSearch, HitTest};
pub(crate) use masks::Masks;
pub(crate) use paint_timing_handler::{
    ContainerTimingRootChain, ContainerTimingRoots, PaintTimingHandler, PaintTimingTracking,
};
pub(crate) use scroll_bars::ScrollBarStyles;
use scroll_bars::{Scroller, scrollable_axes};
pub(crate) use scrolled_away::PaintedParts;
pub(crate) use stacking_context::*;

const INSERTION_POINT_LOGICAL_WIDTH: Au = Au(AU_PER_PX);

/// A color to use for the selection rectangle when the document isn't focused (does not
/// have system focus or its frame itself does not have focus).
///
/// TODO: This should eventually come from the system theme.
/// Sanderling: the color behind selected text and pictures while the page has the focus. Without a
/// style for `::selection`, that is the color from the browser's own style sheet (servo.css).
fn selection_color(selected_style: &ComputedValues) -> AbsoluteColor {
    if selected_style.pseudo() != Some(PseudoElement::Selection) {
        return AbsoluteColor::srgb_legacy(176, 214, 255, 1.0);
    }
    selected_style.resolve_color(&selected_style.get_background().background_color)
}

static UNFOCUSED_SELECTION_COLOR: LazyLock<AbsoluteColor> =
    LazyLock::new(|| AbsoluteColor::srgb_legacy(200, 200, 200, 1.0));

/// Sanderling: reusable scratch buffers persisted across display list builds on
/// [`crate::layout_impl::LayoutThread`] to avoid per-frame `Vec` allocations.
#[derive(Default)]
pub(crate) struct DisplayListScratch {
    pub(crate) clip_map: Vec<ClipChainId>,
    pub(crate) glyph_buffer: Vec<GlyphInstance>,
    pub(crate) painted_frames: Vec<(ScrollTreeNodeId, LayoutRect)>,
    pub(crate) traversal: PaintTraversalScratch,
}

pub(crate) struct DisplayListBuilder<'a> {
    /// The [`FragmentTree`] that we are building a display list for.
    fragment_tree: &'a FragmentTree,

    /// The current [`ScrollTreeNodeId`] for this [`DisplayListBuilder`]. This is
    /// necessary because some pieces of fragments as backgrounds with
    /// `background-attachment: fixed` need to not scroll while the rest of the fragment
    /// does.
    current_reference_frame_scroll_node_id: ScrollTreeNodeId,

    /// Sanderling: the space in which vertical text is painted as if it were horizontal, while
    /// that happens.
    turned_space: Option<SpatialId>,

    /// The [`wr::DisplayListBuilder`] for this Servo [`DisplayListBuilder`].
    pub webrender_display_list_builder: &'a mut wr::DisplayListBuilder,

    /// The [`PaintDisplayListInfo`] used to collect display list items and metadata.
    pub paint_info: &'a mut PaintDisplayListInfo,

    /// Data about the fragments that are highlighted by the inspector, if any.
    ///
    /// This data is collected during the traversal of the fragment tree and used
    /// to paint the highlight at the very end.
    inspector_highlight: Option<InspectorHighlight>,

    /// Whether or not the `<body>` element should be painted. This is false if the root `<html>`
    /// element inherits the `<body>`'s background to paint the page canvas background.
    /// See <https://drafts.csswg.org/css-backgrounds/#body-background>.
    paint_body_background: bool,

    /// A mapping from [`ClipId`] To WebRender [`ClipChainId`] used when building this WebRender
    /// display list.
    clip_map: &'a mut Vec<ClipChainId>,

    /// An [`ImageResolver`] to use during display list construction.
    image_resolver: Arc<ImageResolver>,

    /// The device pixel ratio used for this `Document`'s display list.
    device_pixel_ratio: Scale<f32, StyloCSSPixel, StyloDevicePixel>,

    /// Handler for all Paint Timings
    paint_timing_handler: &'a mut PaintTimingHandler,

    /// Statistics collected about the reflow, in order to write tests for incremental layout.
    reflow_statistics: &'a mut ReflowStatistics,

    /// Sanderling: whether LCP candidates need to be collected during this display list build.
    collect_lcp: bool,

    /// Whether the `container_timing_enabled` preference is enabled.
    container_timing_enabled: bool,

    /// Sanderling: active paint-timing tracking mask for this display list build.
    paint_timing_tracking: PaintTimingTracking,

    /// Sanderling: whether the `StackingContextTree` was reused after a repaint-only
    /// `repair_style` (so child `mix-blend-mode` flags must be checked via `BoxStyleFlags`).
    may_have_repaired_styles: bool,

    /// The background color used for the shell.
    shell_background_color: AbsoluteColor,

    /// Sanderling: whether the user prefers dark colors.
    prefers_dark: bool,

    /// Sanderling: what the page's `<meta name=color-scheme>` says.
    page_color_schemes: ColorSchemeFlags,

    /// Sanderling: the elements to name, and those named so far with their opacity.
    fading_names: &'a Names,
    /// Sanderling: which transforms get a name, see [`crate::moves`].
    moving_nodes: &'a MovingNodes,
    fading: &'a mut Vec<FadingFragment>,

    /// Sanderling: the masks that are drawn already.
    masks: &'a mut Masks,

    /// Whether or not the `WebView` this display list is being rendered for has system focus
    /// and is the focused frame in the frame tree.
    frame_focused: bool,

    /// Sanderling: Where to paint a caret that is not in a text.
    caret_place: Option<CaretPlace>,

    /// Glyphs of the text fragment being built, reused across fragments to avoid
    /// an allocation per fragment.
    glyph_buffer: &'a mut Vec<GlyphInstance>,

    /// Sanderling: where the frames are that have been painted so far.
    painted_frames: &'a mut Vec<(ScrollTreeNodeId, LayoutRect)>,

    /// Sanderling: what pages say about their scroll bars.
    scroll_bar_styles: &'a ScrollBarStyles<'a>,
    /// Sanderling: where scroll bars are that have been painted so far, on the page as it is
    /// scrolled now.
    covered_bars: Vec<LayoutRect>,
    /// Sanderling: how many stacking contexts and containers the current box is in.
    stacking_depth: usize,

    /// Sanderling: what is painted of long things that scroll, see [`scrolled_away`].
    near_parts: Vec<Option<LayoutRect>>,
    /// Sanderling: how many of the current stacking contexts have a filter.
    filters: usize,

    /// Sanderling: what is painted into pictures for a view transition.
    captures: Option<Arc<TransitionCaptures>>,

    /// Sanderling: the `<filter>` elements of the page that boxes refer to.
    svg_filters: SvgFilters,
    /// Sanderling: the pictures that take the places of what they show.
    pictures: Vec<PlacedPicture>,
    /// Sanderling: whether the page is being painted into a picture.
    is_in_page_picture: bool,
}

/// Sanderling: whether this is the element of `::view-transition`.
fn webrender_filters(
    filters: &[ComputedFilter],
    style: &ComputedValues,
    svg_filters: &SvgFilters,
    border_rect: impl FnOnce() -> units::LayoutRect,
) -> (Vec<wr::FilterOp>, Vec<wr::FilterData>) {
    if filters
        .iter()
        .any(|filter| matches!(filter, ComputedFilter::Url(_)))
    {
        // Without the element, the box is painted as it is.
        let graph = svg_filters::graph(filters, style, svg_filters, border_rect());
        return graph
            .map(|graph| (graph.ops, graph.datas))
            .unwrap_or_default();
    }
    let filters = filters
        .iter()
        .map(|filter| FilterToWebRender::to_webrender(filter, style))
        .collect();
    (filters, Vec::new())
}

fn is_overlay(captures: Option<&TransitionCaptures>, stacking_context: &StackingContext) -> bool {
    let Some(overlay) = captures.and_then(|captures| captures.overlay) else {
        return false;
    };
    stacking_context
        .fragment()
        .and_then(|fragment| fragment.base.tag.as_ref())
        .is_some_and(|tag| tag.node == overlay && tag.pseudo_element_chain.is_empty())
}

fn layout_rect(rect: Rect<f32, StyloCSSPixel>) -> LayoutRect {
    rect.to_box2d().cast_unit()
}

/// Sanderling: see [`TransitionCaptures::shows_pictures`].
struct PlacedPicture {
    key: wr::ImageKey,
    area: LayoutRect,
    spatial_id: SpatialId,
    clip_chain_id: ClipChainId,
}

struct InspectorHighlight {
    /// The node that should be highlighted
    tag: Tag,

    /// Accumulates information about the fragments that belong to the highlighted node.
    ///
    /// This information is collected as the fragment tree is traversed to build the
    /// display list.
    state: Option<HighlightTraversalState>,
}

struct HighlightTraversalState {
    /// The smallest rectangle that fully encloses all fragments created by the highlighted
    /// dom node, if any.
    content_box: Rect<Au, StyloCSSPixel>,

    spatial_id: SpatialId,

    clip_chain_id: ClipChainId,

    /// When the highlighted fragment is a box fragment we remember the information
    /// needed to paint padding, border and margin areas.
    maybe_box_fragment: Option<Arc<BoxFragment>>,
}

impl InspectorHighlight {
    fn for_node(node: OpaqueNode) -> Self {
        Self {
            tag: Tag {
                node,
                // TODO: Support highlighting pseudo-elements.
                pseudo_element_chain: Default::default(),
            },
            state: None,
        }
    }
}

impl DisplayListBuilder<'_> {
    /// Sanderling: whether something with this style is drawn in dark colors.
    fn is_dark(&self, style: &ComputedValues) -> bool {
        let mut schemes = style.get_inherited_ui().color_scheme_bits();
        if schemes.is_empty() {
            schemes = self.page_color_schemes;
        }
        schemes.contains(ColorSchemeFlags::DARK) &&
            (self.prefers_dark || !schemes.contains(ColorSchemeFlags::LIGHT))
    }

    #[expect(clippy::too_many_arguments)]
    pub(crate) fn build(
        stacking_context_tree: &mut StackingContextTree,
        fragment_tree: &FragmentTree,
        image_resolver: Arc<ImageResolver>,
        device_pixel_ratio: Scale<f32, StyloCSSPixel, StyloDevicePixel>,
        highlighted_dom_node: Option<OpaqueNode>,
        debug: &DiagnosticsLogging,
        paint_timing_handler: &mut PaintTimingHandler,
        paint_timing_eligible: bool,
        halt_lcp: bool,
        reflow_statistics: &mut ReflowStatistics,
        frame_focused: bool,
        caret_place: Option<CaretPlace>,
        prefers_dark: bool,
        page_color_schemes: ColorSchemeFlags,
        fading_names: &Names,
        moving_nodes: &MovingNodes,
        fading: &mut Vec<FadingFragment>,
        masks: &mut Masks,
        // Sanderling: kept from frame to frame, as it makes room at once for as much as last time.
        // Otherwise a long list is copied many times while it grows.
        webrender_display_list_builder: &mut Option<wr::DisplayListBuilder>,
        painted_parts: &mut PaintedParts,
        is_page_whole: bool,
        scroll_bar_styles: &ScrollBarStyles<'_>,
        scratch: &mut DisplayListScratch,
    ) -> BuiltDisplayList {
        // Build the rest of the display list which inclues all of the WebRender primitives.
        let may_have_repaired_styles = stacking_context_tree.may_have_repaired_styles;
        let paint_info = &mut stacking_context_tree.paint_info;
        let pipeline_id = paint_info.pipeline_id;
        let webrender_display_list_builder = webrender_display_list_builder
            .get_or_insert_with(|| wr::DisplayListBuilder::new(pipeline_id));
        webrender_display_list_builder.begin();

        // `dump_serialized_display_list` doesn't actually print anything. It sets up
        // the display list for printing the serialized version when `finalize()` is called.
        // We need to call this before adding any display items so that they are printed
        // during `finalize()`.
        if debug.is_enabled(DiagnosticsLoggingOption::DisplayList) {
            webrender_display_list_builder.dump_serialized_display_list();
        }

        let shell_background_color = {
            let default_background_color = pref!(shell_background_color_rgba);
            AbsoluteColor::new(
                ColorSpace::Srgb,
                default_background_color[0] as f32,
                default_background_color[1] as f32,
                default_background_color[2] as f32,
                default_background_color[3] as f32,
            )
            .into_srgb_legacy()
        };

        let lcp_enabled = pref!(largest_contentful_paint_enabled);
        let container_timing_enabled = pref!(container_timing_enabled);
        let paint_timing_tracking = paint_timing_handler.tracking(
            paint_timing_eligible,
            halt_lcp,
            lcp_enabled,
            container_timing_enabled,
        );
        let collect_lcp = paint_timing_eligible && !halt_lcp && lcp_enabled;

        scratch.clip_map.clear();
        scratch
            .clip_map
            .reserve(stacking_context_tree.clip_store.clips.len());
        scratch.glyph_buffer.clear();
        scratch.painted_frames.clear();

        let _span = profile_traits::trace_span!("DisplayListBuilder::build").entered();
        let is_page_whole = is_page_whole || paint_info.viewport_details.is_paper;
        let near_parts = scrolled_away::near_parts(&paint_info.scroll_tree, is_page_whole);
        *painted_parts = PaintedParts::new(&paint_info.scroll_tree, &near_parts, is_page_whole);
        let mut builder = DisplayListBuilder {
            fragment_tree,
            current_reference_frame_scroll_node_id: paint_info.root_reference_frame_id,
            turned_space: None,
            webrender_display_list_builder,
            paint_info,
            inspector_highlight: highlighted_dom_node.map(InspectorHighlight::for_node),
            paint_body_background: true,
            clip_map: &mut scratch.clip_map,
            image_resolver,
            device_pixel_ratio,
            paint_timing_handler,
            reflow_statistics,
            collect_lcp,
            container_timing_enabled,
            paint_timing_tracking,
            may_have_repaired_styles,
            shell_background_color,
            prefers_dark,
            page_color_schemes,
            fading_names,
            moving_nodes,
            fading,
            masks,
            frame_focused,
            caret_place,
            glyph_buffer: &mut scratch.glyph_buffer,
            painted_frames: &mut scratch.painted_frames,
            scroll_bar_styles,
            covered_bars: Vec::new(),
            stacking_depth: 0,
            near_parts,
            filters: 0,
            captures: stacking_context_tree.captures.clone(),
            svg_filters: stacking_context_tree.svg_filters.clone(),
            pictures: Vec::new(),
            is_in_page_picture: false,
        };

        // Clear any caret color from previous display list constructions.
        builder.paint_info.caret_property_binding = None;
        builder.paint_info.scroll_bars.clear();

        builder.add_all_spatial_nodes();

        for clip in stacking_context_tree.clip_store.clips.iter() {
            builder.add_clip_to_display_list(clip);
        }

        // Add a single hit test that covers the entire viewport, so that WebRender knows
        // which pipeline it hits when doing hit testing.
        let pipeline_id = builder.paint_info.pipeline_id;
        let viewport_size = builder.paint_info.viewport_details.size;
        let viewport_rect = LayoutRect::from_size(viewport_size.cast_unit());
        builder.wr().push_hit_test(
            viewport_rect,
            ClipChainId::INVALID,
            SpatialId::root_reference_frame(pipeline_id),
            PrimitiveFlags::default(),
            (0, 0), /* tag */
        );

        PaintTraversal::traverse_with_scratch(
            &stacking_context_tree.root_stacking_context,
            &mut builder,
            &mut scratch.traversal,
        );
        // They are in the picture of the page otherwise.
        if builder
            .captures
            .as_ref()
            .is_none_or(|captures| captures.root.is_none())
        {
            builder.push_page_scroll_bars();
        }
        builder.paint_dom_inspector_highlight();

        webrender_display_list_builder.end().1
    }

    #[inline]
    fn needs_paint_timing_work(&self) -> bool {
        !self.paint_timing_tracking.is_empty()
    }

    fn wr(&mut self) -> &mut wr::DisplayListBuilder {
        self.webrender_display_list_builder
    }

    /// Sanderling: the name that the opacity of an element has if it fades.
    fn fading_key(fragment: &BoxFragment) -> Option<u64> {
        fragment
            .base
            .tag
            .filter(|tag| tag.pseudo_element_chain.secondary.is_none())
            .and_then(|tag| fades::key(tag.node, tag.pseudo_element_chain.primary.as_ref()))
    }

    /// Sanderling: names the opacity of an element that fades, see [`crate::fades`].
    fn opacity_binding(
        &mut self,
        fragment: &Arc<BoxFragment>,
        stacking_context: &StackingContext,
        opacity: f32,
    ) -> wr::PropertyBinding<f32> {
        let key = Self::fading_key(fragment).filter(|key| self.fading_names.contains(*key));
        let Some(key) = key else {
            return opacity.into();
        };
        self.fading.push(FadingFragment {
            key,
            fragment: fragment.clone(),
            has_positioned_descendants: !stacking_context.children.is_empty(),
        });
        wr::PropertyBinding::Binding(wr::PropertyBindingKey::new(key), opacity)
    }

    fn pipeline_id(&self) -> wr::PipelineId {
        self.paint_info.pipeline_id
    }

    /// Sanderling: Paints the caret of editable content next to an element or in an empty one.
    /// Servo only has carets in texts.
    fn build_caret_beside_text(&mut self, state: &TraversalState, fragment: &Arc<BoxFragment>) {
        let Some(place) = self.caret_place else {
            return;
        };
        if !self.frame_focused ||
            fragment.base.tag.is_none_or(|tag| {
                tag.node != place.node() || !tag.pseudo_element_chain.is_empty()
            })
        {
            return;
        }

        let style = fragment.style();
        let text_height = Au::from(style.get_font().font_size.computed_size()).scale_by(1.2);
        let area = match place {
            CaretPlace::Inside(..) => fragment.content_rect(),
            CaretPlace::Before(..) | CaretPlace::After(..) => fragment.border_rect(),
        };
        let x = match place {
            CaretPlace::After(..) => area.max_x(),
            _ => area.min_x(),
        };
        let height = match place {
            CaretPlace::Inside(..) => text_height,
            _ if area.height() <= Au::zero() => text_height,
            _ => area.height(),
        };
        let rect = Rect::new(
            Point2D::new(x, area.min_y()),
            Size2D::new(INSERTION_POINT_LOGICAL_WIDTH, height),
        )
        .translate(state.origin.to_vector());
        self.push_caret(state, rect, &style);
        // An inline element that is broken into several lines has several fragments.
        self.caret_place = None;
    }

    fn push_caret(
        &mut self,
        state: &TraversalState,
        rect: PhysicalRect<Au>,
        style: &ComputedValues,
    ) {
        let rect = rect.to_webrender();
        let color = rgba(match style.get_caret_color().0 {
            ColorOrAuto::Color(ref caret_color) => style.resolve_color(caret_color),
            ColorOrAuto::Auto => *style.get_color(),
        });
        let common = self.common_properties(state, rect, style);
        let property_binding = if prefs::get().editing_caret_blink_time().is_some() {
            // It's okay to always use the same property binding key for this pipeline, as
            // there is currently only a single thing that animates in this way (the caret).
            // This code should be updated if we ever add more paint-side animations.
            let pipeline_id: PipelineId = self.paint_info.pipeline_id.into();
            let property_binding_key = PropertyBindingKey::new(pipeline_id.into());
            self.paint_info.caret_property_binding = Some((property_binding_key, color));
            PropertyBinding::Binding(property_binding_key, color)
        } else {
            PropertyBinding::Value(color)
        };
        self.wr()
            .push_rect_with_animation(&common, rect, property_binding);
    }

    fn mark_is_paintable(&mut self) {
        self.paint_timing_handler.mark_document_is_paintable();
    }

    fn mark_is_contentful(&mut self) {
        self.paint_timing_handler.mark_document_is_contentful();
    }

    fn spatial_id(&self, id: ScrollTreeNodeId) -> SpatialId {
        self.paint_info.scroll_tree.webrender_id(id)
    }

    fn clip_chain_id(&self, id: ClipId) -> ClipChainId {
        match id {
            ClipId::INVALID => ClipChainId::INVALID,
            _ => *self
                .clip_map
                .get(id.0)
                .expect("Should never try to get clip before adding it to WebRender display list"),
        }
    }

    pub(crate) fn add_all_spatial_nodes(&mut self) {
        // Sanderling: populate `webrender_id` in-place directly on `scroll_tree.nodes`,
        // avoiding taking the tree, allocating a temporary `mapping` Vec, and a second loop.
        let pipeline_id = self.pipeline_id();
        let nodes = &mut self.paint_info.scroll_tree.nodes;
        nodes[0].webrender_id = Some(SpatialId::root_reference_frame(pipeline_id));
        nodes[1].webrender_id = Some(SpatialId::root_scroll_node(pipeline_id));

        for index in 2..nodes.len() {
            let parent_scroll_node_id = nodes[index]
                .parent
                .expect("Should have already added root reference frame");
            let parent_spatial_node_id = nodes[parent_scroll_node_id.index]
                .webrender_id
                .expect("Should add spatial nodes to display list in order");

            let spatial_id = match &nodes[index].info {
                SpatialTreeNodeInfo::ReferenceFrame(info) => {
                    let (transform, kind) = self.moving_nodes.describe(
                        pipeline_id.into(),
                        index,
                        *info.transform.to_transform(),
                        info.kind,
                    );
                    let spatial_id = self.webrender_display_list_builder.push_reference_frame(
                        info.origin,
                        parent_spatial_node_id,
                        info.transform_style,
                        transform,
                        kind,
                    );
                    self.webrender_display_list_builder.pop_reference_frame();
                    spatial_id
                },
                SpatialTreeNodeInfo::Scroll(info) => {
                    self.webrender_display_list_builder.define_scroll_frame(
                        parent_spatial_node_id,
                        info.external_id,
                        info.content_rect,
                        info.clip_rect,
                        LayoutVector2D::zero(), /* external_scroll_offset */
                        0,                      /* scroll_offset_generation */
                        wr::HasScrollLinkedEffect::No,
                    )
                },
                SpatialTreeNodeInfo::Sticky(info) => {
                    self.webrender_display_list_builder.define_sticky_frame(
                        parent_spatial_node_id,
                        info.frame_rect,
                        info.margins,
                        info.vertical_offset_bounds,
                        info.horizontal_offset_bounds,
                        LayoutVector2D::zero(), /* previously_applied_offset */
                        None,                   /* transform */
                    )
                },
            };
            nodes[index].webrender_id = Some(spatial_id);
        }
    }

    /// Sanderling: define a WebRender clip chain for `clip` without pushing onto `clip_map`.
    fn define_clip_chain_for_clip(&mut self, clip: &Clip) -> ClipChainId {
        let spatial_id = self.spatial_id(clip.parent_scroll_node_id);
        // WebRender has two different ways of expressing "no clip." ClipChainId::INVALID should be
        // used for primitives, but `None` is used for stacking contexts and clip chains. We convert
        // to the `Option<ClipChainId>` representation here. Just passing Some(ClipChainId::INVALID)
        // leads to a crash.
        let parent_clip_chain_id = match self.clip_chain_id(clip.parent_clip_id) {
            ClipChainId::INVALID => None,
            parent => Some(parent),
        };
        if let Some(masked_box) = &clip.mask {
            let new_clip_ids = self.define_mask_clips(masked_box, spatial_id);
            self.wr()
                .define_clip_chain(parent_clip_chain_id, new_clip_ids)
        } else {
            let clip_id = if let Some(outline) = &clip.outline {
                self.define_outline_clip(outline, spatial_id)
            } else if clip.radii.is_zero() {
                self.wr().define_clip_rect(spatial_id, clip.rect)
            } else {
                self.wr().define_clip_rounded_rect(
                    spatial_id,
                    ComplexClipRegion {
                        rect: clip.rect,
                        radii: clip.radii,
                        mode: ClipMode::Clip,
                    },
                )
            };
            self.wr().define_clip_chain(parent_clip_chain_id, [clip_id])
        }
    }

    /// Add the given [`Clip`] from the `StackingContextTree` to the WebRender display list
    /// and record its [`ClipChainId`] in `clip_map`.
    pub(crate) fn add_clip_to_display_list(&mut self, clip: &Clip) -> ClipChainId {
        assert_eq!(
            clip.id.0,
            self.clip_map.len(),
            "Clips should be added in order"
        );
        let clip_chain_id = self.define_clip_chain_for_clip(clip);
        self.clip_map.push(clip_chain_id);
        clip_chain_id
    }

    /// Add a transient clip directly to the WebRender display list without polluting `clip_map`.
    fn maybe_create_clip(
        &mut self,
        state: &TraversalState,
        radii: wr::BorderRadius,
        rect: units::LayoutRect,
        force_clip_creation: bool,
    ) -> Option<ClipChainId> {
        if radii.is_zero() && !force_clip_creation {
            return None;
        }

        let spatial_id = self.spatial_id(state.spatial_id);
        let clip_id = if radii.is_zero() {
            self.wr().define_clip_rect(spatial_id, rect)
        } else {
            self.wr().define_clip_rounded_rect(
                spatial_id,
                ComplexClipRegion {
                    rect,
                    radii,
                    mode: ClipMode::Clip,
                },
            )
        };
        let parent_clip_chain_id = match self.clip_chain_id(state.clip_id) {
            ClipChainId::INVALID => None,
            parent => Some(parent),
        };
        Some(self.wr().define_clip_chain(parent_clip_chain_id, [clip_id]))
    }

    /// Sanderling: a clip that cuts to all of these outlines, and to what cuts the contents of
    /// `state` with `within_parent`.
    fn clip_to_outlines(
        &mut self,
        state: &TraversalState,
        outlines: &[&Outline],
        within_parent: bool,
    ) -> ClipChainId {
        let spatial_id = self.spatial_id(state.spatial_id);
        let clips: SmallVec<[wr::ClipId; 2]> = outlines
            .iter()
            .map(|outline| self.define_outline_clip(outline, spatial_id))
            .collect();
        let parent = match self.clip_chain_id(state.clip_id) {
            ClipChainId::INVALID => None,
            parent => Some(parent).filter(|_| within_parent),
        };
        self.wr().define_clip_chain(parent, clips)
    }

    /// Sanderling: what comes now is painted into a picture, and only there.
    fn push_picture(&mut self, key: wr::ImageKey, area: LayoutRect, spatial_id: SpatialId) {
        self.wr().push_stacking_context(
            spatial_id,
            PrimitiveFlags::default(),
            None, // clip_chain_id
            TransformStyle::Flat,
            MixBlendMode::Normal,
            &[], // filters
            &[], // filter_datas
            wr::RasterSpace::Screen,
            StackingContextFlags::empty(),
            Some(wr::SnapshotInfo {
                key: wr::SnapshotImageKey(key),
                area,
                detached: true,
            }),
        );
    }

    fn shows_pictures(&self) -> bool {
        self.captures
            .as_ref()
            .is_some_and(|captures| captures.shows_pictures)
    }

    fn push_webrender_stacking_context_for_transform_if_necessary(
        &mut self,
        stacking_context: &StackingContext,
    ) -> bool {
        let StackingContextFragments::Fragment(fragment) = &stacking_context.fragment else {
            return false;
        };

        let style = fragment.style();
        let transform_style = style
            .used_transform_style(fragment.base.flags)
            .to_webrender();

        if !style.has_effective_transform_or_perspective(FragmentFlags::empty()) &&
            (transform_style == TransformStyle::Flat &&
                !stacking_context.participates_in_a_3d_rendering_context)
        {
            return false;
        }

        // WebRender has two different ways of expressing "no clip." ClipChainId::INVALID
        // should be used for primitives, but `None` is used for stacking contexts and
        // clip chains. We convert to the `Option<ClipChainId>` representation here. Just
        // passing Some(ClipChainId::INVALID) causes a panic.
        let clip_chain_id = match stacking_context.clip_id {
            ClipId::INVALID => None,
            clip_id => Some(self.clip_chain_id(clip_id)),
        };
        let spatial_id = self.spatial_id(stacking_context.scroll_tree_node_id);

        self.wr().push_stacking_context(
            spatial_id,
            style.webrender_primitive_flags(),
            clip_chain_id,
            transform_style,
            MixBlendMode::Normal,
            &[], // filters
            &[], // filter_datas
            wr::RasterSpace::Screen,
            StackingContextFlags::empty(),
            None, // snapshot
        );
        true
    }

    fn push_webrender_stacking_context_if_necessary(
        &mut self,
        stacking_context: &StackingContext,
    ) -> bool {
        if stacking_context.context_type == StackingContextType::StackingContainer {
            return false;
        }

        // Sanderling: O(1) blend-container check using `has_mix_blend_mode_child` unless
        // this tree was reused after a repaint-only `repair_style` (in which case check
        // cached `BoxStyleFlags::HAS_MIX_BLEND_MODE` without borrowing every child's style).
        let mut is_blend_container = if !self.may_have_repaired_styles {
            stacking_context.has_mix_blend_mode_child
        } else {
            stacking_context.children.iter().any(|child| {
                child.fragment().is_some_and(|fragment| {
                    fragment
                        .ensure_style_flags()
                        .contains(BoxStyleFlags::HAS_MIX_BLEND_MODE)
                })
            })
        };

        let mix_blend_mode;
        let mut filters: Vec<_>;
        let filter_datas;
        let mut stacking_context_flags = StackingContextFlags::empty();
        match &stacking_context.fragment {
            StackingContextFragments::Fragment(fragment) => {
                let style = fragment.style();
                let effects = style.get_effects();

                // Sanderling: a picture is blended by the group that shows it.
                mix_blend_mode = match stacking_context.capture {
                    Some(_) => MixBlendMode::Normal,
                    None => effects.mix_blend_mode.to_webrender(),
                };

                // Do not create another blend container stacking context started by the root
                // element, because the root background is painted above of it (at the root
                // stacking context, which sits above the root fragment).
                //
                // TODO: Would it be cleaner to paint the root background at the root fragment
                // instead of the root stacking context?
                is_blend_container &= !fragment.base.flags.contains(FragmentFlags::IS_ROOT_ELEMENT);

                // WebRender only uses the stacking context to apply certain effects. If we don't
                // actually need to create a stacking context, just avoid creating one.
                if !is_blend_container &&
                    effects.filter.0.is_empty() &&
                    effects.backdrop_filter.0.is_empty() &&
                    effects.opacity == 1.0 &&
                    effects.mix_blend_mode == ComputedMixBlendMode::Normal &&
                    style.get_svg().clip_path == ComputedClipPath::None &&
                    !style.has_mask()
                {
                    return false;
                }

                // Create the filter pipeline.
                (filters, filter_datas) =
                    webrender_filters(&effects.filter.0, &style, &self.svg_filters, || {
                        fragment
                            .border_rect()
                            .translate(stacking_context.containing_block_origin.to_vector())
                            .to_webrender()
                    });
                if effects.opacity != 1.0 {
                    filters.push(wr::FilterOp::Opacity(
                        self.opacity_binding(fragment, stacking_context, effects.opacity),
                        effects.opacity,
                    ));
                }
            },
            // WebRender only needs a stacking context at the root when the root stacking
            // context itself is a blend container.
            StackingContextFragments::Root if is_blend_container => {
                mix_blend_mode = MixBlendMode::Normal;
                filters = Vec::new();
                filter_datas = Vec::new();
            },
            _ => return false,
        };

        if is_blend_container {
            stacking_context_flags.insert(StackingContextFlags::IS_BLEND_CONTAINER);
        }

        // WebRender has two different ways of expressing "no clip." ClipChainId::INVALID
        // should be used for primitives, but `None` is used for stacking contexts and
        // clip chains. We convert to the `Option<ClipChainId>` representation here. Just
        // passing Some(ClipChainId::INVALID) causes a panic.
        let clip_chain_id = match stacking_context.clip_id {
            ClipId::INVALID => None,
            clip_id => Some(self.clip_chain_id(clip_id)),
        };
        let spatial_id = self.spatial_id(stacking_context.scroll_tree_node_id);

        self.wr().push_stacking_context(
            spatial_id,
            PrimitiveFlags::default(),
            clip_chain_id,
            TransformStyle::Flat,
            mix_blend_mode,
            &filters,
            &filter_datas,
            wr::RasterSpace::Screen,
            stacking_context_flags,
            None, // snapshot
        );

        true
    }

    fn common_properties(
        &self,
        state: &TraversalState,
        clip_rect: units::LayoutRect,
        style: &ComputedValues,
    ) -> wr::CommonItemProperties {
        // TODO(mrobinson): We should take advantage of this field to pass hit testing
        // information. This will allow us to avoid creating hit testing display items
        // for fragments that paint their entire border rectangle.
        wr::CommonItemProperties {
            clip_rect,
            spatial_id: self
                .turned_space
                .unwrap_or_else(|| self.spatial_id(state.spatial_id)),
            clip_chain_id: self.clip_chain_id(state.clip_id),
            flags: style.webrender_primitive_flags(),
        }
    }

    /// Sanderling: whether [`Self::cover_frames`] can have something to do.
    #[inline]
    fn has_something_to_cover(&self) -> bool {
        !self.painted_frames.is_empty() || !self.covered_bars.is_empty()
    }

    /// Sanderling: Tells the painter that the mouse finds this before the frames below it.
    /// Otherwise a frame gets all input inside its box, even if it lies behind something else, as
    /// the one that Google Maps puts behind each map.
    fn cover_frames(&mut self, state: &TraversalState, rect: LayoutRect, style: &ComputedValues) {
        // The usual page has no frames, or none near this. Things in different scroll nodes can
        // move over each other without a new display list.
        let may_cover = self
            .painted_frames
            .iter()
            .any(|(spatial_id, frame)| *spatial_id != state.spatial_id || frame.intersects(&rect));
        if (may_cover || self.covers_scroll_bar(state, rect)) &&
            style.get_inherited_ui().pointer_events != PointerEvents::None {
            self.push_hit_test(state, rect, style);
        }
    }

    /// Sanderling: the same for scroll bars, which the painter also finds by itself. Only what has a
    /// position can lie on top of one, such as a menu.
    fn covers_scroll_bar(&self, state: &TraversalState, rect: LayoutRect) -> bool {
        if self.covered_bars.is_empty() || self.stacking_depth < 2 {
            return false;
        }
        let tree = &self.paint_info.scroll_tree;
        let origin = tree.reference_frame_offset(state.spatial_id);
        tree.cumulative_node_to_root_transform(state.spatial_id)
            .to_transform()
            .outer_transformed_box2d(&rect.translate(origin.to_vector()))
            .is_none_or(|rect| self.covered_bars.iter().any(|bar| bar.intersects(&rect)))
    }

    fn push_hit_test(&mut self, state: &TraversalState, rect: LayoutRect, style: &ComputedValues) {
        let external_scroll_node_id = self
            .paint_info
            .external_scroll_id_for_scroll_tree_node(state.spatial_id);
        let common = self.common_properties(state, rect, style);
        self.wr().push_hit_test(
            common.clip_rect,
            common.clip_chain_id,
            common.spatial_id,
            common.flags,
            (external_scroll_node_id.0, 0), /* tag */
        );
    }

    /// Draw highlights around the node that is currently hovered in the devtools.
    fn paint_dom_inspector_highlight(&mut self) {
        let Some(highlight) = self
            .inspector_highlight
            .take()
            .and_then(|highlight| highlight.state)
        else {
            return;
        };

        const CONTENT_BOX_HIGHLIGHT_COLOR: webrender_api::ColorF = webrender_api::ColorF {
            r: 0.23,
            g: 0.7,
            b: 0.87,
            a: 0.5,
        };

        const PADDING_BOX_HIGHLIGHT_COLOR: webrender_api::ColorF = webrender_api::ColorF {
            r: 0.49,
            g: 0.3,
            b: 0.7,
            a: 0.5,
        };

        const BORDER_BOX_HIGHLIGHT_COLOR: webrender_api::ColorF = webrender_api::ColorF {
            r: 0.2,
            g: 0.2,
            b: 0.2,
            a: 0.5,
        };

        const MARGIN_BOX_HIGHLIGHT_COLOR: webrender_api::ColorF = webrender_api::ColorF {
            r: 1.,
            g: 0.93,
            b: 0.,
            a: 0.5,
        };

        // Highlight content box
        let content_box = highlight.content_box.to_webrender();
        let properties = wr::CommonItemProperties {
            clip_rect: content_box,
            spatial_id: highlight.spatial_id,
            clip_chain_id: highlight.clip_chain_id,
            flags: wr::PrimitiveFlags::default(),
        };

        self.wr()
            .push_rect(&properties, content_box, CONTENT_BOX_HIGHLIGHT_COLOR);

        // Highlight margin, border and padding
        if let Some(box_fragment) = highlight.maybe_box_fragment {
            let mut paint_highlight =
                |color: webrender_api::ColorF,
                 fragment_relative_bounds: PhysicalRect<Au>,
                 widths: webrender_api::units::LayoutSideOffsets| {
                    if widths.is_zero() {
                        return;
                    }

                    let bounds = box_fragment
                        .offset_by_cumulative_content_offset(
                            &fragment_relative_bounds,
                            CumulativeContentRectCalculation::AlreadyDoneWithStackingContextTree,
                        )
                        .to_webrender();

                    // We paint each highlighted area as if it was a border for simplicity
                    let border_style = wr::BorderSide {
                        color,
                        style: wr::BorderStyle::Solid,
                    };

                    let details = wr::BorderDetails::Normal(wr::NormalBorder {
                        top: border_style,
                        right: border_style,
                        bottom: border_style,
                        left: border_style,
                        radius: webrender_api::BorderRadius::default(),
                        do_aa: true,
                    });

                    let common = wr::CommonItemProperties {
                        clip_rect: bounds,
                        spatial_id: highlight.spatial_id,
                        clip_chain_id: highlight.clip_chain_id,
                        flags: wr::PrimitiveFlags::default(),
                    };
                    self.wr().push_border(&common, bounds, widths, details)
                };

            paint_highlight(
                PADDING_BOX_HIGHLIGHT_COLOR,
                box_fragment.padding_rect(),
                box_fragment.padding().to_webrender(),
            );
            paint_highlight(
                BORDER_BOX_HIGHLIGHT_COLOR,
                box_fragment.border_rect(),
                box_fragment.border().to_webrender(),
            );
            paint_highlight(
                MARGIN_BOX_HIGHLIGHT_COLOR,
                box_fragment.margin_rect(),
                box_fragment.margin().to_webrender(),
            );
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn collect_image_record(
        &mut self,
        state: &TraversalState,
        bounds: LayoutRect,
        clip_rect: LayoutRect,
        tag: Option<Tag>,
        url: Option<ServoUrl>,
        natural_width: Option<Au>,
        natural_height: Option<Au>,
        load_time: Option<CrossProcessInstant>,
    ) {
        if !self.collect_lcp {
            return;
        }

        let transform = self
            .paint_info
            .scroll_tree
            .cumulative_node_to_root_transform(state.spatial_id);

        self.paint_timing_handler.append_image_record(
            tag,
            bounds,
            clip_rect,
            transform,
            url,
            natural_width,
            natural_height,
            load_time,
        );
    }

    /// Accumulate a fragment painted by the element with the given `tag` into the
    /// Container Timing state of each of the enclosing `container_timing_roots`.
    #[expect(clippy::too_many_arguments)]
    fn collect_container_timing_record(
        &mut self,
        state: &TraversalState,
        container_timing_roots: &ContainerTimingRoots,
        tag: Option<Tag>,
        bounds: LayoutRect,
        clip_rect: LayoutRect,
        natural_width: Option<Au>,
        natural_height: Option<Au>,
    ) {
        if !self.container_timing_enabled {
            return;
        }
        let Some(container_timing_roots) = container_timing_roots else {
            return;
        };

        // Like LCP collection, we skip if there's no containing element tag.
        let Some(tag) = tag else {
            return;
        };

        let transform = self
            .paint_info
            .scroll_tree
            .cumulative_node_to_root_transform(state.spatial_id);

        self.paint_timing_handler.update_container_timing(
            container_timing_roots,
            tag.node,
            bounds,
            clip_rect,
            transform,
            natural_width,
            natural_height,
        );
    }

    fn visit_stacking_context_reference_frame_info(
        &mut self,
        stacking_context: &StackingContext,
    ) -> (usize, Option<ScrollTreeNodeId>) {
        let Some(reference_frame_info) = &stacking_context.reference_frame_info else {
            return (0, None);
        };

        // Note: Reference frames always establish a stacking context, so it is fine to check if
        // this stacking context establishes a reference frame as well. We don't need to check
        // every fragment.
        let old_reference_frame_spatial_id = std::mem::replace(
            &mut self.current_reference_frame_scroll_node_id,
            stacking_context.scroll_tree_node_id,
        );

        if reference_frame_info.captured_clip_id == ClipId::INVALID {
            return (0, Some(old_reference_frame_spatial_id));
        }

        // Although there is nothing in the display list API that prevents it, WebRender
        // expects that reference frames that alter the coordinate space of their contents do
        // not propagate clips to those contents. In order to achieve this, push an extra
        // stacking context here that only specifies a clip. This stacking context will contain
        // all of the contents of the reference frame, but because it is added in the parent
        // spatial node, it has the coordinate space of the reference frame parent. In addition
        // to this, reference frames reset the base `ClipId` value for descendants to
        // `ClipId::INVALID` during stacking context tree construction.
        let clip_chain_id = Some(self.clip_chain_id(reference_frame_info.captured_clip_id));
        let spatial_id = self.spatial_id(reference_frame_info.parent_spatial_node_id);
        self.wr().push_stacking_context(
            spatial_id,
            PrimitiveFlags::default(),
            clip_chain_id,
            webrender_api::TransformStyle::Flat,
            webrender_api::MixBlendMode::Normal,
            &[], // filters,
            &[], // filter_datas
            wr::RasterSpace::Screen,
            wr::StackingContextFlags::empty(),
            None, // snapshot
        );

        (1, Some(old_reference_frame_spatial_id))
    }
}

impl PaintTraversalHandler for DisplayListBuilder<'_> {
    /// A tuple composed of the number of real WebRender stacking contexts pushed
    /// and the previous `Self::current_reference_frame_scroll_node_id` value of
    /// the `DisplayListBuilder` when a stacking context was visited (or `None` if
    /// the value was unmodified), and whether there is a filter.
    type StackingContextState = (usize, Option<ScrollTreeNodeId>, bool);

    fn paint_timing_tracking(&self) -> PaintTimingTracking {
        self.paint_timing_tracking
    }

    fn visit_stacking_context(
        &mut self,
        stacking_context: &StackingContext,
    ) -> Self::StackingContextState {
        let (mut stacking_contexts_pushed, old_reference_frame) =
            self.visit_stacking_context_reference_frame_info(stacking_context);
        if let Some(captured) = &stacking_context.capture {
            let area = layout_rect(captured.capture.area).translate(captured.origin.to_vector());
            let spatial_id = self.spatial_id(stacking_context.scroll_tree_node_id);
            let key = captured.capture.key;
            self.push_picture(key, area, spatial_id);
            stacking_contexts_pushed += 1;
            if self.shows_pictures() {
                // Clips have another space than a transform below them.
                let clip_chain_id = match stacking_context.reference_frame_info {
                    Some(_) => ClipChainId::INVALID,
                    None => self.clip_chain_id(captured.clip_id_outside),
                };
                self.pictures.push(PlacedPicture {
                    key,
                    area,
                    spatial_id,
                    clip_chain_id,
                });
            }
        }
        if self.push_webrender_stacking_context_for_transform_if_necessary(stacking_context) {
            stacking_contexts_pushed += 1;
        }
        if self.push_webrender_stacking_context_if_necessary(stacking_context) {
            stacking_contexts_pushed += 1;
        }
        let has_filter = stacking_context
            .fragment()
            .is_some_and(|fragment| !fragment.style().get_effects().filter.0.is_empty());
        self.filters += has_filter as usize;
        self.stacking_depth += 1;
        (stacking_contexts_pushed, old_reference_frame, has_filter)
    }

    fn leave_stacking_context(
        &mut self,
        _: &TraversalState,
        stacking_context_state: Self::StackingContextState,
    ) {
        let (stacking_contexts_pushed, old_reference_frame, has_filter) = stacking_context_state;
        self.filters -= has_filter as usize;
        self.stacking_depth -= 1;
        for _ in 0..stacking_contexts_pushed {
            self.wr().pop_stacking_context();
        }

        if let Some(old_reference_frame) = old_reference_frame {
            self.current_reference_frame_scroll_node_id = old_reference_frame;
        }
    }

    fn leaves_out(
        &mut self,
        state: &TraversalState,
        area: impl FnOnce() -> PhysicalRect<Au>,
        stacking_context: Option<&BoxFragment>,
    ) -> bool {
        // Sanderling: pictures show what is outside of the window too.
        if self.captures.is_some() {
            return false;
        }
        let Some(Some(near_part)) = self.near_parts.get(state.spatial_id.index) else {
            return false;
        };
        // Filters can bring things from far away into view.
        if self.filters > 0 {
            return false;
        }
        let area = area().translate(state.origin.to_vector()).to_webrender();
        if near_part.intersects(&area) {
            return false;
        }
        // The painter has to know what fades, or each step takes a new display list.
        !stacking_context
            .and_then(Self::fading_key)
            .is_some_and(|key| self.fading_names.contains(key))
    }

    fn is_overlay(&self, stacking_context: &StackingContext) -> bool {
        is_overlay(self.captures.as_deref(), stacking_context)
    }

    fn start_of_page(&mut self) {
        let Some(capture) = self.captures.as_ref().and_then(|captures| captures.root) else {
            return;
        };
        let spatial_id = self.spatial_id(self.paint_info.root_reference_frame_id);
        let area = layout_rect(capture.area);
        self.push_picture(capture.key, area, spatial_id);
        self.is_in_page_picture = true;
        if self.shows_pictures() {
            self.pictures.push(PlacedPicture {
                key: capture.key,
                area,
                spatial_id,
                clip_chain_id: ClipChainId::INVALID,
            });
        }
    }

    fn end_of_page(&mut self) {
        if std::mem::take(&mut self.is_in_page_picture) {
            self.push_page_scroll_bars();
            self.wr().pop_stacking_context();
        }
        for picture in std::mem::take(&mut self.pictures) {
            let common = wr::CommonItemProperties {
                clip_rect: picture.area,
                spatial_id: picture.spatial_id,
                clip_chain_id: picture.clip_chain_id,
                flags: PrimitiveFlags::default(),
            };
            self.wr().push_image(
                &common,
                picture.area,
                wr::ImageRendering::Auto,
                wr::AlphaType::PremultipliedAlpha,
                picture.key,
                wr::ColorF::WHITE,
            );
        }
    }

    fn has_scroll_bars(&self, fragment: &BoxFragment) -> bool {
        fragment
            .generated_scroll_tree_node_id()
            .and_then(|node| self.scroll_node_info(node))
            .is_some_and(|info| {
                scrollable_axes(info) != (false, false) &&
                    fragment.style().get_inherited_box().visibility == Visibility::Visible
            })
    }

    fn visit_scroll_bars(&mut self, state: &TraversalState, fragment: &Arc<BoxFragment>) {
        let Some(node) = fragment.generated_scroll_tree_node_id() else {
            return;
        };
        let clip = fragment.generated_clip_id().unwrap_or(state.clip_id);
        let radii = BuilderForBoxFragment::new(&fragment.with_style(), state.origin).border_radius();
        let corner = [
            radii.top_left,
            radii.top_right,
            radii.bottom_left,
            radii.bottom_right,
        ]
        .iter()
        .fold(0.0_f32, |largest, radius| largest.max(radius.width.min(radius.height)));
        let element = fragment
            .base
            .tag
            .filter(|tag| tag.pseudo_element_chain.is_empty())
            .map(|tag| tag.node);
        let style = fragment.style();
        self.push_scroll_bars(Scroller {
            node,
            clip: self.clip_chain_id(clip),
            corner,
            style: &style,
            elements: element.as_slice(),
            is_page: false,
        });
    }

    fn parent_in_scroll_tree(&self, node: ScrollTreeNodeId) -> Option<ScrollTreeNodeId> {
        self.paint_info.scroll_tree.get_node(node).parent
    }

    fn visit_box(&mut self, state: &TraversalState, fragment: &Arc<BoxFragment>) {
        fragment.base.visit_fragment(self);

        // Sanderling: check the highlight tag before `.take()` so non-matching fragments
        // do not drop `self.inspector_highlight`.
        if self
            .inspector_highlight
            .as_ref()
            .is_some_and(|highlight| fragment.base.tag == Some(highlight.tag))
        {
            let mut inspector_highlight = self.inspector_highlight.take().unwrap();
            inspector_highlight.register_fragment_of_highlighted_dom_node(self, state, fragment);
            self.inspector_highlight = Some(inspector_highlight);
        }

        let sf = fragment.ensure_style_flags();
        if !sf.contains(BoxStyleFlags::IS_VISIBLE) {
            return;
        }

        // Sanderling: fast-skip `BuilderForBoxFragment` and style borrows completely for
        // plain non-painting boxes when no iframes or scroll bars need hit-test cover.
        if sf.contains(BoxStyleFlags::HAS_SELF_PAINT) || self.has_something_to_cover() {
            let with_style = fragment.with_style();
            BuilderForBoxFragment::new(&with_style, state.origin).build(self, state);
        }
        if self.caret_place.is_some() {
            self.build_caret_beside_text(state, fragment);
        }
    }

    fn visit_iframe(&mut self, state: &TraversalState, fragment: &Arc<IFrameFragment>) {
        fragment.base.visit_fragment(self);

        let style = fragment.style.borrow();
        if style.get_inherited_box().visibility != Visibility::Visible {
            return;
        }

        let rect = fragment
            .base
            .rect()
            .translate(state.origin.to_vector())
            .to_webrender();
        let pipeline_id = fragment.pipeline_id.into();

        // The scroll tree transforms are calculated for query coordinates (relative
        // to the document origin), but display list coordinates are relative to the
        // nearest reference frame. We are accounting for that here.
        let reference_frame_origin = self
            .paint_info
            .scroll_tree
            .reference_frame_offset(state.spatial_id);
        self.paint_info.iframes.insert(
            pipeline_id,
            (
                state.spatial_id,
                rect.translate(reference_frame_origin.to_vector()),
            ),
        );

        let common = self.common_properties(state, rect, &style);
        self.wr().push_iframe(
            rect,
            common.clip_rect,
            &wr::SpaceAndClipInfo {
                spatial_id: common.spatial_id,
                clip_chain_id: common.clip_chain_id,
            },
            pipeline_id,
            true,
        );
        // Sanderling: a frame with `pointer-events: none` leaves the mouse to this page.
        if style.get_inherited_ui().pointer_events == PointerEvents::None {
            self.push_hit_test(state, rect, &style);
        } else {
            self.painted_frames.push((state.spatial_id, rect));
        }
        // From <https://www.w3.org/TR/paint-timing/#mark-paint-timing>:
        // > A parent frame should not be aware of the paint events from its
        // > child iframes, and vice versa. This means that a frame that
        // > contains just iframes will have first paint (due to the enclosing
        // > boxes of the paintable iframes) but no first contentful paint.
        if self.needs_paint_timing_work() {
            self.paint_timing_handler
                .check_if_paintable(rect, state.accumulated_opacity);
        }
    }

    fn visit_image(
        &mut self,
        state: &TraversalState,
        containing_block: PhysicalRect<Au>,
        fragment: &Arc<ImageFragment>,
    ) {
        fragment.base.visit_fragment(self);

        let style = fragment.style.borrow();
        if style.get_inherited_box().visibility != Visibility::Visible {
            return;
        }

        let image_rendering = style.get_inherited_box().image_rendering.to_webrender();
        let rect = fragment
            .drawn_area
            .unwrap_or_else(|| fragment.base.rect())
            .translate(containing_block.origin.to_vector())
            .to_webrender();
        let clip = fragment
            .drawn_area
            .unwrap_or(fragment.clip)
            .translate(containing_block.origin.to_vector())
            .to_webrender();
        self.cover_frames(state, clip, &style);
        let common = self.common_properties(state, clip, &style);

        if let Some(image_key) = fragment.image_key {
            match fragment.color {
                Some(color) => self.wr().push_yuv_image(
                    &common,
                    rect,
                    color.planes(image_key),
                    wr::ColorDepth::Color8,
                    color.space,
                    color.range,
                    image_rendering,
                ),
                None => self.wr().push_image(
                    &common,
                    rect,
                    image_rendering,
                    wr::AlphaType::PremultipliedAlpha,
                    image_key,
                    wr::ColorF::WHITE,
                ),
            }

            if self.needs_paint_timing_work() &&
                self.paint_timing_handler
                    .check_if_paintable(rect, state.accumulated_opacity)
            {
                // From <https://www.w3.org/TR/paint-timing/#contentful>:
                // An element target is contentful when one or more of the following apply:
                // > target is a replaced element representing an available image.
                // From: <https://html.spec.whatwg.org/multipage/#img-available>
                // When an image request's state is either partially available or completely available,
                // the image request is said to be available.
                // Hence, Skip Broken Images.
                if !fragment.showing_broken_image_icon {
                    self.mark_is_contentful();

                    self.collect_image_record(
                        state,
                        rect,
                        common.clip_rect,
                        fragment.base.tag,
                        fragment.url.clone(),
                        fragment.natural_width,
                        fragment.natural_height,
                        fragment.load_time,
                    );

                    self.collect_container_timing_record(
                        state,
                        &state.container_timing_roots,
                        state.containing_element_tag,
                        rect,
                        common.clip_rect,
                        fragment.natural_width,
                        fragment.natural_height,
                    );
                }
            }
        }

        if fragment.showing_broken_image_icon {
            Fragment::build_display_list_for_broken_image_border(self, &containing_block, &common);
        }

        if fragment.selected.load(Ordering::Relaxed) {
            let mut background_color = if self.frame_focused {
                selection_color(&fragment.selected_style.borrow())
            } else {
                *UNFOCUSED_SELECTION_COLOR
            };

            if !background_color.is_transparent() {
                background_color.alpha *= 0.5;
                self.wr().push_rect(
                    &common,
                    containing_block.to_webrender(),
                    rgba(background_color),
                );
            }
        }
    }

    fn visit_text(
        &mut self,
        state: &TraversalState,
        line_box_rect: PhysicalRect<Au>,
        fragment: &Arc<TextFragment>,
    ) {
        fragment.base.visit_fragment(self);

        let style = fragment.style();
        if style.get_inherited_box().visibility != Visibility::Visible {
            return;
        }
        if self.has_something_to_cover() {
            let rect = fragment
                .base
                .rect()
                .translate(line_box_rect.origin.to_vector())
                .to_webrender();
            self.cover_frames(state, rect, &style);
        }
        Fragment::build_display_list_for_text_fragment(
            fragment,
            &style,
            self,
            state,
            &line_box_rect,
        );
    }

    fn visit_positioning(&mut self, _state: &TraversalState, fragment: &Arc<PositioningFragment>) {
        fragment.base.visit_fragment(self);
    }

    /// This is an implementation of step 3 from:
    /// <https://drafts.csswg.org/css-position-4/#paint-a-stacking-context>:
    ///
    /// - See also: <https://drafts.csswg.org/css-backgrounds/#special-backgrounds>.
    /// - Note: This is only called for the root `StackingContext`.
    fn visit_box_for_root_background(&mut self, state: &TraversalState) {
        let Some(fragment) = self.fragment_tree.root_box_fragment() else {
            return;
        };
        let fragment = fragment.with_style();

        let source_style = {
            // > For documents whose root element is an HTML HTML element or an XHTML html element
            // > [HTML]: if the computed value of background-image on the root element is none and its
            // > background-color is transparent, user agents must instead propagate the computed
            // > values of the background properties from that element’s first HTML BODY or XHTML body
            // > child element.
            let root_fragment_style = fragment.style();
            if root_fragment_style.background_is_transparent() {
                let body_fragment = self.fragment_tree.body_fragment();
                self.paint_body_background = body_fragment.is_none();
                body_fragment
                    .map(|body_fragment| body_fragment.style().clone())
                    .unwrap_or(fragment.style().clone())
            } else {
                root_fragment_style.clone()
            }
        };

        // Sanderling: a page that asks for dark colors gets light text, so it needs a dark canvas.
        let is_canvas_dark = self.is_dark(&fragment.style());

        // Sanderling: what is behind the page is not in its picture.
        if self.is_in_page_picture &&
            !is_canvas_dark &&
            self.captures
                .as_ref()
                .is_some_and(|captures| captures.is_page_of_tab)
        {
            let window = self.fragment_tree.initial_containing_block.to_webrender();
            let area = window.union(&self.fragment_tree.scrollable_overflow().to_webrender());
            let common = self.common_properties(state, area, &source_style);
            self.wr().push_rect(&common, area, wr::ColorF::WHITE);
        }

        // This can happen if the root fragment does not have a `<body>` child (either because it is
        // `display: none` or `display: contents`) or if the `<body>`'s background is transparent.
        if source_style.background_is_transparent() && !is_canvas_dark {
            return;
        }

        // The painting area is theoretically the infinite 2D plane,
        // but we need a rectangle with finite coordinates.
        //
        // If the document is smaller than the viewport (and doesn’t scroll),
        // we still want to paint the rest of the viewport.
        // If it’s larger, we also want to paint areas reachable after scrolling.
        let painting_area = self
            .fragment_tree
            .initial_containing_block
            .union(&self.fragment_tree.scrollable_overflow())
            .to_webrender();

        let background_color =
            source_style.resolve_color(&source_style.get_background().background_color);
        if is_canvas_dark && background_color.alpha < 1.0 {
            let common = self.common_properties(state, painting_area, &source_style);
            // The system color `Canvas`, as Stylo has it.
            let canvas = rgba(AbsoluteColor::srgb_legacy(30, 30, 30, 1.0));
            self.wr().push_rect(&common, painting_area, canvas);
        }
        if background_color.alpha > 0.0 {
            let common = self.common_properties(state, painting_area, &source_style);
            let color = rgba(background_color);
            self.wr().push_rect(&common, painting_area, color);

            // From <https://www.w3.org/TR/paint-timing/#sec-terminology>:
            // First paint ... includes non-default background paint and the enclosing box of an iframe.
            // The spec is vague. See also: https://github.com/w3c/paint-timing/issues/122
            if background_color != self.shell_background_color {
                self.mark_is_paintable();
            }
        }

        let fragment_builder = BuilderForBoxFragment::new(
            &fragment,
            self.fragment_tree.initial_containing_block.origin,
        );
        let painter = BackgroundPainter {
            style: &source_style,
            painting_area_override: Some(painting_area),
            positioning_area_override: None,
        };
        fragment_builder.build_background_image(self, state, &painter);
    }

    fn visit_box_for_outline(&mut self, state: &TraversalState, fragment: &Arc<BoxFragment>) {
        if !fragment
            .ensure_style_flags()
            .contains(BoxStyleFlags::IS_VISIBLE)
        {
            return;
        }
        let fragment = fragment.with_style();
        BuilderForBoxFragment::new(&fragment, state.origin).build_outline(self, state)
    }

    fn visit_box_for_collapsed_table_borders(
        &mut self,
        state: &TraversalState,
        fragment: &Arc<BoxFragment>,
    ) {
        if !fragment
            .ensure_style_flags()
            .contains(BoxStyleFlags::IS_VISIBLE)
        {
            return;
        }
        let fragment = fragment.with_style();
        BuilderForBoxFragment::new(&fragment, state.origin)
            .build_collapsed_table_borders(self, state)
    }
}

impl InspectorHighlight {
    fn register_fragment_of_highlighted_dom_node(
        &mut self,
        builder: &DisplayListBuilder,
        traversal_state: &TraversalState,
        fragment: &Arc<BoxFragment>,
    ) {
        let spatial_id = builder.spatial_id(traversal_state.spatial_id);
        let clip_chain_id = builder.clip_chain_id(traversal_state.clip_id);
        let state = self.state.get_or_insert_with(|| HighlightTraversalState {
            content_box: Rect::zero(),
            spatial_id,
            clip_chain_id,
            maybe_box_fragment: Some(fragment.clone()),
        });

        // We only need to highlight the first `SpatialId`. Typically this will include the bottommost
        // fragment for a node, which generally surrounds the entire content.
        if spatial_id != state.spatial_id {
            return;
        }

        if clip_chain_id != ClipChainId::INVALID && state.clip_chain_id != ClipChainId::INVALID {
            debug_assert_eq!(
                clip_chain_id, state.clip_chain_id,
                "Fragments of the same node must either have no clip chain or the same one"
            );
        }

        state.maybe_box_fragment = Some(fragment.clone());
        state.content_box = state.content_box.union(
            &fragment
                .base
                .rect()
                .translate(traversal_state.origin.to_vector()),
        );
    }
}

impl Fragment {
    /// Sanderling: paints `-webkit-text-stroke` around the letters in the glyph buffer.
    fn build_display_list_for_text_stroke(
        fragment: &TextFragment,
        style: &ServoArc<ComputedValues>,
        builder: &mut DisplayListBuilder,
        common: &CommonItemProperties,
        glyph_bounds: LayoutRect,
        width: f32,
    ) {
        let color = style.painted_color(|style| {
            &style.get_inherited_text()._webkit_text_stroke_color
        });
        if color.alpha <= 0. || builder.glyph_buffer.is_empty() {
            return;
        }
        // Lines have mitered corners, which reach further than half of the width.
        let reach = width * 2. + fragment.font_metrics.em_size.to_f32_px() * 0.25;
        let bounds = glyph_bounds.inflate(width, reach);
        let glyphs = std::mem::take(builder.glyph_buffer);
        let clip = builder.stroked_text_clip(fragment, &glyphs, width, bounds, common);
        *builder.glyph_buffer = glyphs;
        if let Some(clip_chain_id) = clip {
            let common = CommonItemProperties {
                clip_rect: bounds,
                clip_chain_id,
                ..*common
            };
            builder.wr().push_rect(&common, bounds, rgba(color));
        }
    }

    fn build_display_list_for_text_fragment(
        fragment: &TextFragment,
        parent_style: &ServoArc<ComputedValues>,
        builder: &mut DisplayListBuilder,
        state: &TraversalState,
        line_box_rect: &PhysicalRect<Au>,
    ) {
        // NB: The order of painting text components (CSS Text Decoration Module Level 3) is:
        // shadows, underline, overline, text, text-emphasis, and then line-through.
        let area = fragment.base.rect().translate(state.origin.to_vector());

        // Sanderling: vertical text is painted like horizontal text, in a space that is turned.
        // Only letters that stand upright are not.
        let turn = parent_style
            .writing_mode
            .is_vertical()
            .then(|| TurnedText::new(area, parent_style.writing_mode));
        let is_upright = turn.is_some() && fragment.is_upright;
        let rect = turn.as_ref().map_or(area, TurnedText::rect);
        let line_box_rect = &turn
            .as_ref()
            .map_or(*line_box_rect, |turn| turn.turn_rect(line_box_rect));

        let mut baseline_origin = rect.origin;
        baseline_origin.y += fragment.font_metrics.ascent;

        let (largest_advance, entirely_white_space) = if is_upright {
            let metrics = &fragment.font_metrics;
            let center = area.max_x() - (metrics.ascent + metrics.descent).scale_by(0.5);
            collect_upright_glyphs(
                builder.glyph_buffer,
                &fragment.glyphs,
                PhysicalPoint::new(center, area.min_y()),
                fragment.justification_adjustment,
            )
        } else {
            collect_glyphs(
                builder.glyph_buffer,
                &fragment.glyphs,
                baseline_origin,
                fragment.justification_adjustment,
            )
        };

        if builder.glyph_buffer.is_empty() && !fragment.is_empty_for_text_cursor {
            return;
        }

        let turned_space = turn.as_ref().map(|turn| {
            let parent = builder.spatial_id(state.spatial_id);
            let spatial_id = builder.wr().push_reference_frame(
                turn.origin.to_webrender(),
                parent,
                wr::TransformStyle::Flat,
                PropertyBinding::Value(turn.transform()),
                wr::ReferenceFrameKind::Transform {
                    is_2d_scale_translation: false,
                    should_snap: true,
                    paired_with_perspective: false,
                },
            );
            builder.wr().pop_reference_frame();
            spatial_id
        });
        let space_of_letters = turned_space.filter(|_| !is_upright);
        builder.turned_space = space_of_letters;

        // Gecko gets the text bounding box based on the ink overflow bounds. Since
        // we don't need to calculate this yet (as we do not implement `contain:
        // paint`), we just need to make sure these boundaries are big enough to
        // contain the inked portion of the glyphs. We assume that the descent and
        // ascent are big enough and then just expand the advance-based boundaries by
        // twice the size of the biggest advance in the advance dimention.
        let glyph_bounds = if is_upright {
            area.inflate(largest_advance, largest_advance * 2)
                .to_webrender()
        } else {
            rect.inflate(largest_advance * 2, Au::zero()).to_webrender()
        };
        let common = builder.common_properties(state, glyph_bounds, parent_style);

        // Shadows. According to CSS-BACKGROUNDS, text shadows render in *reverse* order (front to
        // back).
        let shadows = &parent_style.get_inherited_text().text_shadow;
        for shadow in shadows.0.iter().rev() {
            builder.wr().push_shadow(
                &wr::SpaceAndClipInfo {
                    spatial_id: common.spatial_id,
                    clip_chain_id: common.clip_chain_id,
                },
                wr::Shadow {
                    offset: {
                        let offset =
                            LayoutVector2D::new(shadow.horizontal.px(), shadow.vertical.px());
                        match &turn {
                            Some(turn) if !is_upright => turn.turn_vector(offset),
                            _ => offset,
                        }
                    },
                    color: rgba(parent_style.resolve_color(&shadow.color)),
                    blur_radius: shadow.blur.px(),
                },
                true, /* should_inflate */
            );
        }

        builder.turned_space = turned_space;
        Self::build_display_list_for_text_selection(
            fragment,
            parent_style,
            builder,
            state,
            line_box_rect,
            rect,
        );
        Self::build_display_list_for_misspellings(fragment, parent_style, builder, state, rect);

        if let Some(text_decorations) = state.text_decorations.as_deref() {
            for decoration in [
                TextDecorationLine::UNDERLINE,
                TextDecorationLine::SPELLING_ERROR,
                TextDecorationLine::GRAMMAR_ERROR,
                TextDecorationLine::OVERLINE,
            ] {
                Self::build_display_list_for_text_decoration_line(
                    state,
                    text_decorations,
                    parent_style,
                    builder,
                    rect,
                    fragment,
                    decoration,
                );
            }
        }

        builder.turned_space = space_of_letters;

        // For glyphs, we use `-webkit-text-fill-color` resolved against `color`, rather than `color` directly.
        // See <https://compat.spec.whatwg.org/#the-webkit-text-fill-color>.
        let glyph_fill_color =
            parent_style.painted_color(|style| style.get__webkit_text_fill_color());

        if let Some(square) = fragment.font_metrics.square_glyph {
            let size = LayoutSize::new(
                fragment.font_metrics.em_size.to_f32_px(),
                (square.bottom - square.top).to_f32_px(),
            );
            builder.glyph_buffer.retain(|glyph| {
                if glyph.index != square.glyph {
                    return true;
                }
                let corner = glyph.point + LayoutVector2D::new(0.0, square.top.to_f32_px());
                builder.webrender_display_list_builder.push_rect(
                    &common,
                    LayoutRect::from_origin_and_size(corner, size),
                    rgba(glyph_fill_color),
                );
                false
            });
        }

        let stroke_width = parent_style
            .get_inherited_text()
            ._webkit_text_stroke_width
            .to_f32_px();
        let stroke_is_first = stroke_width > 0. &&
            parent_style.get_inherited_svg().paint_order.order_at(0) == PaintOrder::Stroke;
        if stroke_is_first {
            Self::build_display_list_for_text_stroke(
                fragment,
                parent_style,
                builder,
                &common,
                glyph_bounds,
                stroke_width,
            );
        }

        if !builder.glyph_buffer.is_empty() {
            builder.webrender_display_list_builder.push_text(
                &common,
                glyph_bounds,
                builder.glyph_buffer,
                fragment.font_key,
                rgba(glyph_fill_color),
                None,
            );
        }

        if stroke_width > 0. && !stroke_is_first {
            Self::build_display_list_for_text_stroke(
                fragment,
                parent_style,
                builder,
                &common,
                glyph_bounds,
                stroke_width,
            );
        }

        builder.turned_space = turned_space;
        if let Some(emphasis) = &fragment.emphasis {
            builder.glyph_buffer.clear();
            emphasis.for_each_glyph(fragment, baseline_origin, |index, point| {
                builder.glyph_buffer.push(GlyphInstance { index, point });
            });
            let bounds = rect
                .inflate(largest_advance * 2, fragment.font_metrics.line_gap * 2)
                .to_webrender();
            let common = builder.common_properties(state, bounds, parent_style);
            let color = parent_style
                .painted_color(|style| &style.get_inherited_text().text_emphasis_color);
            builder.webrender_display_list_builder.push_text(
                &common,
                bounds,
                &builder.glyph_buffer,
                emphasis.font_key,
                rgba(color),
                None,
            );
        }

        if builder.needs_paint_timing_work() &&
            builder
                .paint_timing_handler
                .check_if_paintable(glyph_bounds, state.accumulated_opacity)
        {
            // From <https://www.w3.org/TR/paint-timing/#contentful>:
            // An element target is contentful when one or more of the following apply:
            // > target has a text node child, representing non-empty text, and the node’s
            // > used opacity is greater than zero.
            if !entirely_white_space && *parent_style.get_opacity() > 0. {
                builder.mark_is_contentful();

                builder.collect_container_timing_record(
                    state,
                    &state.container_timing_roots,
                    state.containing_element_tag,
                    glyph_bounds,
                    common.clip_rect,
                    None,
                    None,
                );

                // Accumulate this text fragment for LCP by the containing element's tag
                if builder.collect_lcp &&
                    let Some(tag) = state.containing_element_tag
                {
                    let transform = builder
                        .paint_info
                        .scroll_tree
                        .cumulative_node_to_root_transform(state.spatial_id);
                    builder.paint_timing_handler.accumulate_text_rect(
                        tag,
                        area.to_webrender(),
                        transform,
                        parent_style,
                    );
                }
            }
        }

        if let Some(text_decorations) = state.text_decorations.as_deref() {
            Self::build_display_list_for_text_decoration_line(
                state,
                text_decorations,
                parent_style,
                builder,
                rect,
                fragment,
                TextDecorationLine::LINE_THROUGH,
            );
        }

        if !shadows.0.is_empty() {
            builder.wr().pop_all_shadows();
        }
        builder.turned_space = None;
    }

    fn build_display_list_for_text_decoration_line(
        state: &TraversalState,
        text_decorations: &[FragmentTextDecoration],
        parent_style: &ServoArc<ComputedValues>,
        builder: &mut DisplayListBuilder,
        rect: PhysicalRect<Au>,
        fragment: &TextFragment,
        text_decoration_line: TextDecorationLine,
    ) {
        let font_metrics = &fragment.font_metrics;
        let baseline = (rect.origin.y + font_metrics.ascent).to_f32_px();
        // Sanderling: lines leave a gap where letters reach into them.
        let skips_ink = matches!(
            text_decoration_line,
            TextDecorationLine::UNDERLINE | TextDecorationLine::OVERLINE
        ) && match parent_style.get_inherited_text().text_decoration_skip_ink {
            TextDecorationSkipInk::Auto => !fragment.is_east_asian,
            TextDecorationSkipInk::None => false,
            TextDecorationSkipInk::All => true,
        };

        let font_size = parent_style.get_font().font_size;
        let dppx = builder.device_pixel_ratio.get();
        let resolve_thickness = |thickness: &TextDecorationThickness| -> Au {
            let resolved = match thickness {
                TextDecorationThickness::LengthPercentage(length_percentage) => {
                    length_percentage.resolve(font_size.computed_size.0).px()
                },
                TextDecorationThickness::Auto | TextDecorationThickness::FromFont => {
                    font_metrics.underline_size.to_f32_px()
                },
            };

            // If zero, return zero.
            // Else round down to the nearest physical pixel; floor at 1 physical pixel.
            // See: <https://drafts.csswg.org/css-values-4/#snap-as-a-line-width>
            if resolved == 0.0 {
                Au::zero()
            } else {
                Au::from_f32_px((resolved * dppx).floor().max(1.0) / dppx)
            }
        };

        for text_decoration in text_decorations {
            if !text_decoration.line.contains(text_decoration_line) {
                continue;
            }

            let (color, style, y_offset, height) = match text_decoration_line {
                // <https://drafts.csswg.org/css-text-decor-4/#valdef-text-decoration-line-underline>
                TextDecorationLine::UNDERLINE => (
                    text_decoration.color,
                    text_decoration.style,
                    underline_position(font_metrics, text_decoration.underline_offset),
                    resolve_thickness(&text_decoration.thickness),
                ),
                // <https://drafts.csswg.org/css-text-decor-4/#valdef-text-decoration-line-spelling-error>
                //
                // From <https://drafts.csswg.org/css-text-decor-4/#text-decoration-line-property>
                // > When spelling-error or grammar-error apply, the user agent must disregard the other
                // > sub-properties of text-decoration, as well any other properties typically affecting
                // > the appearance of line decorations (such as text-underline-position, color, stroke,
                // > or fill) when rendering these decorations. However, the user agent may take into
                // > account the accent-color property.
                //
                // This is why color and style are ignored here and for grammar errors.
                TextDecorationLine::SPELLING_ERROR => (
                    AbsoluteColor::srgb_legacy(255, 0, 0, 1.0),
                    ComputedTextDecorationStyle::Wavy,
                    font_metrics.ascent - font_metrics.underline_offset,
                    resolve_thickness(&TextDecorationThickness::Auto),
                ),
                // <https://drafts.csswg.org/css-text-decor-4/#valdef-text-decoration-line-grammar-error>
                TextDecorationLine::GRAMMAR_ERROR => (
                    AbsoluteColor::srgb_legacy(0, 128, 0, 1.0),
                    ComputedTextDecorationStyle::Wavy,
                    font_metrics.ascent - font_metrics.underline_offset,
                    resolve_thickness(&TextDecorationThickness::Auto),
                ),
                // <https://drafts.csswg.org/css-text-decor-4/#valdef-text-decoration-line-line-through>
                TextDecorationLine::LINE_THROUGH => (
                    text_decoration.color,
                    text_decoration.style,
                    // A thicker line grows on both sides.
                    font_metrics.ascent - font_metrics.strikeout_offset -
                        (resolve_thickness(&text_decoration.thickness) -
                            resolve_thickness(&TextDecorationThickness::Auto))
                        .scale_by(0.5),
                    resolve_thickness(&text_decoration.thickness),
                ),
                // <https://drafts.csswg.org/css-text-decor-4/#valdef-text-decoration-line-overline>
                TextDecorationLine::OVERLINE => (
                    text_decoration.color,
                    text_decoration.style,
                    // This is above the text, however thick it is.
                    -resolve_thickness(&text_decoration.thickness),
                    resolve_thickness(&text_decoration.thickness),
                ),
                _ => unreachable!("Got unexpected text decoration line"),
            };

            if style == ComputedTextDecorationStyle::None {
                continue;
            }

            let mut rect = rect;
            rect.origin.y += y_offset;
            rect.size.height = height;

            let mut rect = rect.to_webrender();
            let wavy_line_thickness = rect.height().ceil();
            if style == ComputedTextDecorationStyle::Wavy {
                rect = rect.inflate(0.0, wavy_line_thickness);
            }

            let mut push_line = |builder: &mut DisplayListBuilder, whole: LayoutRect| {
                let pieces = if skips_ink {
                    let gap = height.to_f32_px().min(LARGEST_GAP_BESIDE_INK);
                    pieces_beside_ink(fragment, &builder.glyph_buffer, whole, baseline, gap)
                } else {
                    smallvec![whole]
                };
                for mut piece in pieces {
                    let common_properties = builder.common_properties(state, piece, parent_style);

                    // In Servo, text decorations can span multiple text fragments. In order to have dots,
                    // dashes, and wavy line segments match up between multiple fragments, this code extends
                    // the painting rect for the decoration types for which this matters to the origin. As
                    // the rectangle starts at the origin, all painted decorations will be in phase. As the
                    // clipping rectangle is left unchanged, the actual painted region remains the size of
                    // the original rectangle.
                    if matches!(
                        style,
                        ComputedTextDecorationStyle::Dotted |
                            ComputedTextDecorationStyle::Dashed |
                            ComputedTextDecorationStyle::Wavy,
                    ) {
                        piece.min.x = piece.min.x.min(0.0);
                    }

                    builder.wr().push_line(
                        &common_properties,
                        &piece,
                        wavy_line_thickness,
                        wr::LineOrientation::Horizontal,
                        &rgba(color),
                        style.to_webrender(),
                    );
                }
            };
            push_line(builder, rect);

            if style == ComputedTextDecorationStyle::Double {
                let half_height = (rect.height() / 2.0).floor().max(1.0);
                let y_offset = match text_decoration_line {
                    TextDecorationLine::OVERLINE => -rect.height() - half_height,
                    _ => rect.height() + half_height,
                };
                push_line(builder, rect.translate(Vector2D::new(0.0, y_offset)));
            }
        }
    }

    fn build_display_list_for_broken_image_border(
        builder: &mut DisplayListBuilder,
        containing_block: &PhysicalRect<Au>,
        common: &CommonItemProperties,
    ) {
        let border_side = BorderSide {
            color: ColorF::BLACK,
            style: wr::BorderStyle::Inset,
        };
        builder.wr().push_border(
            common,
            containing_block.to_webrender(),
            LayoutSideOffsets::new_all_same(1.0),
            BorderDetails::Normal(NormalBorder {
                left: border_side,
                right: border_side,
                top: border_side,
                bottom: border_side,
                radius: BorderRadius::zero(),
                do_aa: true,
            }),
        );
    }

    // TODO: This caret/text selection implementation currently does not account for RTL text
    // properly.
    fn build_display_list_for_text_selection(
        fragment: &TextFragment,
        parent_style: &ServoArc<ComputedValues>,
        builder: &mut DisplayListBuilder<'_>,
        state: &TraversalState,
        line_box_rect: &PhysicalRect<Au>,
        fragment_rect: PhysicalRect<Au>,
    ) {
        let run_data = &fragment.run_data;
        let Some(selection) = run_data.selection() else {
            return;
        };

        // The selection character range is in pre-transformed character offsets, so use the
        // OffsetMap contained within `run_data` to convert it to post-transformed character
        // offsets. This allows updating this selection directly from the DOM (skipping layout).
        let selection_character_range = run_data.map_dom_range_to_transformed_range(selection);

        if fragment.character_range_in_dom_node.start > selection_character_range.end ||
            fragment.character_range_in_dom_node.end < selection_character_range.start
        {
            return;
        }

        // When there is an active selection, the line is empty, and there is a forced linebreak,
        // layout will push an empty fragment in order to trigger painting of the cursor on an empty line.
        // This code ensure that it is only painted if the cursor is on the starting index of the empty
        // fragment.
        if fragment.is_empty_for_text_cursor &&
            !fragment
                .character_range_in_dom_node
                .contains(&selection_character_range.start)
        {
            return;
        }

        let (start_x, end_x) = Self::advances_of(fragment, &selection_character_range);

        let fragment_origin = fragment_rect.origin + Vector2D::new(start_x, Au::zero());

        if !selection_character_range.is_empty() {
            let selection_rect = Rect::new(
                Point2D::new(fragment_origin.x, line_box_rect.min_y()),
                Size2D::new(end_x - start_x, line_box_rect.height()),
            )
            .to_webrender();

            let selection_color = if builder.frame_focused {
                selection_color(&fragment.selected_style())
            } else {
                *UNFOCUSED_SELECTION_COLOR
            };

            let selection_common = builder.common_properties(state, selection_rect, parent_style);
            builder
                .wr()
                .push_rect(&selection_common, selection_rect, rgba(selection_color));

            return;
        }

        if !fragment.run_data.paints_caret.load(Ordering::Relaxed) {
            return;
        }

        // Never paint a caret when the WebView does not have system focus. This matches
        // the behavior of other browsers.
        if !builder.frame_focused {
            return;
        }

        // Sanderling: At the end of a line that is broken between words, the caret is at the start
        // of the next line. It was painted in both places.
        if fragment.ends_before_more_text_at(selection_character_range.start) {
            return;
        }

        let insertion_point_rect = Rect::new(
            fragment_origin,
            Size2D::new(
                INSERTION_POINT_LOGICAL_WIDTH,
                fragment.font_metrics.line_gap,
            ),
        );
        builder.push_caret(state, insertion_point_rect, parent_style);
    }

    /// How far some characters of a fragment begin and end from where it starts.
    fn advances_of(
        fragment: &TextFragment,
        selection_character_range: &Range<Utf32CodeUnits>,
    ) -> (Au, Au) {
        let mut current_character_index = fragment.character_range_in_dom_node.start;
        let mut current_advance = Au::zero();
        let mut start_advance = None;
        let mut end_advance = None;
        for glyph_store in fragment.glyphs.iter() {
            let glyph_store_character_count = glyph_store.character_count();
            if current_character_index + glyph_store_character_count <
                selection_character_range.start
            {
                current_advance += glyph_store.total_advance() +
                    (fragment.justification_adjustment *
                        glyph_store.total_word_separators() as i32);
                current_character_index += glyph_store_character_count;
                continue;
            }

            if current_character_index >= selection_character_range.end {
                break;
            }

            for glyph in glyph_store.glyphs() {
                if current_character_index >= selection_character_range.start {
                    start_advance = start_advance.or(Some(current_advance));
                }

                current_character_index += glyph.character_count();
                current_advance += glyph.advance();
                if glyph.char_is_word_separator() {
                    current_advance += fragment.justification_adjustment;
                }

                if current_character_index <= selection_character_range.end {
                    end_advance = Some(current_advance);
                }
            }
        }

        (
            start_advance.unwrap_or(current_advance),
            end_advance.unwrap_or(current_advance),
        )
    }

    /// Added for Sanderling: the wavy lines below misspelled words.
    fn build_display_list_for_misspellings(
        fragment: &TextFragment,
        parent_style: &ServoArc<ComputedValues>,
        builder: &mut DisplayListBuilder<'_>,
        state: &TraversalState,
        fragment_rect: PhysicalRect<Au>,
    ) {
        let Some(misspellings) = fragment.run_data.misspellings() else {
            return;
        };
        let metrics = &fragment.font_metrics;
        let thickness = metrics.underline_size.to_f32_px().round().max(1.0);
        let top = (metrics.ascent - metrics.underline_offset).to_f32_px();
        for misspelling in misspellings.iter() {
            let range = RangeAny::new(
                Some(Utf32CodeUnits(misspelling.start)),
                Some(Utf32CodeUnits(misspelling.end)),
            );
            let range = fragment.run_data.map_dom_range_to_transformed_range(range);
            let own = &fragment.character_range_in_dom_node;
            if range.start >= own.end || range.end <= own.start {
                continue;
            }
            let (start, end) = Self::advances_of(fragment, &range);
            if end <= start {
                continue;
            }
            let origin = fragment_rect.origin.to_webrender();
            let mut area = LayoutRect::from_origin_and_size(
                LayoutPoint::new(origin.x + start.to_f32_px(), origin.y + top - thickness),
                LayoutSize::new((end - start).to_f32_px(), thickness * 3.0),
            );
            let common = builder.common_properties(state, area, parent_style);
            // The waves of a word that is broken into two fragments fit together, see above.
            area.min.x = area.min.x.min(0.0);
            builder.wr().push_line(
                &common,
                &area,
                thickness,
                wr::LineOrientation::Horizontal,
                &ColorF::new(0.9, 0.11, 0.14, 1.0),
                wr::LineStyle::Wavy,
            );
        }
    }
}

struct BuilderForBoxFragment<'a> {
    fragment: &'a BoxFragmentWithStyle<'a>,
    containing_block_origin: PhysicalPoint<Au>,
    border_rect: units::LayoutRect,
    margin_rect: OnceCell<units::LayoutRect>,
    padding_rect: OnceCell<units::LayoutRect>,
    content_rect: OnceCell<units::LayoutRect>,
    border_radius: OnceCell<wr::BorderRadius>,
    border_edge_clip_chain_id: RefCell<Option<ClipChainId>>,
    padding_edge_clip_chain_id: RefCell<Option<ClipChainId>>,
    content_edge_clip_chain_id: RefCell<Option<ClipChainId>>,
}

impl<'a> BuilderForBoxFragment<'a> {
    fn new(
        fragment: &'a BoxFragmentWithStyle<'a>,
        containing_block_origin: PhysicalPoint<Au>,
    ) -> Self {
        let border_rect = fragment
            .border_rect()
            .translate(containing_block_origin.to_vector());
        Self {
            fragment,
            containing_block_origin,
            border_rect: border_rect.to_webrender(),
            border_radius: OnceCell::new(),
            margin_rect: OnceCell::new(),
            padding_rect: OnceCell::new(),
            content_rect: OnceCell::new(),
            border_edge_clip_chain_id: RefCell::new(None),
            padding_edge_clip_chain_id: RefCell::new(None),
            content_edge_clip_chain_id: RefCell::new(None),
        }
    }

    fn border_radius(&self) -> BorderRadius {
        *self
            .border_radius
            .get_or_init(|| self.fragment.border_radius())
    }

    /// Sanderling: the outline of the box, if it has a `corner-shape`. The box is larger by
    /// `outwards`, or smaller.
    fn shaped_outline(&self, outwards: LayoutSideOffsets) -> Option<Outline> {
        let shapes = self.fragment.corner_shapes()?;
        let radii = self.border_radius();
        if radii.is_zero() {
            return None;
        }
        Some(Outline::of_shaped_rect(self.border_rect, &radii, &shapes, outwards))
    }

    fn shaped_clip(
        &self,
        builder: &mut DisplayListBuilder,
        state: &TraversalState,
        outwards: LayoutSideOffsets,
    ) -> Option<ClipChainId> {
        let outline = self.shaped_outline(outwards)?;
        Some(builder.clip_to_outlines(state, &[&outline], true))
    }

    fn content_rect(&self) -> &units::LayoutRect {
        self.content_rect.get_or_init(|| {
            self.fragment
                .content_rect()
                .translate(self.containing_block_origin.to_vector())
                .to_webrender()
        })
    }

    fn padding_rect(&self) -> &units::LayoutRect {
        self.padding_rect.get_or_init(|| {
            self.fragment
                .padding_rect()
                .translate(self.containing_block_origin.to_vector())
                .to_webrender()
        })
    }

    fn margin_rect(&self) -> &units::LayoutRect {
        self.margin_rect.get_or_init(|| {
            self.fragment
                .margin_rect()
                .translate(self.containing_block_origin.to_vector())
                .to_webrender()
        })
    }

    fn border_edge_clip(
        &self,
        builder: &mut DisplayListBuilder,
        state: &TraversalState,
        force_clip_creation: bool,
    ) -> Option<ClipChainId> {
        if let Some(clip) = *self.border_edge_clip_chain_id.borrow() {
            return Some(clip);
        }

        let maybe_clip = self.shaped_clip(builder, state, LayoutSideOffsets::zero());
        let maybe_clip = maybe_clip.or_else(|| builder.maybe_create_clip(
            state,
            self.border_radius(),
            self.border_rect,
            force_clip_creation,
        ));
        *self.border_edge_clip_chain_id.borrow_mut() = maybe_clip;
        maybe_clip
    }

    fn padding_edge_clip(
        &self,
        builder: &mut DisplayListBuilder,
        state: &TraversalState,
        force_clip_creation: bool,
    ) -> Option<ClipChainId> {
        if let Some(clip) = *self.padding_edge_clip_chain_id.borrow() {
            return Some(clip);
        }

        let offsets = -self.fragment.border().to_webrender();
        let maybe_clip = self.shaped_clip(builder, state, offsets).or_else(|| {
            let radii = offset_radii(self.border_radius(), offsets);
            builder.maybe_create_clip(state, radii, *self.padding_rect(), force_clip_creation)
        });
        *self.padding_edge_clip_chain_id.borrow_mut() = maybe_clip;
        maybe_clip
    }

    fn content_edge_clip(
        &self,
        builder: &mut DisplayListBuilder,
        state: &TraversalState,
        force_clip_creation: bool,
    ) -> Option<ClipChainId> {
        if let Some(clip) = *self.content_edge_clip_chain_id.borrow() {
            return Some(clip);
        }

        let offsets = -(self.fragment.border() + self.fragment.padding()).to_webrender();
        let maybe_clip = self.shaped_clip(builder, state, offsets).or_else(|| {
            let radii = offset_radii(self.border_radius(), offsets);
            builder.maybe_create_clip(state, radii, *self.content_rect(), force_clip_creation)
        });
        *self.content_edge_clip_chain_id.borrow_mut() = maybe_clip;
        maybe_clip
    }

    /// Sanderling: the lines and the long glyphs of a formula.
    fn build_math(&self, builder: &mut DisplayListBuilder, state: &TraversalState) {
        let specific_layout_info = self.fragment.specific_layout_info();
        let Some(SpecificLayoutInfo::Math(drawing)) = specific_layout_info.as_deref() else {
            return;
        };
        let style = self.fragment.style();
        let origin = self.content_rect().min.to_vector();
        let bar_color = rgba(style.painted_color(|_| &Color::CurrentColor));
        for bar in &drawing.bars {
            let rect = bar.to_webrender().translate(origin);
            let common = builder.common_properties(state, rect, &style);
            builder.wr().push_rect(&common, rect, bar_color);
        }
        let glyph_color = rgba(style.painted_color(|style| style.get__webkit_text_fill_color()));
        for glyph in &drawing.glyphs {
            let rect = glyph.rect.to_webrender().translate(origin);
            let common = builder.common_properties(state, rect, &style);
            let glyphs: Vec<_> = glyph
                .pieces
                .iter()
                .map(|(index, x, y)| GlyphInstance {
                    index: *index,
                    point: rect.min + LayoutVector2D::new(*x, *y),
                })
                .collect();
            builder
                .wr()
                .push_text(&common, rect, &glyphs, glyph.font, glyph_color, None);
        }
    }

    fn build(&mut self, builder: &mut DisplayListBuilder, state: &TraversalState) {
        if builder.has_something_to_cover() {
            builder.cover_frames(state, self.border_rect, self.fragment.style());
        }
        if self
            .fragment
            .base
            .flags
            .contains(FragmentFlags::DO_NOT_PAINT)
        {
            return;
        }

        let sf = self
            .fragment
            .ensure_style_flags_with_style(self.fragment.style());
        self.build_backdrop_filter(builder, state);
        let is_native_widget = self.build_native_widget(builder, state);
        if !is_native_widget {
            self.build_background(builder, state);
        }
        self.build_box_shadow(builder, state);
        if !is_native_widget && !sf.contains(BoxStyleFlags::HAS_COLLAPSED_TABLE_BORDERS) {
            self.build_border(builder, state);
        }
        self.build_math(builder, state);

        if sf.contains(BoxStyleFlags::SCROLLS_VIA_INPUT) &&
            self.fragment.style().get_inherited_ui().pointer_events != PointerEvents::None
        {
            let mut inner_state = state.clone();
            inner_state.spatial_id = self
                .fragment
                .generated_scroll_tree_node_id()
                .unwrap_or(state.spatial_id);
            inner_state.clip_id = self.fragment.generated_clip_id().unwrap_or(state.clip_id);

            builder.push_hit_test(
                &inner_state,
                self.fragment
                    .scrollable_overflow()
                    .translate(self.containing_block_origin.to_vector())
                    .to_webrender(),
                self.fragment.style(),
            );
        }
    }

    fn build_background_for_painter(
        &mut self,
        builder: &mut DisplayListBuilder,
        state: &TraversalState,
        painter: &BackgroundPainter,
    ) {
        let b = painter.style.get_background();
        // Sanderling: the color is part of what images are blended with.
        let blends = b
            .background_blend_mode
            .0
            .iter()
            .take(b.background_image.0.len())
            .any(|blend_mode| blend_mode != &BackgroundBlendMode::Normal);
        if blends {
            Self::push_background_stacking_context(
                builder,
                state,
                BackgroundBlendMode::Normal,
                StackingContextFlags::IS_BLEND_CONTAINER,
            );
        }
        let background_color = painter
            .style
            .painted_color(|style| &style.get_background().background_color);
        let background_color = widgets::color_of_part(painter.style).unwrap_or(background_color);
        if background_color.alpha > 0.0 {
            // https://drafts.csswg.org/css-backgrounds/#background-color
            // “The background color is clipped according to the background-clip
            //  value associated with the bottom-most background image layer.”
            let layer_index = b.background_image.0.len() - 1;
            let bounds = painter.painting_area(self, builder, layer_index);
            let common = painter.common_properties(self, builder, state, layer_index, bounds);
            builder
                .wr()
                .push_rect(&common, bounds, rgba(background_color));

            // From <https://www.w3.org/TR/paint-timing/#sec-terminology>:
            // First paint ... includes non-default background paint and the enclosing box of an iframe.
            // The spec is vague. See also: https://github.com/w3c/paint-timing/issues/122
            if builder.needs_paint_timing_work() &&
                background_color != builder.shell_background_color
            {
                builder.mark_is_paintable();
            }
        }

        self.build_background_image(builder, state, painter);
        if blends {
            builder.wr().pop_stacking_context();
        }
    }

    fn build_backdrop_filter(&mut self, builder: &mut DisplayListBuilder, state: &TraversalState) {
        // https://drafts.fxtf.org/filter-effects-2/#BackdropFilterProperty
        // > ... unless the element it applies to is a document root element in
        // > the current browsing context.
        if self
            .fragment
            .base
            .flags
            .contains(FragmentFlags::IS_ROOT_ELEMENT)
        {
            return;
        }

        let style = self.fragment.style();
        let effects = style.get_effects();
        if effects.backdrop_filter.0.is_empty() {
            return;
        }
        // Sanderling: WebRender loses all that is behind such a filter when it paints into pictures
        // for a view transition. So the filters are left out until the transition ends.
        if builder.captures.is_some() {
            return;
        }

        let (filters, filter_datas) = webrender_filters(
            &effects.backdrop_filter.0,
            style,
            &builder.svg_filters,
            || self.border_rect,
        );

        let mut common = builder.common_properties(state, self.border_rect, style);
        if let Some(clip_chain_id) = self.border_edge_clip(builder, state, false) {
            common.clip_chain_id = clip_chain_id;
        }
        builder.wr().push_backdrop_filter(&common, &filters, &filter_datas);
    }

    fn build_background(&mut self, builder: &mut DisplayListBuilder, state: &TraversalState) {
        let flags = self.fragment.base.flags;

        // The root element's background is painted separately as it might inherit the `<body>`'s
        // background.
        if flags.intersects(FragmentFlags::IS_ROOT_ELEMENT) {
            return;
        }
        // If the `<body>` background was inherited by the root element, don't paint it again here.
        if !builder.paint_body_background &&
            flags.intersects(FragmentFlags::IS_BODY_ELEMENT_OF_HTML_ELEMENT_ROOT)
        {
            return;
        }

        // If this BoxFragment does not paint a background, do nothing.
        if let BackgroundMode::None = self.fragment.background_mode {
            return;
        }

        // Paint all extra backgrounds for this BoxFragment. These are painted first, as that's
        // the order that they are expected to be painted for table cells (where this feature
        // is used).
        if let BackgroundMode::Extra(ref extra_backgrounds) = self.fragment.background_mode {
            for extra_background in extra_backgrounds {
                let positioning_area = extra_background.rect;
                let painter = BackgroundPainter {
                    style: &extra_background.style.borrow_mut(),
                    painting_area_override: None,
                    positioning_area_override: Some(
                        positioning_area
                            .translate(self.containing_block_origin.to_vector())
                            .to_webrender(),
                    ),
                };
                self.build_background_for_painter(builder, state, &painter);
            }
        }

        let painter = BackgroundPainter {
            style: self.fragment.style(),
            painting_area_override: None,
            positioning_area_override: None,
        };
        self.build_background_for_painter(builder, state, &painter);
    }

    fn push_background_stacking_context(
        builder: &mut DisplayListBuilder,
        state: &TraversalState,
        blend_mode: BackgroundBlendMode,
        flags: StackingContextFlags,
    ) {
        let spatial_id = builder.spatial_id(state.spatial_id);
        builder.wr().push_stacking_context(
            spatial_id,
            PrimitiveFlags::default(),
            None,
            TransformStyle::Flat,
            blend_mode.to_webrender(),
            &[],
            &[],
            RasterSpace::Screen,
            flags,
            None,
        );
    }

    fn build_background_image(
        &self,
        builder: &mut DisplayListBuilder,
        state: &TraversalState,
        painter: &BackgroundPainter,
    ) {
        let style = painter.style;
        let b = style.get_background();
        let node = self.fragment.base.tag.map(|tag| tag.node);
        // Reverse because the property is top layer first, we want to paint bottom layer first.
        for (index, image) in b.background_image.0.iter().enumerate().rev() {
            let Ok(resolved_image) = builder.image_resolver.resolve_image(node, image) else {
                continue;
            };
            match resolved_image {
                ResolvedImage::Gradient(_) | ResolvedImage::Color(_) => {
                    let intrinsic = NaturalSizes::empty();
                    let Some(layer) =
                        &background::layout_layer(self, painter, builder, state, index, intrinsic)
                    else {
                        continue;
                    };

                    let needs_blending = layer.blend_mode != BackgroundBlendMode::Normal;
                    if needs_blending {
                        Self::push_background_stacking_context(
                            builder,
                            state,
                            layer.blend_mode,
                            Default::default(),
                        );
                    }

                    match resolved_image {
                        ResolvedImage::Gradient(gradient) => {
                            match gradient::build(style, gradient, layer.tile_size, builder) {
                                WebRenderGradient::Linear(linear_gradient) => {
                                    builder.wr().push_gradient(
                                        &layer.common,
                                        layer.bounds,
                                        linear_gradient,
                                        layer.tile_size,
                                        layer.tile_spacing,
                                    )
                                },
                                WebRenderGradient::Radial(radial_gradient) => {
                                    builder.wr().push_radial_gradient(
                                        &layer.common,
                                        layer.bounds,
                                        radial_gradient,
                                        layer.tile_size,
                                        layer.tile_spacing,
                                    )
                                },
                                WebRenderGradient::Conic(conic_gradient) => {
                                    builder.wr().push_conic_gradient(
                                        &layer.common,
                                        layer.bounds,
                                        conic_gradient,
                                        layer.tile_size,
                                        layer.tile_spacing,
                                    )
                                },
                            }
                        },
                        ResolvedImage::Color(color) => {
                            let color = rgba(style.resolve_color(color));
                            builder.wr().push_rect(&layer.common, layer.bounds, color);
                        },
                        _ => {},
                    }

                    if needs_blending {
                        builder.wr().pop_stacking_context();
                    }

                    if builder.needs_paint_timing_work() {
                        builder
                            .paint_timing_handler
                            .check_if_paintable(layer.bounds, state.accumulated_opacity);
                    }
                },
                ResolvedImage::Image { image, size, url } => {
                    // FIXME: https://drafts.csswg.org/css-images-4/#the-image-resolution
                    let dppx = 1.0;
                    let intrinsic =
                        NaturalSizes::of_image(&image, size.width / dppx, size.height / dppx);
                    let mut layer =
                        background::layout_layer(self, painter, builder, state, index, intrinsic);

                    let scale = builder.device_pixel_ratio.get();
                    let mut image_rendering = style.get_image_rendering().to_webrender();
                    if let Some(layer) = &mut layer &&
                        background::snap_pattern(self, painter, builder, index, size, layer)
                    {
                        image_rendering = wr::ImageRendering::Pixelated;
                    }
                    let default_size: DeviceIntSize =
                        size_of_picture(size.width * scale, size.height * scale);
                    let preferred_size = layer.as_ref().map(|layer| {
                        size_of_picture(
                            layer.tile_size.width * scale,
                            layer.tile_size.height * scale,
                        )
                    });

                    let Some(image_key) = builder.image_resolver.image_key_from_cached_image(
                        &image,
                        preferred_size.unwrap_or(default_size),
                        node,
                    ) else {
                        continue;
                    };

                    if let Some(layer) = layer {
                        let needs_blending = layer.blend_mode != BackgroundBlendMode::Normal;
                        if needs_blending {
                            Self::push_background_stacking_context(
                            builder,
                            state,
                            layer.blend_mode,
                            Default::default(),
                        );
                        }

                        if layer.repeat {
                            builder.wr().push_repeating_image(
                                &layer.common,
                                layer.bounds,
                                layer.tile_size,
                                layer.tile_spacing,
                                image_rendering,
                                wr::AlphaType::PremultipliedAlpha,
                                image_key,
                                wr::ColorF::WHITE,
                            )
                        } else {
                            builder.wr().push_image(
                                &layer.common,
                                layer.bounds,
                                image_rendering,
                                wr::AlphaType::PremultipliedAlpha,
                                image_key,
                                wr::ColorF::WHITE,
                            )
                        }

                        if needs_blending {
                            builder.wr().pop_stacking_context();
                        }

                        if builder.needs_paint_timing_work() &&
                            builder
                                .paint_timing_handler
                                .check_if_paintable(layer.bounds, state.accumulated_opacity)
                        {
                            // From <https://www.w3.org/TR/paint-timing/#sec-terminology>:
                            // An element target is contentful when one or more of the following apply:
                            // > target has a background-image which is a contentful image, and its used
                            // > background-size has non-zero width and height values.
                            builder.mark_is_contentful();

                            let natural_width = Some(Au::from_f32_px(size.width / dppx));
                            let natural_height = Some(Au::from_f32_px(size.height / dppx));
                            builder.collect_image_record(
                                state,
                                layer.bounds,
                                layer.common.clip_rect,
                                self.fragment.base.tag,
                                Some(url),
                                natural_width,
                                natural_height,
                                image.load_time(),
                            );

                            builder.collect_container_timing_record(
                                state,
                                &state.container_timing_roots_including(self.fragment),
                                self.fragment.base.tag.or(state.containing_element_tag),
                                layer.bounds,
                                layer.common.clip_rect,
                                natural_width,
                                natural_height,
                            );
                        }
                    }
                },
            }
        }

    }

    fn build_border_side(&self, style_color: BorderStyleColor) -> wr::BorderSide {
        wr::BorderSide {
            color: rgba(style_color.color),
            style: match style_color.style {
                BorderStyle::None => wr::BorderStyle::None,
                BorderStyle::Solid => wr::BorderStyle::Solid,
                BorderStyle::Double => wr::BorderStyle::Double,
                BorderStyle::Dotted => wr::BorderStyle::Dotted,
                BorderStyle::Dashed => wr::BorderStyle::Dashed,
                BorderStyle::Hidden => wr::BorderStyle::Hidden,
                BorderStyle::Groove => wr::BorderStyle::Groove,
                BorderStyle::Ridge => wr::BorderStyle::Ridge,
                BorderStyle::Inset => wr::BorderStyle::Inset,
                BorderStyle::Outset => wr::BorderStyle::Outset,
            },
        }
    }

    fn build_collapsed_table_borders(
        &self,
        builder: &mut DisplayListBuilder,
        state: &TraversalState,
    ) {
        if self
            .fragment
            .base
            .flags
            .contains(FragmentFlags::DO_NOT_PAINT)
        {
            return;
        }

        let layout_info = self.fragment.specific_layout_info();
        let Some(SpecificLayoutInfo::TableGridWithCollapsedBorders(table_info)) =
            layout_info.as_deref()
        else {
            return;
        };
        let mut common =
            builder.common_properties(state, units::LayoutRect::default(), self.fragment.style());
        let radius = wr::BorderRadius::default();
        let mut column_sum = Au::zero();
        for (x, column_size) in table_info.track_sizes.x.iter().enumerate() {
            let mut row_sum = Au::zero();
            for (y, row_size) in table_info.track_sizes.y.iter().enumerate() {
                let left_border = &table_info.collapsed_borders.x[x][y];
                let right_border = &table_info.collapsed_borders.x[x + 1][y];
                let top_border = &table_info.collapsed_borders.y[y][x];
                let bottom_border = &table_info.collapsed_borders.y[y + 1][x];
                let details = wr::BorderDetails::Normal(wr::NormalBorder {
                    left: self.build_border_side(left_border.style_color.clone()),
                    right: self.build_border_side(right_border.style_color.clone()),
                    top: self.build_border_side(top_border.style_color.clone()),
                    bottom: self.build_border_side(bottom_border.style_color.clone()),
                    radius,
                    do_aa: true,
                });
                let mut border_widths = PhysicalSides::new(
                    top_border.width,
                    right_border.width,
                    bottom_border.width,
                    left_border.width,
                );
                let left_adjustment = if x == 0 {
                    -border_widths.left / 2
                } else {
                    std::mem::take(&mut border_widths.left) / 2
                };
                let top_adjustment = if y == 0 {
                    -border_widths.top / 2
                } else {
                    std::mem::take(&mut border_widths.top) / 2
                };
                let origin =
                    PhysicalPoint::new(column_sum + left_adjustment, row_sum + top_adjustment);
                let size = PhysicalSize::new(
                    *column_size - left_adjustment + border_widths.right / 2,
                    *row_size - top_adjustment + border_widths.bottom / 2,
                );
                let border_rect = PhysicalRect::new(origin, size)
                    .translate(self.fragment.content_rect().origin.to_vector())
                    .translate(self.containing_block_origin.to_vector())
                    .to_webrender();
                common.clip_rect = border_rect;
                builder.wr().push_border(
                    &common,
                    border_rect,
                    border_widths.to_webrender(),
                    details,
                );
                row_sum += *row_size;
            }
            column_sum += *column_size;
        }
    }

    fn build_border(&mut self, builder: &mut DisplayListBuilder, state: &TraversalState) {
        // Sanderling: fast-exit before touching `rare_data`, `style.get_border()`, or `.to_webrender()`.
        if self.fragment.border() == PhysicalSides::zero() {
            return;
        }
        if self.fragment.has_collapsed_borders() {
            // Avoid painting borders for tables and table parts in collapsed-borders mode,
            // since the resulting collapsed borders are painted on their own in a special way.
            return;
        }

        let style = self.fragment.style();
        let border = style.get_border();
        let border_widths = self.fragment.border().to_webrender();

        // `border-image` replaces an element's border entirely.
        if self.build_border_image(builder, state, border, border_widths) {
            return;
        }

        let style_color = BorderStyleColor::from_style(style);
        if self.build_shaped_border(builder, state, &style_color, border_widths) {
            return;
        }
        let details = wr::BorderDetails::Normal(wr::NormalBorder {
            top: self.build_border_side(style_color.top),
            right: self.build_border_side(style_color.right),
            bottom: self.build_border_side(style_color.bottom),
            left: self.build_border_side(style_color.left),
            radius: self.border_radius(),
            do_aa: true,
        });
        let common = builder.common_properties(state, self.border_rect, style);
        let border_widths = snap_wide_borders(
            self.border_rect,
            border_widths,
            builder.device_pixel_ratio.get(),
        );
        builder
            .wr()
            .push_border(&common, self.border_rect, border_widths, details)
    }

    /// Sanderling: the border of a box with a `corner-shape`. WebRender only knows round corners.
    /// Every style but `double` looks like `solid` there.
    fn build_shaped_border(
        &self,
        builder: &mut DisplayListBuilder,
        state: &TraversalState,
        sides: &PhysicalSides<BorderStyleColor>,
        widths: LayoutSideOffsets,
    ) -> bool {
        let Some(outer) = self.shaped_outline(LayoutSideOffsets::zero()) else {
            return false;
        };
        let inside = |share: f32| self.shaped_outline(-(widths * share));
        let Some(inner) = inside(1.) else {
            return false;
        };
        let drawn = [
            (&sides.top, widths.top),
            (&sides.right, widths.right),
            (&sides.bottom, widths.bottom),
            (&sides.left, widths.left),
        ];
        let visible = || drawn.iter().filter(|(_, width)| *width > 0.);
        let mut ring = outer.without(inner);
        if visible().all(|(side, _)| side.style == BorderStyle::Double) &&
            let (Some(one), Some(two)) = (inside(1. / 3.), inside(2. / 3.))
        {
            ring = ring.without(one).without(two);
        }
        let style = self.fragment.style();
        let mut common = builder.common_properties(state, self.border_rect, style);
        let Some((first, _)) = visible().next() else {
            return true;
        };
        if visible().all(|(side, _)| side.color == first.color) {
            common.clip_chain_id = builder.clip_to_outlines(state, &[&ring], true);
            builder
                .wr()
                .push_rect(&common, self.border_rect, rgba(first.color));
            return true;
        }

        // Each side ends at lines from the corners of the box through those of the padding.
        let rect = self.border_rect;
        let share = (rect.width() / (widths.left + widths.right).max(0.01))
            .min(rect.height() / (widths.top + widths.bottom).max(0.01));
        let outer = Outline::of_rect(rect).lines.remove(0);
        let inner = LayoutRect::new(
            rect.min + LayoutVector2D::new(widths.left, widths.top) * share,
            rect.max - LayoutVector2D::new(widths.right, widths.bottom) * share,
        );
        let inner = Outline::of_rect(inner).lines.remove(0);
        for (index, (side, width)) in drawn.into_iter().enumerate() {
            if width <= 0. {
                continue;
            }
            let next = (index + 1) % 4;
            let part = Outline {
                lines: vec![vec![outer[index], outer[next], inner[next], inner[index]]],
                is_even_odd: false,
            };
            common.clip_chain_id = builder.clip_to_outlines(state, &[&ring, &part], true);
            builder
                .wr()
                .push_rect(&common, self.border_rect, rgba(side.color));
        }
        true
    }

    /// Add a display item for image borders if necessary.
    fn build_border_image(
        &self,
        builder: &mut DisplayListBuilder,
        state: &TraversalState,
        border: &Border,
        border_widths: SideOffsets2D<f32, LayoutPixel>,
    ) -> bool {
        let style = self.fragment.style();
        let border_style_struct = style.get_border();
        let border_image_outset =
            resolve_border_image_outset(border_style_struct.border_image_outset, border_widths);
        let border_image_area = self.border_rect.to_rect().outer_rect(border_image_outset);
        let border_image_size = border_image_area.size;
        let border_image_widths = resolve_border_image_width(
            &border_style_struct.border_image_width,
            border_widths,
            border_image_size,
            border_widths,
        );
        let border_image_repeat = &border_style_struct.border_image_repeat;
        let border_image_fill = border_style_struct.border_image_slice.fill;
        let border_image_slice = &border_style_struct.border_image_slice.offsets;
        let common = builder.common_properties(state, border_image_area.to_box2d(), style);

        let stops = Vec::new();
        let mut width = border_image_size.width;
        let mut height = border_image_size.height;
        let node = self.fragment.base.tag.map(|tag| tag.node);
        let source = match builder
            .image_resolver
            .resolve_image(node, &border.border_image_source)
        {
            Err(_) => return false,
            Ok(ResolvedImage::Image { image, size, .. }) => {
                let scale = builder.device_pixel_ratio.get();
                let raster_size = size_of_picture(size.width * scale, size.height * scale);
                let Some(key) =
                    builder
                        .image_resolver
                        .image_key_from_cached_image(&image, raster_size, node)
                else {
                    return false;
                };

                if builder.needs_paint_timing_work() &&
                    builder.paint_timing_handler.check_if_paintable(
                        Box2D::from_size(size.cast_unit()),
                        state.accumulated_opacity,
                    )
                {
                    // From <https://www.w3.org/TR/paint-timing/#contentful>:
                    // An element target is contentful when one or more of the following apply:
                    // > target has a background-image which is a contentful image,
                    // > and its used background-size has non-zero width and height values.
                    builder.mark_is_contentful();
                }

                width = size.width;
                height = size.height;
                let image_rendering = style.get_image_rendering().to_webrender();
                NinePatchBorderSource::Image(key, image_rendering)
            },
            Ok(ResolvedImage::Gradient(gradient)) => {
                match gradient::build(style, gradient, border_image_size, builder) {
                    WebRenderGradient::Linear(gradient) => {
                        NinePatchBorderSource::Gradient(gradient)
                    },
                    WebRenderGradient::Radial(gradient) => {
                        NinePatchBorderSource::RadialGradient(gradient)
                    },
                    WebRenderGradient::Conic(gradient) => {
                        NinePatchBorderSource::ConicGradient(gradient)
                    },
                }
            },
            Ok(ResolvedImage::Color(color)) => {
                // NinePatchBorderSource doesn't support a lone color, so pretend that
                // its a linear gradient.
                let color = rgba(style.resolve_color(color));
                let gradient = builder.wr().create_gradient(
                    Point2D::zero(),
                    Point2D::zero(),
                    vec![
                        wr::GradientStop { offset: 0.0, color },
                        wr::GradientStop { offset: 1.0, color },
                    ],
                    wr::ExtendMode::Clamp,
                );
                NinePatchBorderSource::Gradient(gradient)
            },
        };

        let size = Size2D::new(width as i32, height as i32);

        // If the size of the border is zero or the size of the border image is zero, just
        // don't render anything. Zero-sized gradients cause problems in WebRender.
        if size.is_empty() || border_image_size.is_empty() {
            return true;
        }

        let details = BorderDetails::NinePatch(NinePatchBorder {
            source,
            width: size.width,
            height: size.height,
            slice: resolve_border_image_slice(border_image_slice, size),
            fill: border_image_fill,
            repeat_horizontal: border_image_repeat.0.to_webrender(),
            repeat_vertical: border_image_repeat.1.to_webrender(),
        });
        builder.wr().push_border(
            &common,
            border_image_area.to_box2d(),
            border_image_widths,
            details,
        );
        builder.wr().push_stops(&stops);
        true
    }

    fn build_outline(&self, builder: &mut DisplayListBuilder, state: &TraversalState) {
        let style = self.fragment.style();
        let outline = style.get_outline();
        if outline.outline_style.none_or_hidden() {
            return;
        }
        let width = outline.outline_width.0.to_f32_px();
        if width == 0.0 {
            return;
        }
        // <https://drafts.csswg.org/css-ui-3/#outline-offset>
        // > Negative values must cause the outline to shrink into the border box. Both
        // > the height and the width of outside of the shape drawn by the outline should
        // > not become smaller than twice the computed value of the outline-width
        // > property, to make sure that an outline can be rendered even with large
        // > negative values. User agents should apply this constraint independently in
        // > each dimension. If the outline is drawn as multiple disconnected shapes, this
        // > constraint applies to each shape separately.
        //
        // Changed for Sanderling: the browser's own ring around what has the focus is dark with a
        // light edge, as in Chromium. In the colour of the text, it could not be seen where that is
        // the colour of what is behind, such as for a button on a black page.
        if matches!(outline.outline_style, OutlineStyle::Auto) &&
            outline.outline_color.is_currentcolor()
        {
            let offset = outline.outline_offset.to_f32_px();
            let light = width / 3.0;
            let dark = width - light;
            let dark_color = AbsoluteColor::srgb_legacy(16, 16, 16, 1.0);
            self.build_ring(builder, state, offset + dark, dark, BorderStyle::Solid, dark_color);
            let light_color = AbsoluteColor::WHITE;
            self.build_ring(builder, state, offset + width, light, BorderStyle::Solid, light_color);
            return;
        }
        let border_style = match outline.outline_style {
            // TODO: treating 'auto' as 'solid' is allowed by the spec,
            // but we should do something better.
            OutlineStyle::Auto => BorderStyle::Solid,
            OutlineStyle::BorderStyle(s) => s,
        };
        let color = style.painted_color(|style| &style.get_outline().outline_color);
        let offset = outline.outline_offset.to_f32_px() + width;
        self.build_ring(builder, state, offset, width, border_style, color);
    }

    /// Sanderling: one line around the border, `offset` from it to its outer edge.
    fn build_ring(
        &self,
        builder: &mut DisplayListBuilder,
        state: &TraversalState,
        offset: f32,
        width: f32,
        style: BorderStyle,
        color: AbsoluteColor,
    ) {
        let outline_rect = self.border_rect.inflate(
            offset.max(-self.border_rect.width() / 2.0 + width),
            offset.max(-self.border_rect.height() / 2.0 + width),
        );
        let mut common = builder.common_properties(state, outline_rect, self.fragment.style());
        let around = |offset: f32| self.shaped_outline(SideOffsets2D::new_all_same(offset));
        if let (Some(outer), Some(inner)) = (around(offset), around(offset - width)) {
            common.clip_chain_id =
                builder.clip_to_outlines(state, &[&outer.without(inner)], true);
            builder.wr().push_rect(&common, outline_rect, rgba(color));
            return;
        }
        let widths = SideOffsets2D::new_all_same(width);
        let side = self.build_border_side(BorderStyleColor { style, color });
        let details = wr::BorderDetails::Normal(wr::NormalBorder {
            top: side,
            right: side,
            bottom: side,
            left: side,
            radius: offset_radii(self.border_radius(), SideOffsets2D::new_all_same(offset)),
            do_aa: true,
        });
        builder
            .wr()
            .push_border(&common, outline_rect, widths, details)
    }

    /// Sanderling: the shadow of a box with a `corner-shape`, which the shadows of WebRender don't
    /// know. `area` is where it can be seen.
    fn build_shaped_shadow(
        &self,
        builder: &mut DisplayListBuilder,
        state: &TraversalState,
        shadow: &BoxShadow,
        area: LayoutRect,
    ) -> bool {
        let offset = LayoutVector2D::new(shadow.base.horizontal.px(), shadow.base.vertical.px());
        let spread = SideOffsets2D::new_all_same(shadow.spread.px());
        let blur = shadow.base.blur.px();
        let border = self.fragment.border().to_webrender();
        let reach = blur * 3. + offset.x.abs().max(offset.y.abs()) + 1.;
        let outlines = if shadow.inset {
            let edge = self.shaped_outline(-border);
            let hole = self.shaped_outline(-(border + spread));
            let around = Outline::of_rect(area.inflate(reach, reach));
            edge.zip(hole)
                .map(|(edge, hole)| (around.without(hole.translate(offset)), edge))
        } else {
            let edge = self.shaped_outline(SideOffsets2D::zero());
            let around = Outline::of_rect(area.union(&self.border_rect).inflate(1., 1.));
            edge.zip(self.shaped_outline(spread))
                .map(|(edge, shape)| (shape.translate(offset), around.without(edge)))
        };
        let Some((shape, visible)) = outlines else {
            return false;
        };
        if shape.lines.is_empty() || visible.lines.is_empty() {
            return true;
        }
        let style = self.fragment.style();
        let color = rgba(style.resolve_color(&shadow.base.color));
        let bounds = shape.bounds();
        let mut common = builder.common_properties(state, bounds, style);
        if blur <= 0. {
            common.clip_chain_id = builder.clip_to_outlines(state, &[&shape, &visible], true);
            builder.wr().push_rect(&common, bounds, color);
            return true;
        }
        let clip = builder.clip_to_outlines(state, &[&visible], true);
        let spatial_id = builder.spatial_id(state.spatial_id);
        builder.wr().push_stacking_context(
            spatial_id,
            PrimitiveFlags::default(),
            Some(clip),
            TransformStyle::Flat,
            wr::MixBlendMode::Normal,
            &[wr::FilterOp::Blur(blur / 2., blur / 2.)],
            &[],
            RasterSpace::Screen,
            StackingContextFlags::empty(),
            None,
        );
        common.clip_chain_id = builder.clip_to_outlines(state, &[&shape], false);
        builder.wr().push_rect(&common, bounds, color);
        builder.wr().pop_stacking_context();
        true
    }

    fn build_box_shadow(&self, builder: &mut DisplayListBuilder, state: &TraversalState) {
        let style = self.fragment.style();
        let box_shadows = &style.get_effects().box_shadow.0;
        if box_shadows.is_empty() {
            return;
        }

        // Note: According to CSS-BACKGROUNDS, box shadows render in *reverse* order (front to back).
        for box_shadow in box_shadows.iter().rev() {
            let (rect, clip_mode) = if box_shadow.inset {
                (*self.padding_rect(), BoxShadowClipMode::Inset)
            } else {
                (self.border_rect, BoxShadowClipMode::Outset)
            };

            let offset = LayoutVector2D::new(
                box_shadow.base.horizontal.px(),
                box_shadow.base.vertical.px(),
            );
            let spread = box_shadow.spread.px();
            let blur = box_shadow.base.blur.px();
            let clip_rect = match clip_mode {
                // Inset shadows are always inside the rect.
                BoxShadowClipMode::Inset => rect,
                // Match webrender's box_shadow.rs Gaussian blur inflation.
                // (BLUR_SAMPLE_SCALE * blur).ceil(). BLUR_SAMPLE_SCALE is 3.0.
                BoxShadowClipMode::Outset => {
                    let extra_size_from_blur = (blur * 3.0).ceil();
                    rect.translate(offset)
                        .inflate(spread, spread)
                        .inflate(extra_size_from_blur, extra_size_from_blur)
                },
            };
            if self.build_shaped_shadow(builder, state, box_shadow, clip_rect) {
                continue;
            }
            let border_radius = match clip_mode {
                BoxShadowClipMode::Inset => {
                    // The `border-radius` value applies to the border box, but inset shadows
                    // use the padding box instead. So we need to shrink the `border-radius`
                    // by the border widths.
                    offset_radii(self.border_radius(), -self.fragment.border().to_webrender())
                },
                BoxShadowClipMode::Outset => self.border_radius(),
            };
            let shadow_radius = offset_radii(
                border_radius,
                SideOffsets2D::new_all_same(match clip_mode {
                    BoxShadowClipMode::Inset => -spread,
                    BoxShadowClipMode::Outset => spread,
                }),
            );
            let common = builder.common_properties(state, clip_rect, style);
            builder.wr().push_box_shadow(
                &common,
                rect,
                offset,
                rgba(style.resolve_color(&box_shadow.base.color)),
                blur,
                spread,
                border_radius,
                shadow_radius,
                clip_mode,
            );
        }
    }
}

fn rgba(color: AbsoluteColor) -> wr::ColorF {
    let rgba = color.to_color_space(ColorSpace::Srgb);
    wr::ColorF::new(
        rgba.components.0.clamp(0.0, 1.0),
        rgba.components.1.clamp(0.0, 1.0),
        rgba.components.2.clamp(0.0, 1.0),
        rgba.alpha.clamp(0.0, 1.0),
    )
}

/// Sanderling: a piece of vertical text and the space around it in which it is horizontal. That
/// space starts at the corner where the text starts and its letters have their tops.
struct TurnedText {
    origin: PhysicalPoint<Au>,
    advance: Au,
    height: Au,
    /// Whether the text goes from bottom to top, as with `writing-mode: sideways-lr`.
    is_upwards: bool,
}

impl TurnedText {
    fn new(area: PhysicalRect<Au>, writing_mode: WritingMode) -> Self {
        let is_upwards = goes_upwards(writing_mode);
        Self {
            origin: match is_upwards {
                true => PhysicalPoint::new(area.min_x(), area.max_y()),
                false => PhysicalPoint::new(area.max_x(), area.min_y()),
            },
            advance: area.height(),
            height: area.width(),
            is_upwards,
        }
    }

    fn rect(&self) -> PhysicalRect<Au> {
        PhysicalRect::new(
            PhysicalPoint::zero(),
            PhysicalSize::new(self.advance, self.height),
        )
    }

    fn turn_rect(&self, rect: &PhysicalRect<Au>) -> PhysicalRect<Au> {
        let origin = match self.is_upwards {
            true => PhysicalPoint::new(self.origin.y - rect.max_y(), rect.min_x() - self.origin.x),
            false => PhysicalPoint::new(rect.min_y() - self.origin.y, self.origin.x - rect.max_x()),
        };
        PhysicalRect::new(origin, PhysicalSize::new(rect.height(), rect.width()))
    }

    fn turn_vector(&self, vector: LayoutVector2D) -> LayoutVector2D {
        match self.is_upwards {
            true => LayoutVector2D::new(-vector.y, vector.x),
            false => LayoutVector2D::new(vector.y, -vector.x),
        }
    }

    /// A quarter turn. It is written down, as a sine and cosine would not be exactly 0 and 1.
    fn transform(&self) -> units::LayoutTransform {
        let sine = if self.is_upwards { -1. } else { 1. };
        units::LayoutTransform::new_2d(0., sine, -sine, 0., 0., 0.)
    }
}

/// Sanderling: like [`collect_glyphs`], for letters that stand upright below each other.
fn collect_upright_glyphs(
    glyphs: &mut Vec<GlyphInstance>,
    shaped_text_slices: &[Arc<ShapedTextSlice>],
    origin: PhysicalPoint<Au>,
    justification_adjustment: Au,
) -> (Au, bool) {
    glyphs.clear();
    let mut largest_advance = Au::zero();
    let mut entirely_white_space = true;
    let mut pen = origin;
    for slice in shaped_text_slices {
        entirely_white_space &= slice.all_white_space();
        for glyph in slice.glyphs() {
            let offset = glyph.offset().unwrap_or_default();
            glyphs.push(GlyphInstance {
                index: glyph.id(),
                point: LayoutPoint::new(
                    (pen.x + offset.x).to_f32_px(),
                    (pen.y + offset.y).to_f32_px(),
                ),
            });
            if glyph.char_is_word_separator() {
                pen.y += justification_adjustment;
            }
            pen.y += glyph.advance();
            largest_advance.max_assign(glyph.advance());
        }
    }
    (largest_advance, entirely_white_space)
}

/// Clear `glyphs` and fill it with a [`GlyphInstance`] for every glyph in the given
/// `shaped_text_slices`. Return a tuple that contains:
///
/// - The measure of the largest advance
/// - A boolean which is true if the slices only contained white space.
fn collect_glyphs(
    glyphs: &mut Vec<GlyphInstance>,
    shaped_text_slices: &[Arc<ShapedTextSlice>],
    baseline_origin: PhysicalPoint<Au>,
    justification_adjustment: Au,
) -> (Au, bool) {
    glyphs.clear();
    let total_glyphs: usize = shaped_text_slices
        .iter()
        .map(|slice| slice.glyph_count())
        .sum();
    glyphs.reserve(total_glyphs);

    let mut largest_advance = Au::zero();
    let mut entirely_white_space = true;
    let mut baseline_x = baseline_origin.x;
    let baseline_y = baseline_origin.y.to_f32_px();

    // Sanderling: hoist `baseline_y`, fast-path glyphs without offsets and non-justified text.
    if justification_adjustment == Au::zero() {
        for shaped_text_slice in shaped_text_slices {
            entirely_white_space &= shaped_text_slice.all_white_space();
            for glyph in shaped_text_slice.glyphs() {
                let point = match glyph.offset() {
                    Some(glyph_offset) => LayoutPoint::new(
                        baseline_x.to_f32_px() + glyph_offset.x.to_f32_px(),
                        baseline_y + glyph_offset.y.to_f32_px(),
                    ),
                    None => LayoutPoint::new(baseline_x.to_f32_px(), baseline_y),
                };
                glyphs.push(GlyphInstance {
                    index: glyph.id(),
                    point,
                });

                let advance = glyph.advance();
                baseline_x += advance;
                largest_advance.max_assign(advance);
            }
        }
    } else {
        for shaped_text_slice in shaped_text_slices {
            entirely_white_space &= shaped_text_slice.all_white_space();
            for glyph in shaped_text_slice.glyphs() {
                let point = match glyph.offset() {
                    Some(glyph_offset) => LayoutPoint::new(
                        baseline_x.to_f32_px() + glyph_offset.x.to_f32_px(),
                        baseline_y + glyph_offset.y.to_f32_px(),
                    ),
                    None => LayoutPoint::new(baseline_x.to_f32_px(), baseline_y),
                };
                glyphs.push(GlyphInstance {
                    index: glyph.id(),
                    point,
                });

                if glyph.char_is_word_separator() {
                    baseline_x += justification_adjustment;
                }

                let advance = glyph.advance();
                baseline_x += advance;
                largest_advance.max_assign(advance);
            }
        }
    }
    (largest_advance, entirely_white_space)
}

/// The most space that is left on each side of a letter that reaches into a line, as in Chromium.
const LARGEST_GAP_BESIDE_INK: f32 = 13.0;

/// Sanderling: the parts of a line below or above text that are beside the ink of the letters.
fn pieces_beside_ink(
    fragment: &TextFragment,
    glyphs: &[GlyphInstance],
    line: LayoutRect,
    baseline: f32,
    gap: f32,
) -> SmallVec<[LayoutRect; 4]> {
    let mut gaps: SmallVec<[(f32, f32); 8]> = glyphs
        .iter()
        .filter_map(|glyph| {
            // Outlines have their y axis up. Most glyphs have the same offset, which is none.
            let shift = glyph.point.y - baseline;
            let (upper, lower) = (
                baseline - line.min.y + shift,
                baseline - line.max.y + shift,
            );
            let round = |height: f32| (height * 64.0).round() / 64.0;
            let (left, right) =
                fragment
                    .font
                    .ink_between(glyph.index, round(lower), round(upper))?;
            Some((glyph.point.x + left - gap, glyph.point.x + right + gap))
        })
        .collect();
    gaps.sort_unstable_by(|one, other| one.0.total_cmp(&other.0));

    let mut pieces = SmallVec::new();
    let mut start = line.min.x;
    let mut push = |from: f32, to: f32| {
        if to > from {
            pieces.push(LayoutRect::new(
                LayoutPoint::new(from, line.min.y),
                LayoutPoint::new(to, line.max.y),
            ));
        }
    };
    for (left, right) in gaps {
        push(start, left.min(line.max.x));
        start = start.max(right);
    }
    push(start, line.max.x);
    pieces
}

/// Sanderling: the size in which a picture is asked for. A drawing with an extreme shape can come out
/// larger than any number of pixels.
fn size_of_picture(width: f32, height: f32) -> DeviceIntSize {
    let side = |side: f32| if side.is_nan() { 0 } else { side.clamp(0., 1e6) as i32 };
    DeviceIntSize::new(side(width), side(height))
}

/// The position of an underline relative to the top of the text fragment box.
/// <https://drafts.csswg.org/css-text-decor-4/#text-underline-position-property>
/// <https://drafts.csswg.org/css-text-decor-4/#underline-offset>
fn underline_position(font_metrics: &FontMetrics, underline_offset: AuOrAuto) -> Au {
    // `text-underline-offset` sets the offset of underlines from their "zero position".
    // TODO: Now we always set the "zero position" at the baseline, this will need refinement
    // once we support `text-underline-position`.
    let zero_position = font_metrics.ascent;
    zero_position +
        match underline_offset {
            AuOrAuto::Auto => -font_metrics.underline_offset,
            AuOrAuto::LengthPercentage(offset) => offset,
        }
}

/// Given a set of corner radii for a rectangle, this function returns the corresponding radii
/// for the [outer rectangle][`Rect::outer_rect`] resulting from expanding the original
/// rectangle by the given offsets.
fn offset_radii(mut radii: BorderRadius, offsets: LayoutSideOffsets) -> BorderRadius {
    let expand = |radius: &mut f32, offset: f32| {
        // For negative offsets, just shrink the radius by that amount.
        if offset < 0.0 {
            *radius = (*radius + offset).max(0.0);
            return;
        }

        // For positive offsets, expand the radius by that amount. But only if the
        // radius is positive, in order to preserve sharp corners.
        // TODO: this behavior is not continuous, we should use this algorithm instead:
        // https://github.com/w3c/csswg-drafts/issues/7103#issuecomment-3357331922
        if *radius > 0.0 {
            *radius += offset;
        }
    };
    if offsets.left != 0.0 {
        expand(&mut radii.top_left.width, offsets.left);
        expand(&mut radii.bottom_left.width, offsets.left);
    }
    if offsets.right != 0.0 {
        expand(&mut radii.top_right.width, offsets.right);
        expand(&mut radii.bottom_right.width, offsets.right);
    }
    if offsets.top != 0.0 {
        expand(&mut radii.top_left.height, offsets.top);
        expand(&mut radii.top_right.height, offsets.top);
    }
    if offsets.bottom != 0.0 {
        expand(&mut radii.bottom_right.height, offsets.bottom);
        expand(&mut radii.bottom_left.height, offsets.bottom);
    }
    radii
}

/// Sanderling: the widths of a border in whole device pixels. Thick ones do not have to be that in
/// layout, see `snap_as_border_width` in Stylo. They end where WebRender puts the edge of a box
/// that lies against them, so that there is no gap.
fn snap_wide_borders(
    rect: LayoutRect,
    widths: SideOffsets2D<f32, LayoutPixel>,
    scale: f32,
) -> SideOffsets2D<f32, LayoutPixel> {
    let snap = |edge: f32, width: f32, direction: f32| {
        let pixels = width * scale;
        if (pixels - pixels.round()).abs() < 0.02 {
            return width;
        }
        let outer = (edge * scale).round();
        let inner = ((edge + direction * width) * scale).round();
        (inner - outer).abs() / scale
    };
    SideOffsets2D::new(
        snap(rect.min.y, widths.top, 1.0),
        snap(rect.max.x, widths.right, -1.0),
        snap(rect.max.y, widths.bottom, -1.0),
        snap(rect.min.x, widths.left, 1.0),
    )
}

/// Resolve the WebRender border-image outset area from the style values.
fn resolve_border_image_outset(
    outset: BorderImageOutset,
    border: SideOffsets2D<f32, LayoutPixel>,
) -> SideOffsets2D<f32, LayoutPixel> {
    fn image_outset_for_side(outset: NonNegativeLengthOrNumber, border_width: f32) -> f32 {
        match outset {
            NonNegativeLengthOrNumber::Length(length) => length.px(),
            NonNegativeLengthOrNumber::Number(factor) => border_width * factor.0,
        }
    }

    SideOffsets2D::new(
        image_outset_for_side(outset.0, border.top),
        image_outset_for_side(outset.1, border.right),
        image_outset_for_side(outset.2, border.bottom),
        image_outset_for_side(outset.3, border.left),
    )
}

/// Resolve the WebRender border-image width from the style values.
fn resolve_border_image_width(
    width: &BorderImageWidth,
    border: SideOffsets2D<f32, LayoutPixel>,
    border_area: Size2D<f32, LayoutPixel>,
    auto: SideOffsets2D<f32, LayoutPixel>,
) -> SideOffsets2D<f32, LayoutPixel> {
    fn image_width_for_side(
        border_image_width: &BorderImageSideWidth,
        border_width: f32,
        total_length: f32,
        auto: f32,
    ) -> f32 {
        match border_image_width {
            BorderImageSideWidth::LengthPercentage(v) => {
                v.to_used_value(Au::from_f32_px(total_length)).to_f32_px()
            },
            BorderImageSideWidth::Number(x) => border_width * x.0,
            BorderImageSideWidth::Auto => auto,
        }
    }

    SideOffsets2D::new(
        image_width_for_side(&width.0, border.top, border_area.height, auto.top),
        image_width_for_side(&width.1, border.right, border_area.width, auto.right),
        image_width_for_side(&width.2, border.bottom, border_area.height, auto.bottom),
        image_width_for_side(&width.3, border.left, border_area.width, auto.left),
    )
}

/// Resolve the WebRender border-image slice from the style values.
fn resolve_border_image_slice(
    border_image_slice: &StyleRect<NonNegative<NumberOrPercentage>>,
    size: Size2D<i32, UnknownUnit>,
) -> SideOffsets2D<i32, DevicePixel> {
    fn resolve_percentage(value: NonNegative<NumberOrPercentage>, length: i32) -> i32 {
        match value.0 {
            NumberOrPercentage::Percentage(p) => (p.0 * length as f32).round() as i32,
            NumberOrPercentage::Number(n) => n.round() as i32,
        }
    }

    SideOffsets2D::new(
        resolve_percentage(border_image_slice.0, size.height),
        resolve_percentage(border_image_slice.1, size.width),
        resolve_percentage(border_image_slice.2, size.height),
        resolve_percentage(border_image_slice.3, size.width),
    )
}

pub(super) fn normalize_radii(rect: &units::LayoutRect, radius: &mut wr::BorderRadius) {
    // Normalize radii that add up to > 100%.
    // https://www.w3.org/TR/css-backgrounds-3/#corner-overlap
    // > Let f = min(L_i/S_i), where i ∈ {top, right, bottom, left},
    // > S_i is the sum of the two corresponding radii of the corners on side i,
    // > and L_top = L_bottom = the width of the box,
    // > and L_left = L_right = the height of the box.
    // > If f < 1, then all corner radii are reduced by multiplying them by f.
    let f = (rect.width() / (radius.top_left.width + radius.top_right.width))
        .min(rect.width() / (radius.bottom_left.width + radius.bottom_right.width))
        .min(rect.height() / (radius.top_left.height + radius.bottom_left.height))
        .min(rect.height() / (radius.top_right.height + radius.bottom_right.height));
    if f < 1.0 {
        radius.top_left *= f;
        radius.top_right *= f;
        radius.bottom_right *= f;
        radius.bottom_left *= f;
    }
}

/// <https://drafts.csswg.org/css-shapes-1/#valdef-shape-box-margin-box>
/// > The corner radii of this shape are determined by the corresponding
/// > border-radius and margin values. If the ratio of border-radius/margin is 1 or more,
/// > or margin is negative or zero, then the margin box corner radius is
/// > max(border-radius + margin, 0). If the ratio of border-radius/margin is less than 1,
/// > and margin is positive, then the margin box corner radius is
/// > border-radius + margin * (1 + (ratio-1)^3).
pub(super) fn compute_margin_box_radius(
    radius: wr::BorderRadius,
    layout_rect: LayoutSize,
    fragment: &BoxFragment,
) -> wr::BorderRadius {
    let style = fragment.style();
    let margin = style.physical_margin();
    let adjust_radius = |radius: f32, margin: f32| -> f32 {
        if margin <= 0. || (radius / margin) >= 1. {
            (radius + margin).max(0.)
        } else {
            radius + (margin * (1. + (radius / margin - 1.).powf(3.)))
        }
    };
    let compute_margin_radius = |radius: LayoutSize,
                                 layout_rect: LayoutSize,
                                 margin: Size2D<LengthPercentageOrAuto, UnknownUnit>|
     -> LayoutSize {
        let zero = LengthPercentage::zero();
        let width = margin
            .width
            .auto_is(|| &zero)
            .to_used_value(Au::from_f32_px(layout_rect.width));
        let height = margin
            .height
            .auto_is(|| &zero)
            .to_used_value(Au::from_f32_px(layout_rect.height));
        LayoutSize::new(
            adjust_radius(radius.width, width.to_f32_px()),
            adjust_radius(radius.height, height.to_f32_px()),
        )
    };
    wr::BorderRadius {
        top_left: compute_margin_radius(
            radius.top_left,
            layout_rect,
            Size2D::new(margin.left, margin.top),
        ),
        top_right: compute_margin_radius(
            radius.top_right,
            layout_rect,
            Size2D::new(margin.right, margin.top),
        ),
        bottom_left: compute_margin_radius(
            radius.bottom_left,
            layout_rect,
            Size2D::new(margin.left, margin.bottom),
        ),
        bottom_right: compute_margin_radius(
            radius.bottom_right,
            layout_rect,
            Size2D::new(margin.right, margin.bottom),
        ),
    }
}

impl BoxFragment {
    /// Sanderling: the `corner-shape` of the corners, if it makes a difference.
    fn corner_shapes(&self) -> Option<CornerShapes> {
        let style = self.style();
        let border = style.get_border();
        let shapes = [
            border.corner_top_left_shape.k,
            border.corner_top_right_shape.k,
            border.corner_bottom_right_shape.k,
            border.corner_bottom_left_shape.k,
        ];
        (shapes != [1.; 4]).then_some(shapes)
    }

    fn border_radius(&self) -> BorderRadius {
        let style = self.style();
        let border = style.get_border();
        if border.border_top_left_radius.0.is_zero() &&
            border.border_top_right_radius.0.is_zero() &&
            border.border_bottom_right_radius.0.is_zero() &&
            border.border_bottom_left_radius.0.is_zero()
        {
            return BorderRadius::zero();
        }

        let border_rect = self.border_rect();
        let resolve =
            |radius: &LengthPercentage, box_size: Au| radius.to_used_value(box_size).to_f32_px();
        let corner = |corner: &style::values::computed::BorderCornerRadius| {
            Size2D::new(
                resolve(&corner.0.width.0, border_rect.size.width),
                resolve(&corner.0.height.0, border_rect.size.height),
            )
        };

        let mut radius = wr::BorderRadius {
            top_left: corner(&border.border_top_left_radius),
            top_right: corner(&border.border_top_right_radius),
            bottom_right: corner(&border.border_bottom_right_radius),
            bottom_left: corner(&border.border_bottom_left_radius),
        };

        normalize_radii(&border_rect.to_webrender(), &mut radius);
        radius
    }
}

impl BaseFragment {
    #[inline]
    fn visit_fragment(&self, builder: &mut DisplayListBuilder) {
        let status = self.status.load(Ordering::Relaxed);
        if status == FragmentStatus::Clean as u8 {
            return;
        }
        self.visit_fragment_slow(status, builder);
    }

    #[cold]
    #[inline(never)]
    fn visit_fragment_slow(&self, status: u8, builder: &mut DisplayListBuilder) {
        if status == FragmentStatus::New as u8 {
            builder.reflow_statistics.rebuilt_fragment_count += 1;
        } else if status == FragmentStatus::StyleChanged as u8 {
            builder.reflow_statistics.restyle_fragment_count += 1;
        } else if status == FragmentStatus::OnlyDescendantsChanged as u8 {
            builder.reflow_statistics.only_descendants_changed_count += 1;
        } else {
            panic!("Unknown FragmentStatus value");
        }
        self.set_status(FragmentStatus::Clean);
    }
}
