/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{OnceCell, RefCell};
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock, Weak};

use app_units::{AU_PER_PX, Au};
use clip::Clip;
pub(crate) use clip::ClipId;
use euclid::{Box2D, Point2D, Rect, Scale, SideOffsets2D, Size2D, UnknownUnit, Vector2D};
use fonts::{FontMetrics, ShapedTextSlice};
use gradient::WebRenderGradient;
use layout_api::{CaretPlace, ReflowStatistics};
use paint_api::display_list::{PaintDisplayListInfo, SpatialTreeNodeInfo};
use rustc_hash::FxHashMap;
use servo_arc::Arc as ServoArc;
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_base::id::{PipelineId, ScrollTreeNodeId};
use servo_config::opts::{DiagnosticsLogging, DiagnosticsLoggingOption};
use servo_config::{pref, prefs};
use servo_geometry::MaxRect;
use servo_url::ServoUrl;
use smallvec::SmallVec;
use style::Zero;
use style::color::{AbsoluteColor, ColorSpace};
use style::computed_values::background_attachment::SingleComputedValue as BackgroundAttachment;
use style::computed_values::background_blend_mode::SingleComputedValue as BackgroundBlendMode;
use style::computed_values::border_image_outset::T as BorderImageOutset;
use style::computed_values::mix_blend_mode::T as ComputedMixBlendMode;
use style::computed_values::pointer_events::T as PointerEvents;
use style::computed_values::text_decoration_style::T as ComputedTextDecorationStyle;
use style::computed_values::text_decoration_thickness::T as TextDecorationThickness;
use style::dom::OpaqueNode;
use style::properties::ComputedValues;
use style::properties::longhands::visibility::computed_value::T as Visibility;
use style::properties::style_structs::Border;
use style::values::computed::basic_shape::ClipPath as ComputedClipPath;
use style::values::computed::image::Image as ComputedImageLayer;
use style::values::computed::{
    BorderImageSideWidth, BorderImageWidth, BorderStyle, LengthPercentage,
    NonNegativeLengthOrNumber, NumberOrPercentage, OutlineStyle,
};
use style::values::generics::NonNegative;
use style::values::generics::color::ColorOrAuto;
use style::values::generics::rect::Rect as StyleRect;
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

use crate::context::{ImageResolver, ResolveImageError, ResolvedImage};
use crate::display_list::background::BackgroundPainter;
use crate::display_list::conversions::FilterToWebRender;
pub(crate) use crate::display_list::conversions::ToWebRender;
use crate::display_list::paint_traversal::{
    DeferredStep8Item, PaintTraversalHandler, PaintTraversalScratch, TraversalState,
};
use crate::fades::{self, FadingFragment, Names};
use crate::fragment_tree::{
    BackgroundMode, BaseFragment, BoxFragment, BoxFragmentWithStyle, BoxStyleFlags,
    CumulativeContentRectCalculation, Fragment, FragmentFlags, FragmentStatus, FragmentTree,
    IFrameFragment, ImageFragment, PositioningFragment, SpecificLayoutInfo, Tag, TextFragment,
};
use crate::moves::MovingNodes;
use crate::geom::{
    AuOrAuto, LengthPercentageOrAuto, PhysicalPoint, PhysicalRect, PhysicalSides, PhysicalSize,
};
use crate::replaced::NaturalSizes;
use crate::style_ext::{BorderStyleColor, ComputedValuesExt};

mod background;
mod clip;
mod conversions;
mod gradient;
mod hit_test;
mod masks;
mod paint_timing_handler;
mod paint_traversal;
mod painted_region;
mod stacking_context;

pub(crate) use hit_test::{ClosestFragmentSearch, HitTest};
pub(crate) use masks::Masks;
pub(crate) use paint_timing_handler::{
    ContainerTimingRootChain, ContainerTimingRoots, PaintTimingHandler, PaintTimingTracking,
};
pub(crate) use stacking_context::*;

const INSERTION_POINT_LOGICAL_WIDTH: Au = Au(AU_PER_PX);

/// A color to use for the selection rectangle when the document isn't focused (does not
/// have system focus or its frame itself does not have focus).
///
/// TODO: This should eventually come from the system theme.
static UNFOCUSED_SELECTION_COLOR: LazyLock<AbsoluteColor> =
    LazyLock::new(|| AbsoluteColor::srgb_legacy(200, 200, 200, 1.0));

/// Sanderling: exact byte length of the trailing WebRender `DisplayItem` red zone appended
/// by `wr::DisplayListBuilder::end()`, probed once without forking `webrender_api`.
static DISPLAY_ITEM_RED_ZONE_LEN: LazyLock<usize> = LazyLock::new(|| {
    let mut probe = wr::DisplayListBuilder::new(wr::PipelineId::default());
    probe.begin();
    probe.end().1.into_data().0.items_data.len()
});

/// Sanderling: maximum entries retained per `LayoutThread` in the subtree display-list byte cache.
const MAX_DISPLAY_LIST_CACHE_ENTRIES: usize = 2048;

/// Sanderling: maximum total cached display-list item bytes per `LayoutThread`.
const MAX_DISPLAY_LIST_CACHE_BYTES: usize = 8 * 1024 * 1024;

/// Sanderling: maximum fragments walked per cached subtree so validation remains O(small).
const MAX_CACHED_SUBTREE_FRAGMENTS: u32 = 256;

/// Sanderling: minimum serialized WebRender byte length worth storing in the chunk cache.
const MIN_CACHED_CHUNK_BYTES: usize = 48;

/// Sanderling: minimum glyph count for a single-text-fragment `LineBox` to be cached
/// independently (multi-child line boxes are always eligible).
const MIN_CACHED_LINE_BOX_GLYPHS: usize = 8;

/// Sanderling: precomputed scroll-invariant effective clip state for each [`ClipId`] in
/// [`StackingContextTreeClipStore`].
#[derive(Clone, Copy)]
struct EffectiveClip {
    /// True if any non-mask clip in this chain has an empty rectangle (`min >= max`), or the
    /// intersection of same-spatial non-mask clips in this chain is empty. Nothing clipped by
    /// an empty chain can ever be visible at any scroll offset.
    is_empty: bool,
    /// Spatial node in which `rect` is valid, or `None` if no non-mask clip exists.
    spatial_id: Option<ScrollTreeNodeId>,
    /// Intersection of consecutive non-mask clip rects sharing `spatial_id`.
    rect: LayoutRect,
}

/// Sanderling: active non-scrollable cull bounds in the current fragment's coordinate space.
#[derive(Clone, Copy)]
enum CullRect {
    Empty,
    Rect(LayoutRect),
    None,
}

#[inline]
fn layout_rect_is_empty(rect: &LayoutRect) -> bool {
    rect.min.x >= rect.max.x ||
        rect.min.y >= rect.max.y ||
        rect.min.x.is_nan() ||
        rect.min.y.is_nan() ||
        rect.max.x.is_nan() ||
        rect.max.y.is_nan()
}

#[inline]
fn intersect_layout_rects(a: &LayoutRect, b: &LayoutRect) -> LayoutRect {
    LayoutRect::new(
        LayoutPoint::new(a.min.x.max(b.min.x), a.min.y.max(b.min.y)),
        LayoutPoint::new(a.max.x.min(b.max.x), a.max.y.min(b.max.y)),
    )
}

#[inline]
fn layout_rects_disjoint(a: &LayoutRect, b: &LayoutRect) -> bool {
    a.max.x <= b.min.x || a.min.x >= b.max.x || a.max.y <= b.min.y || a.min.y >= b.max.y
}

fn compute_effective_clip(clip: &Clip, effective_clips: &[EffectiveClip]) -> EffectiveClip {
    let parent = if clip.parent_clip_id == ClipId::INVALID {
        None
    } else {
        Some(effective_clips[clip.parent_clip_id.0])
    };
    let parent_empty = parent.is_some_and(|p| p.is_empty);

    if clip.mask.is_some() {
        return parent.unwrap_or(EffectiveClip {
            is_empty: false,
            spatial_id: None,
            rect: LayoutRect::zero(),
        });
    }

    let clip_empty = layout_rect_is_empty(&clip.rect);
    let (spatial_id, rect) = match parent {
        Some(p) if p.spatial_id == Some(clip.parent_scroll_node_id) => (
            Some(clip.parent_scroll_node_id),
            intersect_layout_rects(&p.rect, &clip.rect),
        ),
        _ => (Some(clip.parent_scroll_node_id), clip.rect),
    };
    let is_empty = parent_empty || clip_empty || layout_rect_is_empty(&rect);
    EffectiveClip {
        is_empty,
        spatial_id,
        rect,
    }
}

/// Sanderling: which WebRender builder currently receives `DisplayListBuilder::wr()` calls.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ActiveWrTarget {
    Header,
    Items,
    Record,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CachedChunkKind {
    StackingContext {
        is_real_sc: bool,
        in_3d_context: bool,
    },
    StackingContainer {
        is_block_level: bool,
    },
    LineBox,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CachedChunkMeta {
    kind: CachedChunkKind,
    origin_x: i32,
    origin_y: i32,
    wr_spatial_id: SpatialId,
    wr_clip_chain_id: ClipChainId,
}

enum CachedFragmentWeak {
    Box(Weak<BoxFragment>),
    Positioning(Weak<PositioningFragment>),
}

impl CachedFragmentWeak {
    #[inline]
    fn is_alive(&self) -> bool {
        match self {
            Self::Box(w) => w.strong_count() > 0,
            Self::Positioning(w) => w.strong_count() > 0,
        }
    }

    #[inline]
    fn matches_box(&self, fragment: &Arc<BoxFragment>) -> bool {
        match self {
            Self::Box(w) => {
                w.strong_count() > 0 && std::ptr::eq(w.as_ptr(), Arc::as_ptr(fragment))
            },
            Self::Positioning(_) => false,
        }
    }

    #[inline]
    fn matches_positioning(&self, fragment: &Arc<PositioningFragment>) -> bool {
        match self {
            Self::Positioning(w) => {
                w.strong_count() > 0 && std::ptr::eq(w.as_ptr(), Arc::as_ptr(fragment))
            },
            Self::Box(_) => false,
        }
    }
}

/// Sanderling: run-length encoded `ComputedValues` strong guard preventing pointer ABA and
/// catching 100% of repaint-only `repair_style` mutations (including `SharedInlineStyles` on
/// `TextFragment` and `display: contents`).
struct StyleGuardRun {
    style: ServoArc<ComputedValues>,
    count: u16,
}

struct CachedDisplayChunk {
    fragment: CachedFragmentWeak,
    meta: CachedChunkMeta,
    style_guards: SmallVec<[StyleGuardRun; 4]>,
    visited_count: u32,
    sc_count: u32,
    bytes: Vec<u8>,
}

enum CachedEntry {
    Hit(CachedDisplayChunk),
    Uncacheable {
        fragment: CachedFragmentWeak,
        meta: CachedChunkMeta,
    },
}

impl CachedEntry {
    #[inline]
    fn is_alive(&self) -> bool {
        match self {
            Self::Hit(chunk) => chunk.fragment.is_alive(),
            Self::Uncacheable { fragment, .. } => fragment.is_alive(),
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum CacheLookup {
    Hit,
    Uncacheable,
    Miss,
}

/// Sanderling: per-`LayoutThread` Blink-style subtree display-list byte-slice cache and
/// reusable WebRender chunk builders.
#[derive(Default)]
struct DisplayListChunkCache {
    entries: FxHashMap<usize, CachedEntry>,
    cached_bytes: usize,
    dpr_bits: u32,
    pipeline_id: wr::PipelineId,
    item_wr: Option<wr::DisplayListBuilder>,
    record_wr: Option<wr::DisplayListBuilder>,
    assembled_items: Vec<u8>,
}

/// Sanderling: reusable scratch buffers persisted across display list builds on
/// [`crate::layout_impl::LayoutThread`] to avoid per-frame `Vec` allocations.
#[derive(Default)]
pub(crate) struct DisplayListScratch {
    pub(crate) clip_map: Vec<ClipChainId>,
    effective_clips: Vec<EffectiveClip>,
    pub(crate) glyph_buffer: Vec<GlyphInstance>,
    pub(crate) painted_frames: Vec<(ScrollTreeNodeId, LayoutRect)>,
    pub(crate) traversal: PaintTraversalScratch,
    chunk_cache: DisplayListChunkCache,
}

pub(crate) struct DisplayListBuilder<'a> {
    /// The [`FragmentTree`] that we are building a display list for.
    fragment_tree: &'a FragmentTree,

    /// The current [`ScrollTreeNodeId`] for this [`DisplayListBuilder`]. This is
    /// necessary because some pieces of fragments as backgrounds with
    /// `background-attachment: fixed` need to not scroll while the rest of the fragment
    /// does.
    current_reference_frame_scroll_node_id: ScrollTreeNodeId,

    /// The [`wr::DisplayListBuilder`] for this Servo [`DisplayListBuilder`].
    /// Sanderling: when chunked assembly is active, this header builder owns all spatial
    /// nodes and clip definitions (maintaining monotonic ClipId/ClipChainId counters).
    pub webrender_display_list_builder: &'a mut wr::DisplayListBuilder,

    /// Sanderling: reusable WebRender builder for uncached drawing primitives between chunks.
    item_wr: &'a mut wr::DisplayListBuilder,

    /// Sanderling: reusable WebRender builder for recording one candidate cacheable chunk.
    record_wr: &'a mut wr::DisplayListBuilder,

    /// Sanderling: paint-ordered stream of serialized drawing item bytes (no red zone).
    assembled_items: &'a mut Vec<u8>,

    /// Sanderling: persistent subtree byte-slice cache entries for this `LayoutThread`.
    chunk_entries: &'a mut FxHashMap<usize, CachedEntry>,

    /// Sanderling: total serialized bytes currently stored in `chunk_entries`.
    cached_bytes: &'a mut usize,

    /// Sanderling: which WebRender builder currently receives `self.wr()` calls.
    active_wr: ActiveWrTarget,

    /// Sanderling: whether any item was pushed into `item_wr` since the last flush.
    item_wr_dirty: bool,

    /// Sanderling: whether chunk caching / assembly is enabled for this display list build.
    chunk_cache_enabled: bool,

    /// Sanderling: whether `item_wr` was started for chunk assembly on this build.
    used_chunk_assembly: bool,

    /// Sanderling: monotonically incremented whenever a transient clip is created on the
    /// header builder; any chunk that allocates transient clips is excluded from caching.
    transient_clips_count: u64,

    /// Sanderling: monotonically incremented on any side effect outside `wr` (images, fading,
    /// masks, iframes, selection, carets, or culled items); blocks caching the enclosing chunk.
    cache_blocker_count: u64,

    /// Sanderling: precomputed scroll-invariant effective clip bounds parallel to `clip_map`.
    effective_clips: &'a mut Vec<EffectiveClip>,

    /// Sanderling: whether non-scrollable clip/viewport culling is active on this build.
    culling_enabled: bool,

    /// Sanderling: inflated viewport bounds for non-scrollable `root_reference_frame_id`
    /// (`position: fixed`) culling (`None` during paper printing).
    viewport_cull_rect: Option<LayoutRect>,

    /// Sanderling: viewport bounds on non-scrollable `overflow: clip` axes for
    /// `root_scroll_node_id` (`None` when both axes can scroll or during paper printing).
    root_scroll_cull_rect: Option<LayoutRect>,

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
        fading_names: &Names,
        moving_nodes: &MovingNodes,
        fading: &mut Vec<FadingFragment>,
        masks: &mut Masks,
        // Sanderling: kept from frame to frame, as it makes room at once for as much as last time.
        // Otherwise a long list is copied many times while it grows.
        webrender_display_list_builder: &mut Option<wr::DisplayListBuilder>,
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
        let dump_display_list = debug.is_enabled(DiagnosticsLoggingOption::DisplayList);
        if dump_display_list {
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

        let clip_count = stacking_context_tree.clip_store.0.len();
        scratch.clip_map.clear();
        scratch.clip_map.reserve(clip_count);
        scratch.effective_clips.clear();
        scratch.effective_clips.reserve(clip_count);
        scratch.glyph_buffer.clear();
        scratch.painted_frames.clear();

        let dpr_bits = device_pixel_ratio.get().to_bits();
        let chunk_cache = &mut scratch.chunk_cache;
        if chunk_cache.dpr_bits != dpr_bits || chunk_cache.pipeline_id != pipeline_id {
            chunk_cache.entries.clear();
            chunk_cache.cached_bytes = 0;
            chunk_cache.dpr_bits = dpr_bits;
            chunk_cache.pipeline_id = pipeline_id;
            chunk_cache.item_wr = None;
            chunk_cache.record_wr = None;
        }
        let item_wr = chunk_cache
            .item_wr
            .get_or_insert_with(|| wr::DisplayListBuilder::new(pipeline_id));
        let record_wr = chunk_cache
            .record_wr
            .get_or_insert_with(|| wr::DisplayListBuilder::new(pipeline_id));
        chunk_cache.assembled_items.clear();
        let assembled_items = &mut chunk_cache.assembled_items;
        let chunk_entries = &mut chunk_cache.entries;
        let cached_bytes = &mut chunk_cache.cached_bytes;

        let chunk_cache_enabled =
            !dump_display_list && paint_timing_tracking.is_empty() && highlighted_dom_node.is_none();
        let culling_enabled =
            paint_timing_tracking.is_empty() && highlighted_dom_node.is_none() && caret_place.is_none();

        let viewport_size = paint_info.viewport_details.size;
        let viewport_rect = LayoutRect::from_size(viewport_size.cast_unit());
        let is_paper = paint_info.viewport_details.is_paper;
        let viewport_cull_rect = if is_paper {
            None
        } else {
            Some(viewport_rect.inflate(2.0, 2.0))
        };
        let root_scroll_cull_rect = if is_paper {
            None
        } else {
            let clip_x = fragment_tree.viewport_scroll_sensitivity.x.is_empty();
            let clip_y = fragment_tree.viewport_scroll_sensitivity.y.is_empty();
            if clip_x || clip_y {
                let max = LayoutRect::max_rect();
                let min_x = if clip_x {
                    viewport_rect.min.x - 2.0
                } else {
                    max.min.x
                };
                let max_x = if clip_x {
                    viewport_rect.max.x + 2.0
                } else {
                    max.max.x
                };
                let min_y = if clip_y {
                    viewport_rect.min.y - 2.0
                } else {
                    max.min.y
                };
                let max_y = if clip_y {
                    viewport_rect.max.y + 2.0
                } else {
                    max.max.y
                };
                Some(LayoutRect::new(
                    LayoutPoint::new(min_x, min_y),
                    LayoutPoint::new(max_x, max_y),
                ))
            } else {
                None
            }
        };

        let _span = profile_traits::trace_span!("DisplayListBuilder::build").entered();
        let mut builder = DisplayListBuilder {
            fragment_tree,
            current_reference_frame_scroll_node_id: paint_info.root_reference_frame_id,
            webrender_display_list_builder: &mut *webrender_display_list_builder,
            item_wr: &mut *item_wr,
            record_wr: &mut *record_wr,
            assembled_items: &mut *assembled_items,
            chunk_entries: &mut *chunk_entries,
            cached_bytes: &mut *cached_bytes,
            active_wr: ActiveWrTarget::Header,
            item_wr_dirty: false,
            chunk_cache_enabled,
            used_chunk_assembly: false,
            transient_clips_count: 0,
            cache_blocker_count: 0,
            effective_clips: &mut scratch.effective_clips,
            culling_enabled,
            viewport_cull_rect,
            root_scroll_cull_rect,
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
            fading_names,
            moving_nodes,
            fading,
            masks,
            frame_focused,
            caret_place,
            glyph_buffer: &mut scratch.glyph_buffer,
            painted_frames: &mut scratch.painted_frames,
        };

        // Clear any caret color from previous display list constructions.
        builder.paint_info.caret_property_binding = None;

        builder.add_all_spatial_nodes();

        for clip in stacking_context_tree.clip_store.0.iter() {
            builder.add_clip_to_display_list(clip);
        }

        // Sanderling: once all spatial nodes and clip-store clips are emitted into the header
        // builder, switch drawing primitives to `item_wr` when chunk caching is enabled so clean
        // subtrees can replay raw WebRender item byte slices in exact paint order.
        if builder.chunk_cache_enabled {
            builder.item_wr.begin();
            builder.active_wr = ActiveWrTarget::Items;
            builder.used_chunk_assembly = true;
        }

        // Add a single hit test that covers the entire viewport, so that WebRender knows
        // which pipeline it hits when doing hit testing.
        builder.wr().push_hit_test(
            viewport_rect,
            ClipChainId::INVALID,
            SpatialId::root_reference_frame(pipeline_id),
            PrimitiveFlags::default(),
            (0, 0), /* tag */
        );

        DisplayListTraversal::traverse_with_scratch(
            &stacking_context_tree.root_stacking_context,
            &mut builder,
            &mut scratch.traversal,
        );
        builder.paint_dom_inspector_highlight();

        let used_chunk_assembly = builder.used_chunk_assembly;
        let item_wr_dirty = builder.item_wr_dirty;
        if used_chunk_assembly {
            // Sanderling: sweep dead Weak entries once per frame so dropped fragments and
            // their guarded ComputedValues are released promptly.
            let entries = &mut *builder.chunk_entries;
            let cached_bytes = &mut *builder.cached_bytes;
            entries.retain(|_, entry| {
                let alive = entry.is_alive();
                if !alive && let CachedEntry::Hit(chunk) = entry {
                    *cached_bytes = cached_bytes.saturating_sub(chunk.bytes.len());
                }
                alive
            });
        }
        drop(builder);

        if !used_chunk_assembly {
            return webrender_display_list_builder.end().1;
        }

        let red_zone = *DISPLAY_ITEM_RED_ZONE_LEN;
        let (_, tail_built) = item_wr.end();
        let tail_payload = tail_built.into_data().0;
        let tail_len = if item_wr_dirty {
            tail_payload.items_data.len().saturating_sub(red_zone)
        } else {
            0
        };

        let (_, header_built) = webrender_display_list_builder.end();
        let (mut payload, descriptor) = header_built.into_data();
        let header_len = payload.items_data.len().saturating_sub(red_zone);

        let total_len = header_len + assembled_items.len() + tail_len + red_zone;
        let mut final_items = Vec::with_capacity(total_len);
        final_items.extend_from_slice(&payload.items_data[..header_len]);
        final_items.extend_from_slice(assembled_items);
        if tail_len > 0 {
            final_items.extend_from_slice(&tail_payload.items_data[..tail_len]);
        }
        final_items.resize(total_len, 0);
        payload.items_data = final_items;

        BuiltDisplayList::from_data(payload, descriptor)
    }

    #[inline]
    fn needs_paint_timing_work(&self) -> bool {
        !self.paint_timing_tracking.is_empty()
    }

    #[inline]
    fn wr(&mut self) -> &mut wr::DisplayListBuilder {
        match self.active_wr {
            ActiveWrTarget::Header => self.webrender_display_list_builder,
            ActiveWrTarget::Items => {
                self.item_wr_dirty = true;
                self.item_wr
            },
            ActiveWrTarget::Record => self.record_wr,
        }
    }

    #[inline]
    fn can_use_chunk_cache(&self) -> bool {
        self.chunk_cache_enabled &&
            self.active_wr == ActiveWrTarget::Items &&
            self.painted_frames.is_empty()
    }

    #[inline]
    fn active_cull_rect(&self, state: &TraversalState) -> CullRect {
        if !self.culling_enabled || !self.painted_frames.is_empty() {
            return CullRect::None;
        }

        let mut rect: Option<LayoutRect> = None;
        if state.clip_id != ClipId::INVALID {
            let ec = self.effective_clips[state.clip_id.0];
            if ec.is_empty {
                return CullRect::Empty;
            }
            if ec.spatial_id == Some(state.spatial_id) {
                rect = Some(ec.rect);
            }
        }

        let space_rect = if state.spatial_id == self.paint_info.root_reference_frame_id {
            self.viewport_cull_rect
        } else if state.spatial_id == self.paint_info.root_scroll_node_id {
            self.root_scroll_cull_rect
        } else {
            None
        };

        match (rect, space_rect) {
            (Some(a), Some(b)) => {
                let inter = intersect_layout_rects(&a, &b);
                if layout_rect_is_empty(&inter) {
                    CullRect::Empty
                } else {
                    CullRect::Rect(inter)
                }
            },
            (Some(r), None) | (None, Some(r)) => CullRect::Rect(r),
            (None, None) => CullRect::None,
        }
    }

    #[inline]
    fn should_cull_rect(&mut self, state: &TraversalState, bounds: &LayoutRect) -> bool {
        let culled = match self.active_cull_rect(state) {
            CullRect::Empty => true,
            CullRect::Rect(cull) => layout_rects_disjoint(bounds, &cull),
            CullRect::None => false,
        };
        if culled {
            // Sanderling: never cache a partially-culled chunk, because an ancestor clip
            // rect can expand on a later frame while retaining the same ClipChainId.
            self.cache_blocker_count += 1;
        }
        culled
    }

    fn flush_items_to_assembled(&mut self) {
        if !self.item_wr_dirty {
            return;
        }
        debug_assert_eq!(self.active_wr, ActiveWrTarget::Items);
        let (_, built) = self.item_wr.end();
        let payload = built.into_data().0;
        let red_zone = *DISPLAY_ITEM_RED_ZONE_LEN;
        let content_len = payload.items_data.len().saturating_sub(red_zone);
        if content_len > 0 {
            self.assembled_items
                .extend_from_slice(&payload.items_data[..content_len]);
        }
        self.item_wr.begin();
        self.item_wr_dirty = false;
    }

    fn begin_chunk_record(&mut self) {
        debug_assert_eq!(self.active_wr, ActiveWrTarget::Items);
        self.flush_items_to_assembled();
        self.record_wr.begin();
        self.active_wr = ActiveWrTarget::Record;
    }

    fn end_chunk_record(&mut self) -> Vec<u8> {
        debug_assert_eq!(self.active_wr, ActiveWrTarget::Record);
        self.active_wr = ActiveWrTarget::Items;
        let (_, built) = self.record_wr.end();
        let mut items_data = built.into_data().0.items_data;
        let red_zone = *DISPLAY_ITEM_RED_ZONE_LEN;
        let content_len = items_data.len().saturating_sub(red_zone);
        items_data.truncate(content_len);
        items_data
    }

    fn try_replay_box_chunk(
        &mut self,
        fragment: &Arc<BoxFragment>,
        is_root: bool,
        meta: CachedChunkMeta,
    ) -> CacheLookup {
        let ptr = Arc::as_ptr(fragment) as usize;
        let caret_node = self.caret_place.map(|place| place.node());
        let Some(entry) = self.chunk_entries.get(&ptr) else {
            return CacheLookup::Miss;
        };
        match entry {
            CachedEntry::Uncacheable {
                fragment: weak,
                meta: cached_meta,
            } => {
                if weak.matches_box(fragment) && *cached_meta == meta {
                    return CacheLookup::Uncacheable;
                }
                self.chunk_entries.remove(&ptr);
                CacheLookup::Miss
            },
            CachedEntry::Hit(chunk) => {
                if chunk.fragment.matches_box(fragment) &&
                    chunk.meta == meta &&
                    validate_box_subtree_guards(fragment, is_root, caret_node, chunk)
                {
                    if self.item_wr_dirty {
                        let (_, built) = self.item_wr.end();
                        let payload = built.into_data().0;
                        let red_zone = *DISPLAY_ITEM_RED_ZONE_LEN;
                        let content_len = payload.items_data.len().saturating_sub(red_zone);
                        if content_len > 0 {
                            self.assembled_items
                                .extend_from_slice(&payload.items_data[..content_len]);
                        }
                        self.item_wr.begin();
                        self.item_wr_dirty = false;
                    }
                    self.assembled_items.extend_from_slice(&chunk.bytes);
                    return CacheLookup::Hit;
                }
                if let Some(CachedEntry::Hit(old)) = self.chunk_entries.remove(&ptr) {
                    *self.cached_bytes = self.cached_bytes.saturating_sub(old.bytes.len());
                }
                CacheLookup::Miss
            },
        }
    }

    fn try_replay_line_box_chunk(
        &mut self,
        fragment: &Arc<PositioningFragment>,
        meta: CachedChunkMeta,
    ) -> CacheLookup {
        let ptr = Arc::as_ptr(fragment) as usize;
        let caret_node = self.caret_place.map(|place| place.node());
        let Some(entry) = self.chunk_entries.get(&ptr) else {
            return CacheLookup::Miss;
        };
        match entry {
            CachedEntry::Uncacheable {
                fragment: weak,
                meta: cached_meta,
            } => {
                if weak.matches_positioning(fragment) && *cached_meta == meta {
                    return CacheLookup::Uncacheable;
                }
                self.chunk_entries.remove(&ptr);
                CacheLookup::Miss
            },
            CachedEntry::Hit(chunk) => {
                if chunk.fragment.matches_positioning(fragment) &&
                    chunk.meta == meta &&
                    validate_line_box_guards(fragment, caret_node, chunk)
                {
                    if self.item_wr_dirty {
                        let (_, built) = self.item_wr.end();
                        let payload = built.into_data().0;
                        let red_zone = *DISPLAY_ITEM_RED_ZONE_LEN;
                        let content_len = payload.items_data.len().saturating_sub(red_zone);
                        if content_len > 0 {
                            self.assembled_items
                                .extend_from_slice(&payload.items_data[..content_len]);
                        }
                        self.item_wr.begin();
                        self.item_wr_dirty = false;
                    }
                    self.assembled_items.extend_from_slice(&chunk.bytes);
                    return CacheLookup::Hit;
                }
                if let Some(CachedEntry::Hit(old)) = self.chunk_entries.remove(&ptr) {
                    *self.cached_bytes = self.cached_bytes.saturating_sub(old.bytes.len());
                }
                CacheLookup::Miss
            },
        }
    }

    fn insert_cache_entry(&mut self, ptr: usize, entry: CachedEntry) {
        let new_bytes = match &entry {
            CachedEntry::Hit(chunk) => chunk.bytes.len(),
            CachedEntry::Uncacheable { .. } => 0,
        };
        if let Some(CachedEntry::Hit(old)) = self.chunk_entries.remove(&ptr) {
            *self.cached_bytes = self.cached_bytes.saturating_sub(old.bytes.len());
        }
        if self.chunk_entries.len() >= MAX_DISPLAY_LIST_CACHE_ENTRIES ||
            *self.cached_bytes + new_bytes > MAX_DISPLAY_LIST_CACHE_BYTES
        {
            let cached_bytes = &mut *self.cached_bytes;
            self.chunk_entries.retain(|_, existing| {
                let alive = existing.is_alive();
                if !alive && let CachedEntry::Hit(chunk) = existing {
                    *cached_bytes = cached_bytes.saturating_sub(chunk.bytes.len());
                }
                alive
            });
            if self.chunk_entries.len() >= MAX_DISPLAY_LIST_CACHE_ENTRIES ||
                *self.cached_bytes + new_bytes > MAX_DISPLAY_LIST_CACHE_BYTES
            {
                return;
            }
        }
        *self.cached_bytes += new_bytes;
        self.chunk_entries.insert(ptr, entry);
    }

    /// Sanderling: routes `masks::text_clip` clip definitions to the header WebRender builder
    /// and marks any enclosing recorded chunk uncacheable.
    pub(super) fn build_text_clip(
        &mut self,
        fragment_builder: &BuilderForBoxFragment,
        state: &TraversalState,
    ) -> Option<ClipChainId> {
        self.transient_clips_count += 1;
        self.cache_blocker_count += 1;
        let prev = self.active_wr;
        self.active_wr = ActiveWrTarget::Header;
        let clip = self.text_clip(fragment_builder, state);
        self.active_wr = prev;
        clip
    }

    /// Sanderling: names the opacity of an element that fades, see [`crate::fades`].
    fn opacity_binding(
        &mut self,
        fragment: &Arc<BoxFragment>,
        stacking_context: &StackingContext,
        opacity: f32,
    ) -> wr::PropertyBinding<f32> {
        self.cache_blocker_count += 1;
        let key = fragment
            .base
            .tag
            .filter(|tag| tag.pseudo_element_chain.secondary.is_none())
            .and_then(|tag| fades::key(tag.node, tag.pseudo_element_chain.primary.as_ref()))
            .filter(|key| self.fading_names.contains(*key));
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
            fragment
                .base
                .tag
                .is_none_or(|tag| tag.node != place.node() || !tag.pseudo_element_chain.is_empty())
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
        self.cache_blocker_count += 1;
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
            let clip_id = if clip.radii.is_zero() {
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
        let effective_clip = compute_effective_clip(clip, self.effective_clips);
        self.effective_clips.push(effective_clip);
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

        // Sanderling: define transient clips on the header builder so ClipId/ClipChainId
        // counters remain monotonic across chunk boundaries, and block caching of any
        // chunk that allocates transient clip IDs.
        self.transient_clips_count += 1;
        let spatial_id = self.spatial_id(state.spatial_id);
        let clip_id = if radii.is_zero() {
            self.webrender_display_list_builder
                .define_clip_rect(spatial_id, rect)
        } else {
            self.webrender_display_list_builder
                .define_clip_rounded_rect(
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
        Some(
            self.webrender_display_list_builder
                .define_clip_chain(parent_clip_chain_id, [clip_id]),
        )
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
        let mut stacking_context_flags = StackingContextFlags::empty();
        match &stacking_context.fragment {
            StackingContextFragments::Fragment(fragment) => {
                let style = fragment.style();
                let effects = style.get_effects();

                mix_blend_mode = effects.mix_blend_mode.to_webrender();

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
                filters = effects
                    .filter
                    .0
                    .iter()
                    .map(|filter| FilterToWebRender::to_webrender(filter, &style))
                    .collect();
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
            &[], // filter_datas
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
            spatial_id: self.spatial_id(state.spatial_id),
            clip_chain_id: self.clip_chain_id(state.clip_id),
            flags: style.webrender_primitive_flags(),
        }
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
        if may_cover && style.get_inherited_ui().pointer_events != PointerEvents::None {
            self.push_hit_test(state, rect, style);
        }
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
    /// the value was unmodified).
    type StackingContextState = (usize, Option<ScrollTreeNodeId>);

    fn paint_timing_tracking(&self) -> PaintTimingTracking {
        self.paint_timing_tracking
    }

    fn visit_stacking_context(
        &mut self,
        stacking_context: &StackingContext,
    ) -> Self::StackingContextState {
        let (mut stacking_contexts_pushed, old_reference_frame) =
            self.visit_stacking_context_reference_frame_info(stacking_context);
        if self.push_webrender_stacking_context_for_transform_if_necessary(stacking_context) {
            stacking_contexts_pushed += 1;
        }
        if self.push_webrender_stacking_context_if_necessary(stacking_context) {
            stacking_contexts_pushed += 1;
        }
        (stacking_contexts_pushed, old_reference_frame)
    }

    fn leave_stacking_context(
        &mut self,
        _: &TraversalState,
        stacking_context_state: Self::StackingContextState,
    ) {
        let (stacking_contexts_pushed, old_reference_frame) = stacking_context_state;
        for _ in 0..stacking_contexts_pushed {
            self.wr().pop_stacking_context();
        }

        if let Some(old_reference_frame) = old_reference_frame {
            self.current_reference_frame_scroll_node_id = old_reference_frame;
        }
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

        // Sanderling: fast-skip all box painting when clipped by a zero-area clip chain.
        if matches!(self.active_cull_rect(state), CullRect::Empty) {
            self.cache_blocker_count += 1;
            return;
        }

        // Sanderling: fast-skip `BuilderForBoxFragment` and style borrows completely for
        // plain non-painting boxes when no iframes need hit-test cover.
        if sf.contains(BoxStyleFlags::HAS_SELF_PAINT) || !self.painted_frames.is_empty() {
            let with_style = fragment.with_style();
            BuilderForBoxFragment::new(&with_style, state.origin).build(self, state);
        }
        if self.caret_place.is_some() {
            self.build_caret_beside_text(state, fragment);
        }
    }

    fn visit_iframe(&mut self, state: &TraversalState, fragment: &Arc<IFrameFragment>) {
        self.cache_blocker_count += 1;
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
        let is_selected = fragment.selected.load(Ordering::Relaxed);
        if is_selected {
            self.cache_blocker_count += 1;
        } else if self.should_cull_rect(state, &clip) {
            return;
        }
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
            // If there is no selected style, just fall back to using the unfocused selection color,
            // which is strictly better than not drawing a selection highlight.
            let selected_style = fragment.selected_style.borrow();
            let mut background_color =
                if self.frame_focused && !ServoArc::ptr_eq(&*selected_style, &*style) {
                    selected_style.resolve_color(&selected_style.get_background().background_color)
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

        if matches!(self.active_cull_rect(state), CullRect::Empty) {
            self.cache_blocker_count += 1;
            return;
        }

        let style = fragment.style();
        if style.get_inherited_box().visibility != Visibility::Visible {
            return;
        }
        if !self.painted_frames.is_empty() {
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
        let schemes = fragment.style().get_inherited_ui().color_scheme_bits();
        let is_canvas_dark = schemes.contains(ColorSchemeFlags::DARK) &&
            (self.prefers_dark || !schemes.contains(ColorSchemeFlags::LIGHT));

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
        if matches!(self.active_cull_rect(state), CullRect::Empty) {
            self.cache_blocker_count += 1;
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
        if matches!(self.active_cull_rect(state), CullRect::Empty) {
            self.cache_blocker_count += 1;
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
    fn build_display_list_for_text_fragment(
        fragment: &TextFragment,
        parent_style: &ServoArc<ComputedValues>,
        builder: &mut DisplayListBuilder,
        state: &TraversalState,
        line_box_rect: &PhysicalRect<Au>,
    ) {
        // NB: The order of painting text components (CSS Text Decoration Module Level 3) is:
        // shadows, underline, overline, text, text-emphasis, and then line-through.
        let rect = fragment.base.rect().translate(state.origin.to_vector());
        let shadows = &parent_style.get_inherited_text().text_shadow;
        let has_selection = fragment.run_data.has_selection.load(Ordering::Acquire);

        // Sanderling: fast-cull text fragments strictly outside active non-scrollable clips
        // before running `collect_glyphs` when there are no shadows, decorations, or selection.
        if shadows.0.is_empty() &&
            state.text_decorations.is_none() &&
            !fragment.is_empty_for_text_cursor &&
            !has_selection
        {
            match builder.active_cull_rect(state) {
                CullRect::Empty => {
                    builder.cache_blocker_count += 1;
                    return;
                },
                CullRect::Rect(cull) => {
                    let em = fragment.font_metrics.em_size;
                    let horiz_pad = rect.size.width.max(em * 4);
                    let conservative_bounds = rect.inflate(horiz_pad, em).to_webrender();
                    if layout_rects_disjoint(&conservative_bounds, &cull) {
                        builder.cache_blocker_count += 1;
                        return;
                    }
                },
                CullRect::None => {},
            }
        }

        let mut baseline_origin = rect.origin;
        baseline_origin.y += fragment.font_metrics.ascent;

        let (largest_advance, entirely_white_space) = collect_glyphs(
            builder.glyph_buffer,
            &fragment.glyphs,
            baseline_origin,
            fragment.justification_adjustment,
        );

        if builder.glyph_buffer.is_empty() && !fragment.is_empty_for_text_cursor {
            return;
        }

        // Gecko gets the text bounding box based on the ink overflow bounds. Since
        // we don't need to calculate this yet (as we do not implement `contain:
        // paint`), we just need to make sure these boundaries are big enough to
        // contain the inked portion of the glyphs. We assume that the descent and
        // ascent are big enough and then just expand the advance-based boundaries by
        // twice the size of the biggest advance in the advance dimention.
        let glyph_bounds = rect.inflate(largest_advance * 2, Au::zero()).to_webrender();
        if shadows.0.is_empty() &&
            state.text_decorations.is_none() &&
            !fragment.is_empty_for_text_cursor &&
            !has_selection &&
            builder.should_cull_rect(state, &glyph_bounds)
        {
            return;
        }
        let common = builder.common_properties(state, glyph_bounds, parent_style);

        // Shadows. According to CSS-BACKGROUNDS, text shadows render in *reverse* order (front to
        // back).
        for shadow in shadows.0.iter().rev() {
            builder.wr().push_shadow(
                &wr::SpaceAndClipInfo {
                    spatial_id: common.spatial_id,
                    clip_chain_id: common.clip_chain_id,
                },
                wr::Shadow {
                    offset: LayoutVector2D::new(shadow.horizontal.px(), shadow.vertical.px()),
                    color: rgba(parent_style.resolve_color(&shadow.color)),
                    blur_radius: shadow.blur.px(),
                },
                true, /* should_inflate */
            );
        }

        Self::build_display_list_for_text_selection(
            fragment,
            parent_style,
            builder,
            state,
            line_box_rect,
        );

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
                    &fragment.font_metrics,
                    decoration,
                );
            }
        }

        // For glyphs, we use `-webkit-text-fill-color` resolved against `color`, rather than `color` directly.
        // See <https://compat.spec.whatwg.org/#the-webkit-text-fill-color>.
        let glyph_fill_color =
            parent_style.painted_color(|style| style.get__webkit_text_fill_color());

        if let Some(square) = fragment.font_metrics.square_glyph {
            let size = LayoutSize::new(
                fragment.font_metrics.em_size.to_f32_px(),
                (square.bottom - square.top).to_f32_px(),
            );
            let wr = match builder.active_wr {
                ActiveWrTarget::Header => &mut *builder.webrender_display_list_builder,
                ActiveWrTarget::Items => {
                    builder.item_wr_dirty = true;
                    &mut *builder.item_wr
                },
                ActiveWrTarget::Record => &mut *builder.record_wr,
            };
            builder.glyph_buffer.retain(|glyph| {
                if glyph.index != square.glyph {
                    return true;
                }
                let corner = glyph.point + LayoutVector2D::new(0.0, square.top.to_f32_px());
                wr.push_rect(
                    &common,
                    LayoutRect::from_origin_and_size(corner, size),
                    rgba(glyph_fill_color),
                );
                false
            });
        }

        if !builder.glyph_buffer.is_empty() {
            let wr = match builder.active_wr {
                ActiveWrTarget::Header => &mut *builder.webrender_display_list_builder,
                ActiveWrTarget::Items => {
                    builder.item_wr_dirty = true;
                    &mut *builder.item_wr
                },
                ActiveWrTarget::Record => &mut *builder.record_wr,
            };
            wr.push_text(
                &common,
                glyph_bounds,
                builder.glyph_buffer,
                fragment.font_key,
                rgba(glyph_fill_color),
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
                        rect.to_webrender(),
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
                &fragment.font_metrics,
                TextDecorationLine::LINE_THROUGH,
            );
        }

        if !shadows.0.is_empty() {
            builder.wr().pop_all_shadows();
        }
    }

    fn build_display_list_for_text_decoration_line(
        state: &TraversalState,
        text_decorations: &[FragmentTextDecoration],
        parent_style: &ServoArc<ComputedValues>,
        builder: &mut DisplayListBuilder,
        rect: PhysicalRect<Au>,
        font_metrics: &FontMetrics,
        text_decoration_line: TextDecorationLine,
    ) {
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
                    font_metrics.ascent - font_metrics.strikeout_offset,
                    resolve_thickness(&text_decoration.thickness),
                ),
                // <https://drafts.csswg.org/css-text-decor-4/#valdef-text-decoration-line-overline>
                TextDecorationLine::OVERLINE => (
                    text_decoration.color,
                    text_decoration.style,
                    Au::zero(),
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

            let common_properties = builder.common_properties(state, rect, parent_style);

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
                rect.min.x = rect.min.x.min(0.0);
            }

            builder.wr().push_line(
                &common_properties,
                &rect,
                wavy_line_thickness,
                wr::LineOrientation::Horizontal,
                &rgba(color),
                style.to_webrender(),
            );

            if style == ComputedTextDecorationStyle::Double {
                let half_height = (rect.height() / 2.0).floor().max(1.0);
                let y_offset = match text_decoration_line {
                    TextDecorationLine::OVERLINE => -rect.height() - half_height,
                    _ => rect.height() + half_height,
                };
                let rect = rect.translate(Vector2D::new(0.0, y_offset));
                let common_properties = builder.common_properties(state, rect, parent_style);
                builder.wr().push_line(
                    &common_properties,
                    &rect,
                    wavy_line_thickness,
                    wr::LineOrientation::Horizontal,
                    &rgba(color),
                    style.to_webrender(),
                );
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

    // TODO: This caret/text selection implementation currently does not account for vertical text
    // and RTL text properly.
    fn build_display_list_for_text_selection(
        fragment: &TextFragment,
        parent_style: &ServoArc<ComputedValues>,
        builder: &mut DisplayListBuilder<'_>,
        state: &TraversalState,
        line_box_rect: &PhysicalRect<Au>,
    ) {
        let run_data = &fragment.run_data;
        let Some(selection) = run_data.selection() else {
            return;
        };
        // Sanderling: text fragments with active selection or caret must not be byte-cached.
        builder.cache_blocker_count += 1;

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

        let start_x = start_advance.unwrap_or(current_advance);
        let end_x = end_advance.unwrap_or(current_advance);

        let fragment_rect = fragment.base.rect();
        let fragment_origin =
            (state.origin + fragment_rect.origin.to_vector()) + Vector2D::new(start_x, Au::zero());

        if !selection_character_range.is_empty() {
            let selection_rect = Rect::new(
                Point2D::new(fragment_origin.x, line_box_rect.min_y()),
                Size2D::new(end_x - start_x, line_box_rect.height()),
            )
            .to_webrender();

            let unfocused_color = *UNFOCUSED_SELECTION_COLOR;
            let selected_style = fragment.selected_style();
            let selection_color = if builder.frame_focused {
                selected_style
                    .get_background_color()
                    .as_absolute()
                    .unwrap_or(&unfocused_color)
            } else {
                &unfocused_color
            };

            let selection_common = builder.common_properties(state, selection_rect, parent_style);
            builder
                .wr()
                .push_rect(&selection_common, selection_rect, rgba(*selection_color));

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

        let maybe_clip = builder.maybe_create_clip(
            state,
            self.border_radius(),
            self.border_rect,
            force_clip_creation,
        );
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

        let radii = offset_radii(self.border_radius(), -self.fragment.border().to_webrender());
        let maybe_clip =
            builder.maybe_create_clip(state, radii, *self.padding_rect(), force_clip_creation);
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

        let radii = offset_radii(
            self.border_radius(),
            -(self.fragment.border() + self.fragment.padding()).to_webrender(),
        );
        let maybe_clip =
            builder.maybe_create_clip(state, radii, *self.content_rect(), force_clip_creation);
        *self.content_edge_clip_chain_id.borrow_mut() = maybe_clip;
        maybe_clip
    }

    fn build(&mut self, builder: &mut DisplayListBuilder, state: &TraversalState) {
        if !builder.painted_frames.is_empty() {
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
        self.build_background(builder, state);
        self.build_box_shadow(builder, state);
        if !sf.contains(BoxStyleFlags::HAS_COLLAPSED_TABLE_BORDERS) {
            self.build_border(builder, state);
        }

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
        let background_color = painter
            .style
            .painted_color(|style| &style.get_background().background_color);
        if background_color.alpha > 0.0 {
            // https://drafts.csswg.org/css-backgrounds/#background-color
            // “The background color is clipped according to the background-clip
            //  value associated with the bottom-most background image layer.”
            let layer_index = b.background_image.0.len() - 1;
            let bounds = painter.painting_area(self, builder, layer_index);
            let is_fixed_attachment = painter.painting_area_override.is_none() &&
                painter.positioning_area_override.is_none() &&
                *background::get_cyclic(&b.background_attachment.0, layer_index) ==
                    BackgroundAttachment::Fixed;
            if is_fixed_attachment || !builder.should_cull_rect(state, &bounds) {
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
        }

        self.build_background_image(builder, state, painter);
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

        if builder.should_cull_rect(state, &self.border_rect) {
            return;
        }

        let filters: Vec<_> = effects
            .backdrop_filter
            .0
            .iter()
            .map(|filter| FilterToWebRender::to_webrender(filter, style))
            .collect();

        let mut common = builder.common_properties(state, self.border_rect, style);
        if let Some(clip_chain_id) = self.border_edge_clip(builder, state, false) {
            common.clip_chain_id = clip_chain_id;
        }
        builder.wr().push_backdrop_filter(&common, &filters, &[]);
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

    fn build_background_image(
        &self,
        builder: &mut DisplayListBuilder,
        state: &TraversalState,
        painter: &BackgroundPainter,
    ) {
        let style = painter.style;
        let b = style.get_background();
        // Sanderling: fast-exit for the overwhelmingly common `background-image: none` case.
        if b.background_image.0.len() == 1 &&
            matches!(b.background_image.0[0], ComputedImageLayer::None) &&
            b.background_blend_mode.0[0] == BackgroundBlendMode::Normal
        {
            return;
        }
        let need_blend_container = b
            .background_blend_mode
            .0
            .iter()
            .take(b.background_image.0.len())
            .any(|background_blend_mode| background_blend_mode != &BackgroundBlendMode::Normal);

        let push_stacking_context = |builder: &mut DisplayListBuilder,
                                     blend_mode: BackgroundBlendMode,
                                     flags: StackingContextFlags|
         -> bool {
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
            true
        };

        if need_blend_container {
            push_stacking_context(
                builder,
                BackgroundBlendMode::Normal,
                StackingContextFlags::IS_BLEND_CONTAINER,
            );
        }

        let node = self.fragment.base.tag.map(|tag| tag.node);
        // Reverse because the property is top layer first, we want to paint bottom layer first.
        for (index, image) in b.background_image.0.iter().enumerate().rev() {
            let resolved_image = match builder.image_resolver.resolve_image(node, image) {
                Ok(resolved_image) => resolved_image,
                Err(ResolveImageError::None) => continue,
                Err(_) => {
                    builder.cache_blocker_count += 1;
                    continue;
                },
            };
            let is_fixed_attachment = painter.painting_area_override.is_none() &&
                painter.positioning_area_override.is_none() &&
                *background::get_cyclic(&b.background_attachment.0, index) ==
                    BackgroundAttachment::Fixed;
            match resolved_image {
                ResolvedImage::Gradient(_) | ResolvedImage::Color(_) => {
                    let intrinsic = NaturalSizes::empty();
                    let Some(layer) =
                        &background::layout_layer(self, painter, builder, state, index, intrinsic)
                    else {
                        continue;
                    };
                    if !is_fixed_attachment && builder.should_cull_rect(state, &layer.bounds) {
                        continue;
                    }

                    let needs_blending = layer.blend_mode != BackgroundBlendMode::Normal;
                    if needs_blending {
                        push_stacking_context(builder, layer.blend_mode, Default::default());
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
                    // Sanderling: background images update `image_resolver` liveness timestamps
                    // (`forget_old_images`) and may be animated/vector-rasterized.
                    builder.cache_blocker_count += 1;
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
                        Size2D::new(size.width * scale, size.height * scale).to_i32();
                    let preferred_size = layer.as_ref().map(|layer| {
                        Size2D::new(
                            layer.tile_size.width * scale,
                            layer.tile_size.height * scale,
                        )
                        .to_i32()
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
                            push_stacking_context(builder, layer.blend_mode, Default::default());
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

        if need_blend_container {
            builder.wr().pop_stacking_context();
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
                if !builder.should_cull_rect(state, &border_rect) {
                    common.clip_rect = border_rect;
                    builder.wr().push_border(
                        &common,
                        border_rect,
                        border_widths.to_webrender(),
                        details,
                    );
                }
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

        if builder.should_cull_rect(state, &self.border_rect) {
            return;
        }

        let style_color = BorderStyleColor::from_style(style);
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

    /// Add a display item for image borders if necessary.
    fn build_border_image(
        &self,
        builder: &mut DisplayListBuilder,
        state: &TraversalState,
        border: &Border,
        border_widths: SideOffsets2D<f32, LayoutPixel>,
    ) -> bool {
        // Sanderling: fast-exit before computing border-image geometry for normal borders.
        if matches!(border.border_image_source, ComputedImageLayer::None) {
            return false;
        }
        let style = self.fragment.style();
        let border_style_struct = style.get_border();
        let border_image_outset =
            resolve_border_image_outset(border_style_struct.border_image_outset, border_widths);
        let border_image_area = self.border_rect.to_rect().outer_rect(border_image_outset);
        let border_image_box = border_image_area.to_box2d();
        let border_image_size = border_image_area.size;
        let border_image_widths = resolve_border_image_width(
            &border_style_struct.border_image_width,
            border_widths,
            border_image_size,
        );
        let border_image_repeat = &border_style_struct.border_image_repeat;
        let border_image_fill = border_style_struct.border_image_slice.fill;
        let border_image_slice = &border_style_struct.border_image_slice.offsets;
        let common = builder.common_properties(state, border_image_box, style);

        let stops = Vec::new();
        let mut width = border_image_size.width;
        let mut height = border_image_size.height;
        let node = self.fragment.base.tag.map(|tag| tag.node);
        let resolved_source = match builder
            .image_resolver
            .resolve_image(node, &border.border_image_source)
        {
            Err(ResolveImageError::None) => return false,
            Err(_) => {
                builder.cache_blocker_count += 1;
                return false;
            },
            Ok(resolved) => resolved,
        };
        if builder.should_cull_rect(state, &border_image_box) {
            return true;
        }
        let source = match resolved_source {
            ResolvedImage::Image { image, size, .. } => {
                builder.cache_blocker_count += 1;
                let scale = builder.device_pixel_ratio.get();
                let raster_size = Size2D::new(size.width * scale, size.height * scale).to_i32();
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
            ResolvedImage::Gradient(gradient) => {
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
            ResolvedImage::Color(color) => {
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
        builder
            .wr()
            .push_border(&common, border_image_box, border_image_widths, details);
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
        let offset = outline.outline_offset.to_f32_px() + width;
        let outline_rect = self.border_rect.inflate(
            offset.max(-self.border_rect.width() / 2.0 + width),
            offset.max(-self.border_rect.height() / 2.0 + width),
        );
        if builder.should_cull_rect(state, &outline_rect) {
            return;
        }
        let common = builder.common_properties(state, outline_rect, style);
        let widths = SideOffsets2D::new_all_same(width);
        let border_style = match outline.outline_style {
            // TODO: treating 'auto' as 'solid' is allowed by the spec,
            // but we should do something better.
            OutlineStyle::Auto => BorderStyle::Solid,
            OutlineStyle::BorderStyle(s) => s,
        };
        let side = self.build_border_side(BorderStyleColor {
            style: border_style,
            color: style.painted_color(|style| &style.get_outline().outline_color),
        });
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
            if builder.should_cull_rect(state, &clip_rect) {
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
) -> SideOffsets2D<f32, LayoutPixel> {
    fn image_width_for_side(
        border_image_width: &BorderImageSideWidth,
        border_width: f32,
        total_length: f32,
    ) -> f32 {
        match border_image_width {
            BorderImageSideWidth::LengthPercentage(v) => {
                v.to_used_value(Au::from_f32_px(total_length)).to_f32_px()
            },
            BorderImageSideWidth::Number(x) => border_width * x.0,
            BorderImageSideWidth::Auto => border_width,
        }
    }

    SideOffsets2D::new(
        image_width_for_side(&width.0, border.top, border_area.height),
        image_width_for_side(&width.1, border.right, border_area.width),
        image_width_for_side(&width.2, border.bottom, border_area.height),
        image_width_for_side(&width.3, border.left, border_area.width),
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

/// Sanderling: unified precheck / style-guard collection / hit-validation walker for
/// [`DisplayListChunkCache`]. Using the exact same deterministic fragment order for both
/// collection and validation guarantees zero false positives on repaint-only `repair_style`
/// (including `SharedInlineStyles` on `TextFragment` and `display: contents`) and catches
/// any child toggling `StackingContext` status.
enum GuardWalk<'a> {
    Precheck,
    Collect(&'a mut SmallVec<[StyleGuardRun; 4]>),
    Validate {
        guards: &'a [StyleGuardRun],
        run_idx: usize,
        run_seen: u16,
    },
}

impl GuardWalk<'_> {
    #[inline]
    fn require_clean(&self) -> bool {
        !matches!(self, GuardWalk::Precheck)
    }

    #[inline]
    fn check_or_push_style(&mut self, style: &ServoArc<ComputedValues>) -> bool {
        match self {
            GuardWalk::Precheck => true,
            GuardWalk::Collect(guards) => {
                if let Some(last) = guards.last_mut() &&
                    last.count < u16::MAX &&
                    ServoArc::ptr_eq(&last.style, style)
                {
                    last.count += 1;
                } else {
                    guards.push(StyleGuardRun {
                        style: style.clone(),
                        count: 1,
                    });
                }
                true
            },
            GuardWalk::Validate {
                guards,
                run_idx,
                run_seen,
            } => {
                let Some(run) = guards.get(*run_idx) else {
                    return false;
                };
                if !ServoArc::ptr_eq(&run.style, style) {
                    return false;
                }
                *run_seen += 1;
                if *run_seen == run.count {
                    *run_idx += 1;
                    *run_seen = 0;
                }
                true
            },
        }
    }

    #[inline]
    fn is_finished(&self) -> bool {
        match self {
            GuardWalk::Precheck | GuardWalk::Collect(_) => true,
            GuardWalk::Validate {
                guards,
                run_idx,
                run_seen,
            } => *run_idx == guards.len() && *run_seen == 0,
        }
    }
}

fn walk_box_subtree_for_cache(
    box_fragment: &BoxFragment,
    is_root: bool,
    in_line_box_step8: bool,
    caret_node: Option<OpaqueNode>,
    walk: &mut GuardWalk<'_>,
    visited_count: &mut u32,
    sc_count: &mut u32,
) -> bool {
    if box_fragment
        .base
        .flags
        .intersects(
            FragmentFlags::IS_ROOT_ELEMENT |
                FragmentFlags::IS_BODY_ELEMENT_OF_HTML_ELEMENT_ROOT |
                FragmentFlags::IS_COLLAPSED,
        )
    {
        return false;
    }

    let sf = box_fragment.ensure_style_flags();
    if !is_root &&
        sf.intersects(BoxStyleFlags::ESTABLISHES_SC | BoxStyleFlags::IS_STACKING_CONTAINER)
    {
        *sc_count += 1;
        return true;
    }

    if in_line_box_step8 &&
        !sf.contains(BoxStyleFlags::IS_ATOMIC_INLINE) &&
        !sf.contains(BoxStyleFlags::IS_INLINE_BOX)
    {
        // Avoid caching line boxes that contain block-in-inline splits.
        return false;
    }

    *visited_count += 1;
    if *visited_count > MAX_CACHED_SUBTREE_FRAGMENTS {
        return false;
    }

    if walk.require_clean() &&
        box_fragment.base.status.load(Ordering::Relaxed) != FragmentStatus::Clean as u8
    {
        return false;
    }

    if caret_node.is_some() &&
        box_fragment
            .base
            .tag
            .is_some_and(|tag| Some(tag.node) == caret_node)
    {
        return false;
    }

    if matches!(box_fragment.background_mode, BackgroundMode::Extra(_)) ||
        sf.contains(BoxStyleFlags::SCROLLS_VIA_INPUT) ||
        box_fragment.generated_clip_id().is_some() ||
        box_fragment.generated_scroll_tree_node_id().is_some()
    {
        return false;
    }

    if !matches!(walk, GuardWalk::Precheck) && !walk.check_or_push_style(&box_fragment.style()) {
        return false;
    }

    // Atomic inlines, flex/grid items, and replaced elements enter `traverse_stacking_container`
    // / `traverse_replaced_content`, leaving line-box Step 8 mode.
    let children_in_line_box_step8 = in_line_box_step8 &&
        !box_fragment.is_replaced() &&
        !sf.contains(BoxStyleFlags::IS_ATOMIC_INLINE) &&
        !box_fragment.is_flex_or_grid_item();

    for child in &box_fragment.children {
        if !walk_fragment_for_cache(
            child,
            children_in_line_box_step8,
            caret_node,
            walk,
            visited_count,
            sc_count,
        ) {
            return false;
        }
    }
    true
}

fn walk_fragment_for_cache(
    fragment: &Fragment,
    in_line_box_step8: bool,
    caret_node: Option<OpaqueNode>,
    walk: &mut GuardWalk<'_>,
    visited_count: &mut u32,
    sc_count: &mut u32,
) -> bool {
    match fragment {
        Fragment::Box(child_box) => {
            if child_box.base.flags.contains(FragmentFlags::IS_COLLAPSED) {
                return true;
            }
            walk_box_subtree_for_cache(
                child_box,
                false,
                in_line_box_step8,
                caret_node,
                walk,
                visited_count,
                sc_count,
            )
        },
        Fragment::Float(float_box) => {
            if in_line_box_step8 {
                return true;
            }
            if float_box.ensure_style_flags().intersects(
                BoxStyleFlags::ESTABLISHES_SC | BoxStyleFlags::IS_STACKING_CONTAINER,
            ) {
                *sc_count += 1;
                return true;
            }
            walk_box_subtree_for_cache(
                float_box,
                false,
                false,
                caret_node,
                walk,
                visited_count,
                sc_count,
            )
        },
        Fragment::Positioning(pos) => {
            if in_line_box_step8 {
                return true;
            }
            *visited_count += 1;
            if *visited_count > MAX_CACHED_SUBTREE_FRAGMENTS {
                return false;
            }
            if walk.require_clean() &&
                pos.base.status.load(Ordering::Relaxed) != FragmentStatus::Clean as u8
            {
                return false;
            }
            for child in &pos.children {
                if !walk_fragment_for_cache(
                    child,
                    false,
                    caret_node,
                    walk,
                    visited_count,
                    sc_count,
                ) {
                    return false;
                }
            }
            true
        },
        Fragment::Text(text) => {
            *visited_count += 1;
            if *visited_count > MAX_CACHED_SUBTREE_FRAGMENTS {
                return false;
            }
            if walk.require_clean() &&
                text.base.status.load(Ordering::Relaxed) != FragmentStatus::Clean as u8
            {
                return false;
            }
            if text.run_data.has_selection.load(Ordering::Acquire) {
                return false;
            }
            if !matches!(walk, GuardWalk::Precheck) && !walk.check_or_push_style(&text.style()) {
                return false;
            }
            true
        },
        Fragment::Image(img) => {
            *visited_count += 1;
            if *visited_count > MAX_CACHED_SUBTREE_FRAGMENTS {
                return false;
            }
            if walk.require_clean() &&
                img.base.status.load(Ordering::Relaxed) != FragmentStatus::Clean as u8
            {
                return false;
            }
            if img.selected.load(Ordering::Relaxed) {
                return false;
            }
            if !matches!(walk, GuardWalk::Precheck) &&
                !walk.check_or_push_style(&img.style.borrow())
            {
                return false;
            }
            true
        },
        Fragment::AbsoluteOrFixedPositionedPlaceholder(_) => true,
        Fragment::LayoutRoot(_) | Fragment::IFrame(_) => false,
    }
}

fn walk_line_box_for_cache(
    pos: &PositioningFragment,
    caret_node: Option<OpaqueNode>,
    walk: &mut GuardWalk<'_>,
    visited_count: &mut u32,
    sc_count: &mut u32,
) -> bool {
    if walk.require_clean() &&
        pos.base.status.load(Ordering::Relaxed) != FragmentStatus::Clean as u8
    {
        return false;
    }
    for child in &pos.children {
        if !walk_fragment_for_cache(child, true, caret_node, walk, visited_count, sc_count) {
            return false;
        }
    }
    true
}

fn precheck_box_subtree_recordable(
    box_fragment: &BoxFragment,
    is_root: bool,
    caret_node: Option<OpaqueNode>,
) -> bool {
    let mut visited_count = 0;
    let mut sc_count = 0;
    walk_box_subtree_for_cache(
        box_fragment,
        is_root,
        false,
        caret_node,
        &mut GuardWalk::Precheck,
        &mut visited_count,
        &mut sc_count,
    )
}

fn collect_box_subtree_guards(
    box_fragment: &BoxFragment,
    is_root: bool,
    caret_node: Option<OpaqueNode>,
) -> Option<(SmallVec<[StyleGuardRun; 4]>, u32, u32)> {
    let mut guards = SmallVec::new();
    let mut visited_count = 0;
    let mut sc_count = 0;
    if walk_box_subtree_for_cache(
        box_fragment,
        is_root,
        false,
        caret_node,
        &mut GuardWalk::Collect(&mut guards),
        &mut visited_count,
        &mut sc_count,
    ) {
        Some((guards, visited_count, sc_count))
    } else {
        None
    }
}

fn validate_box_subtree_guards(
    box_fragment: &BoxFragment,
    is_root: bool,
    caret_node: Option<OpaqueNode>,
    chunk: &CachedDisplayChunk,
) -> bool {
    let mut walk = GuardWalk::Validate {
        guards: &chunk.style_guards,
        run_idx: 0,
        run_seen: 0,
    };
    let mut visited_count = 0;
    let mut sc_count = 0;
    walk_box_subtree_for_cache(
        box_fragment,
        is_root,
        false,
        caret_node,
        &mut walk,
        &mut visited_count,
        &mut sc_count,
    ) && visited_count == chunk.visited_count &&
        sc_count == chunk.sc_count &&
        walk.is_finished()
}

fn precheck_line_box_recordable(
    pos: &PositioningFragment,
    caret_node: Option<OpaqueNode>,
) -> bool {
    let mut visited_count = 0;
    let mut sc_count = 0;
    walk_line_box_for_cache(
        pos,
        caret_node,
        &mut GuardWalk::Precheck,
        &mut visited_count,
        &mut sc_count,
    )
}

fn collect_line_box_guards(
    pos: &PositioningFragment,
    caret_node: Option<OpaqueNode>,
) -> Option<(SmallVec<[StyleGuardRun; 4]>, u32, u32)> {
    let mut guards = SmallVec::new();
    let mut visited_count = 0;
    let mut sc_count = 0;
    if walk_line_box_for_cache(
        pos,
        caret_node,
        &mut GuardWalk::Collect(&mut guards),
        &mut visited_count,
        &mut sc_count,
    ) {
        Some((guards, visited_count, sc_count))
    } else {
        None
    }
}

fn validate_line_box_guards(
    pos: &PositioningFragment,
    caret_node: Option<OpaqueNode>,
    chunk: &CachedDisplayChunk,
) -> bool {
    let mut walk = GuardWalk::Validate {
        guards: &chunk.style_guards,
        run_idx: 0,
        run_seen: 0,
    };
    let mut visited_count = 0;
    let mut sc_count = 0;
    walk_line_box_for_cache(
        pos,
        caret_node,
        &mut walk,
        &mut visited_count,
        &mut sc_count,
    ) && visited_count == chunk.visited_count &&
        sc_count == chunk.sc_count &&
        walk.is_finished()
}

#[inline]
fn line_box_worth_caching(pos: &PositioningFragment) -> bool {
    if pos.children.len() >= 2 {
        return true;
    }
    match pos.children.first() {
        Some(Fragment::Text(text)) => {
            let glyphs: usize = text.glyphs.iter().map(|slice| slice.glyph_count()).sum();
            glyphs >= MIN_CACHED_LINE_BOX_GLYPHS
        },
        Some(Fragment::Box(_)) => true,
        _ => false,
    }
}

/// Sanderling: specialized display-list traversal mirroring [`paint_traversal::PaintTraversal`]
/// with Blink-style subtree display-list byte-slice caching at isolated `StackingContext`,
/// `StackingContainer` (flex/grid items & atomic inlines), and `LineBox` boundaries.
struct DisplayListTraversal<'a, 'b, 's> {
    builder: &'a mut DisplayListBuilder<'b>,
    paint_timing_tracking: PaintTimingTracking,
    outlines: &'s mut Vec<(TraversalState, Arc<BoxFragment>)>,
    floats: &'s mut Vec<Option<(TraversalState, Arc<BoxFragment>)>>,
    step8_items: &'s mut Vec<Option<(TraversalState, DeferredStep8Item)>>,
}

impl<'a, 'b, 's> DisplayListTraversal<'a, 'b, 's> {
    fn traverse_with_scratch(
        root_stacking_context: &StackingContext,
        builder: &'a mut DisplayListBuilder<'b>,
        scratch: &'s mut PaintTraversalScratch,
    ) {
        scratch.clear();
        let paint_timing_tracking = builder.paint_timing_tracking();
        DisplayListTraversal {
            builder,
            paint_timing_tracking,
            outlines: &mut scratch.outlines,
            floats: &mut scratch.floats,
            step8_items: &mut scratch.step8_items,
        }
        .traverse_stacking_context(&TraversalState::default(), root_stacking_context);
        // Ensure no Arc<BoxFragment>/Arc<PositioningFragment>/Rc is retained across frames.
        scratch.clear();
    }

    fn traverse_stacking_context(
        &mut self,
        state: &TraversalState,
        stacking_context: &StackingContext,
    ) {
        if self.builder.can_use_chunk_cache() &&
            stacking_context.children.is_empty() &&
            stacking_context.reference_frame_info.is_none() &&
            stacking_context.text_decorations.is_none() &&
            let StackingContextFragments::Fragment(root_fragment) = &stacking_context.fragment &&
            !root_fragment.children.is_empty()
        {
            let root_sf = root_fragment.ensure_style_flags();
            if !root_sf.intersects(
                BoxStyleFlags::HAS_OPACITY_LT_1 |
                    BoxStyleFlags::HAS_EFFECTIVE_TRANSFORM |
                    BoxStyleFlags::SCROLLS_VIA_INPUT,
            ) && root_fragment.generated_clip_id().is_none() &&
                root_fragment.generated_scroll_tree_node_id().is_none()
            {
                let meta = CachedChunkMeta {
                    kind: CachedChunkKind::StackingContext {
                        is_real_sc: stacking_context.context_type ==
                            StackingContextType::StackingContext,
                        in_3d_context: stacking_context.participates_in_a_3d_rendering_context,
                    },
                    origin_x: stacking_context.containing_block_origin.x.0,
                    origin_y: stacking_context.containing_block_origin.y.0,
                    wr_spatial_id: self.builder.spatial_id(stacking_context.scroll_tree_node_id),
                    wr_clip_chain_id: self.builder.clip_chain_id(stacking_context.clip_id),
                };
                match self
                    .builder
                    .try_replay_box_chunk(root_fragment, true, meta)
                {
                    CacheLookup::Hit => return,
                    CacheLookup::Uncacheable => {
                        self.traverse_stacking_context_uncached(state, stacking_context);
                        return;
                    },
                    CacheLookup::Miss => {
                        let caret_node = self.builder.caret_place.map(|place| place.node());
                        if precheck_box_subtree_recordable(root_fragment, true, caret_node) {
                            let blockers_before = self.builder.cache_blocker_count;
                            let clips_before = self.builder.transient_clips_count;
                            self.builder.begin_chunk_record();
                            self.traverse_stacking_context_uncached(state, stacking_context);
                            let bytes = self.builder.end_chunk_record();
                            self.builder.assembled_items.extend_from_slice(&bytes);
                            let ptr = Arc::as_ptr(root_fragment) as usize;
                            if self.builder.cache_blocker_count == blockers_before &&
                                self.builder.transient_clips_count == clips_before &&
                                bytes.len() >= MIN_CACHED_CHUNK_BYTES &&
                                let Some((style_guards, visited_count, sc_count)) =
                                    collect_box_subtree_guards(root_fragment, true, caret_node)
                            {
                                self.builder.insert_cache_entry(
                                    ptr,
                                    CachedEntry::Hit(CachedDisplayChunk {
                                        fragment: CachedFragmentWeak::Box(Arc::downgrade(
                                            root_fragment,
                                        )),
                                        meta,
                                        style_guards,
                                        visited_count,
                                        sc_count,
                                        bytes,
                                    }),
                                );
                            } else {
                                self.builder.insert_cache_entry(
                                    ptr,
                                    CachedEntry::Uncacheable {
                                        fragment: CachedFragmentWeak::Box(Arc::downgrade(
                                            root_fragment,
                                        )),
                                        meta,
                                    },
                                );
                            }
                            return;
                        }
                    },
                }
            }
        }

        self.traverse_stacking_context_uncached(state, stacking_context);
    }

    fn traverse_stacking_context_uncached(
        &mut self,
        state: &TraversalState,
        stacking_context: &StackingContext,
    ) {
        let old_outlines_length = self.outlines.len();
        let state = state.push_stacking_context(stacking_context, self.paint_timing_tracking);
        let stacking_context_state = self.builder.visit_stacking_context(stacking_context);

        if let StackingContextFragments::Root = &stacking_context.fragment {
            self.builder.visit_box_for_root_background(&state);
        }

        let root_fragment = stacking_context.fragment();
        if let Some(root_fragment) = root_fragment {
            let root_sf = root_fragment.ensure_style_flags();
            if !root_sf.contains(BoxStyleFlags::IS_INLINE_BOX) {
                self.handle_box_with_flags(&state, root_fragment, root_sf);
            }
        }

        let mut children = stacking_context.children.iter().peekable();
        while children.peek().is_some_and(|child| child.z_index < 0) {
            self.traverse_stacking_context(
                &state,
                children.next().expect("Should have a value due to peek."),
            );
        }

        if let Some(root_fragment) = root_fragment {
            self.traverse_stacking_context_inner(&state, root_fragment);
        }

        for child in children {
            assert!(child.z_index >= 0);
            self.traverse_stacking_context(&state, child);
        }

        if old_outlines_length < self.outlines.len() {
            for (state, outline_fragment) in &self.outlines[old_outlines_length..] {
                self.builder.visit_box_for_outline(state, outline_fragment);
            }
            self.outlines.truncate(old_outlines_length);
        }

        self.builder
            .leave_stacking_context(&state, stacking_context_state);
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

        if !is_replaced && let Some(ref inner_state) = inner_state {
            for child in root.children.iter() {
                self.traverse_block_level_descendants_decorations(
                    inner_state,
                    child,
                    is_inline, /* in_line_box */
                );
            }
        }

        if root_sf.contains(BoxStyleFlags::HAS_COLLAPSED_TABLE_BORDERS) {
            self.builder
                .visit_box_for_collapsed_table_borders(state, root);
        }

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

        if is_inline {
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
            let step8_end = self.step8_items.len();
            if old_step8_length < step8_end {
                for i in old_step8_length..step8_end {
                    let (item_state, item) = self.step8_items[i]
                        .take()
                        .expect("Deferred step 8 item should only be taken once");
                    match item {
                        DeferredStep8Item::LineBox(positioning_fragment) => {
                            self.traverse_line_box_step8(&item_state, &positioning_fragment);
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

    fn traverse_line_box_step8(
        &mut self,
        item_state: &TraversalState,
        positioning_fragment: &Arc<PositioningFragment>,
    ) {
        let line_box_rect =
            PhysicalRect::new(item_state.origin, positioning_fragment.base.rect().size);

        if self.builder.can_use_chunk_cache() &&
            item_state.text_decorations.is_none() &&
            line_box_worth_caching(positioning_fragment)
        {
            let meta = CachedChunkMeta {
                kind: CachedChunkKind::LineBox,
                origin_x: item_state.origin.x.0,
                origin_y: item_state.origin.y.0,
                wr_spatial_id: self.builder.spatial_id(item_state.spatial_id),
                wr_clip_chain_id: self.builder.clip_chain_id(item_state.clip_id),
            };
            match self
                .builder
                .try_replay_line_box_chunk(positioning_fragment, meta)
            {
                CacheLookup::Hit => return,
                CacheLookup::Uncacheable => {
                    for child in &positioning_fragment.children {
                        self.traverse_fragment_in_a_line_box(item_state, child, line_box_rect);
                    }
                    return;
                },
                CacheLookup::Miss => {
                    let caret_node = self.builder.caret_place.map(|place| place.node());
                    if precheck_line_box_recordable(positioning_fragment, caret_node) {
                        let outlines_before = self.outlines.len();
                        let blockers_before = self.builder.cache_blocker_count;
                        let clips_before = self.builder.transient_clips_count;
                        self.builder.begin_chunk_record();
                        for child in &positioning_fragment.children {
                            self.traverse_fragment_in_a_line_box(item_state, child, line_box_rect);
                        }
                        let bytes = self.builder.end_chunk_record();
                        self.builder.assembled_items.extend_from_slice(&bytes);
                        let ptr = Arc::as_ptr(positioning_fragment) as usize;
                        if self.outlines.len() == outlines_before &&
                            self.builder.cache_blocker_count == blockers_before &&
                            self.builder.transient_clips_count == clips_before &&
                            bytes.len() >= MIN_CACHED_CHUNK_BYTES &&
                            let Some((style_guards, visited_count, sc_count)) =
                                collect_line_box_guards(positioning_fragment, caret_node)
                        {
                            self.builder.insert_cache_entry(
                                ptr,
                                CachedEntry::Hit(CachedDisplayChunk {
                                    fragment: CachedFragmentWeak::Positioning(Arc::downgrade(
                                        positioning_fragment,
                                    )),
                                    meta,
                                    style_guards,
                                    visited_count,
                                    sc_count,
                                    bytes,
                                }),
                            );
                        } else {
                            self.builder.insert_cache_entry(
                                ptr,
                                CachedEntry::Uncacheable {
                                    fragment: CachedFragmentWeak::Positioning(Arc::downgrade(
                                        positioning_fragment,
                                    )),
                                    meta,
                                },
                            );
                        }
                        return;
                    }
                },
            }
        }

        for child in &positioning_fragment.children {
            self.traverse_fragment_in_a_line_box(item_state, child, line_box_rect);
        }
    }

    fn traverse_stacking_container(
        &mut self,
        state: &TraversalState,
        root: &Arc<BoxFragment>,
        is_block_level: bool,
    ) {
        if self.builder.can_use_chunk_cache() &&
            state.text_decorations.is_none() &&
            !root.children.is_empty() &&
            root.generated_clip_id().is_none() &&
            root.generated_scroll_tree_node_id().is_none()
        {
            let meta = CachedChunkMeta {
                kind: CachedChunkKind::StackingContainer { is_block_level },
                origin_x: state.origin.x.0,
                origin_y: state.origin.y.0,
                wr_spatial_id: self.builder.spatial_id(state.spatial_id),
                wr_clip_chain_id: self.builder.clip_chain_id(state.clip_id),
            };
            match self.builder.try_replay_box_chunk(root, true, meta) {
                CacheLookup::Hit => return,
                CacheLookup::Uncacheable => {
                    self.traverse_stacking_container_uncached(state, root, is_block_level);
                    return;
                },
                CacheLookup::Miss => {
                    let caret_node = self.builder.caret_place.map(|place| place.node());
                    if precheck_box_subtree_recordable(root, true, caret_node) {
                        let blockers_before = self.builder.cache_blocker_count;
                        let clips_before = self.builder.transient_clips_count;
                        self.builder.begin_chunk_record();
                        self.traverse_stacking_container_uncached(state, root, is_block_level);
                        let bytes = self.builder.end_chunk_record();
                        self.builder.assembled_items.extend_from_slice(&bytes);
                        let ptr = Arc::as_ptr(root) as usize;
                        if self.builder.cache_blocker_count == blockers_before &&
                            self.builder.transient_clips_count == clips_before &&
                            bytes.len() >= MIN_CACHED_CHUNK_BYTES &&
                            let Some((style_guards, visited_count, sc_count)) =
                                collect_box_subtree_guards(root, true, caret_node)
                        {
                            self.builder.insert_cache_entry(
                                ptr,
                                CachedEntry::Hit(CachedDisplayChunk {
                                    fragment: CachedFragmentWeak::Box(Arc::downgrade(root)),
                                    meta,
                                    style_guards,
                                    visited_count,
                                    sc_count,
                                    bytes,
                                }),
                            );
                        } else {
                            self.builder.insert_cache_entry(
                                ptr,
                                CachedEntry::Uncacheable {
                                    fragment: CachedFragmentWeak::Box(Arc::downgrade(root)),
                                    meta,
                                },
                            );
                        }
                        return;
                    }
                },
            }
        }

        self.traverse_stacking_container_uncached(state, root, is_block_level);
    }

    fn traverse_stacking_container_uncached(
        &mut self,
        state: &TraversalState,
        root: &Arc<BoxFragment>,
        is_block_level: bool,
    ) {
        let old_outlines_length = self.outlines.len();

        if is_block_level {
            self.handle_box(state, root);
        }

        self.traverse_stacking_context_inner(state, root);

        if old_outlines_length < self.outlines.len() {
            for (state, outline_fragment) in &self.outlines[old_outlines_length..] {
                self.builder.visit_box_for_outline(state, outline_fragment);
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
                if box_fragment
                    .base
                    .flags
                    .contains(FragmentFlags::IS_COLLAPSED)
                {
                    return;
                }

                let sf = box_fragment.ensure_style_flags();

                if sf.intersects(
                    BoxStyleFlags::ESTABLISHES_SC | BoxStyleFlags::IS_STACKING_CONTAINER,
                ) {
                    return;
                }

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

                if sf.contains(BoxStyleFlags::HAS_COLLAPSED_TABLE_BORDERS) {
                    self.builder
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
                self.builder.visit_positioning(state, positioning_fragment);

                if positioning_fragment.children.is_empty() {
                    return;
                }

                if positioning_fragment.is_line_box() {
                    let line_state = state.push_positioning_fragment(
                        positioning_fragment,
                        self.paint_timing_tracking,
                    );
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
                if box_fragment
                    .base
                    .flags
                    .contains(FragmentFlags::IS_COLLAPSED)
                {
                    return;
                }

                if box_fragment.ensure_style_flags().intersects(
                    BoxStyleFlags::ESTABLISHES_SC | BoxStyleFlags::IS_STACKING_CONTAINER,
                ) {
                    return;
                }
                self.traverse_line_boxes_and_replaced_for_box(
                    state,
                    box_fragment,
                    at_root_of_stacking_context,
                );
            },
            Fragment::Positioning(positioning_fragment) if positioning_fragment.is_line_box() => {
                if positioning_fragment.children.is_empty() {
                    return;
                }
                let state = state
                    .push_positioning_fragment(positioning_fragment, self.paint_timing_tracking);
                self.traverse_line_box_step8(&state, positioning_fragment);
            },
            Fragment::Positioning(positioning_fragment) => {
                if !positioning_fragment.children.is_empty() {
                    let state = state.push_positioning_fragment(
                        positioning_fragment,
                        self.paint_timing_tracking,
                    );
                    for child in &positioning_fragment.children {
                        self.traverse_line_boxes_and_replaced(
                            &state, child, false, /* at_root_of_stacking_context */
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
                self.builder.visit_text(state, line_box_rect, text_fragment);
            },
            Fragment::AbsoluteOrFixedPositionedPlaceholder(..) |
            Fragment::Float(..) |
            Fragment::Positioning(..) => {},
            Fragment::Image(..) | Fragment::IFrame(..) => {
                unreachable!("Unexpected replaced content direct descendant of inline.")
            },
        }
    }

    fn traverse_box_in_a_line_box(
        &mut self,
        state: &TraversalState,
        box_fragment: &Arc<BoxFragment>,
        line_box_rect: PhysicalRect<Au>,
        at_stacking_context_root: bool,
    ) {
        let sf = box_fragment.ensure_style_flags();
        if !at_stacking_context_root &&
            sf.intersects(BoxStyleFlags::ESTABLISHES_SC | BoxStyleFlags::IS_STACKING_CONTAINER)
        {
            return;
        }

        let is_atomic_inline_level = sf.contains(BoxStyleFlags::IS_ATOMIC_INLINE);
        if !is_atomic_inline_level && !sf.contains(BoxStyleFlags::IS_INLINE_BOX) {
            self.traverse_line_boxes_and_replaced_for_box(
                state,
                box_fragment,
                at_stacking_context_root,
            );
            return;
        }

        self.handle_box_with_flags(state, box_fragment, sf);

        if box_fragment.is_replaced() {
            let state = state.push_box_fragment(box_fragment, sf, self.paint_timing_tracking);
            self.traverse_replaced_content(&state, box_fragment);
        } else if is_atomic_inline_level || box_fragment.is_flex_or_grid_item() {
            self.traverse_stacking_container(state, box_fragment, false /* is_block_level */);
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
                    self.builder
                        .visit_image(state, containing_block, image_fragment);
                },
                Fragment::IFrame(iframe_fragment) => {
                    self.builder.visit_iframe(state, iframe_fragment);
                },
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
        self.builder.visit_box(state, fragment);
    }
}
