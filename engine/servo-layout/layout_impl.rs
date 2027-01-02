/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

#![expect(unsafe_code)]

use std::cell::{Cell, OnceCell, Ref, RefCell};
use std::collections::HashMap;
use std::fmt::Debug;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Weak};
use std::time::{Duration, Instant};

use accesskit::{ActionRequest, Node};
use app_units::Au;
use bitflags::bitflags;
use embedder_traits::{
    EmbedderMsg, REDUCES_MOTION, ScriptToEmbedderChan, TOUCH_POINTS, Theme, UntrustedNodeAddress,
    ViewportDetails, opacities, transforms,
};
use encoding_rs::ISO_8859_8;
use euclid::{Point2D, Rect, Scale, Size2D};
use fonts::{FontContext, FontContextWebFontMethods};
use fonts_traits::{StylesheetWebFontLoadFinishedCallback, WebFontSetDifference};
use icu_locale_core::subtags::Language;
use layout_api::{
    AccessibilityActionRequest, TransitionCandidate, TransitionCaptures, AccessibilityDamage, AxesOverflow, BoxAreaType, CSSPixelRectVec,
    CaretPlace, ClipPaths, ContainerTimingRecord, DangerousStyleElement, DangerousStyleNode, HitTestFlags,
    HitTestResult, IFrameSizes, Layout, LayoutConfig, LayoutDamage, LayoutElement, LayoutFactory,
    LayoutNode, NodeRenderingType, OffsetParentResponse, PendingRestyle, PhysicalSides, QueryMsg,
    ReflowGoal, ReflowPhasesRun, ReflowRequest, ReflowRequestAccessibility, ReflowRequestRestyle,
    ReflowResult, ReflowStatistics, RestyleReason, ScrollContainerQueryFlags,
    ScrollContainerResponse, SegmentGranularity, TrustedNodeAddress, with_layout_state, SvgFilters,
};
use log::{debug, warn};
use malloc_size_of::{MallocConditionalSizeOf, MallocSizeOf, MallocSizeOfOps};
use net_traits::image_cache::ImageCache;
use paint_api::CrossProcessPaintApi;
use paint_api::display_list::{
    AxesScrollSensitivity, PaintDisplayListInfo, ScrollPosition, ScrollTree, ScrollType,
    ScrollableNodeInfo,
};
use parking_lot::{Mutex, RwLock};
use profile_traits::mem::{Report, ReportKind};
use profile_traits::time::{
    self as profile_time, TimerMetadata, TimerMetadataFrameType, TimerMetadataReflowType,
};
use profile_traits::{path, time_profile};
use rustc_hash::{FxHashMap, FxHashSet};
use script::HTML_INPUT_TYPE_SUBMIT_DEFAULT_VALUE;
use script::layout_dom::{
    ServoDangerousStyleDocument, ServoDangerousStyleElement, ServoLayoutElement, ServoLayoutNode,
};
use script_traits::{DrawAPaintImageResult, PaintWorkletError, Painter, ScriptThreadMessage};
use servo_arc::Arc as ServoArc;
use servo_base::Epoch;
use servo_base::id::{PipelineId, WebViewId};
use servo_base::text::{RangeAny, Utf32CodeUnits, Utf32CodeUnitsOrNodeOffset};
use servo_config::opts::{self, DiagnosticsLogging, DiagnosticsLoggingOption};
use servo_config::pref;
use servo_url::ServoUrl;
use style::animation::DocumentAnimationSet;
use style::context::{
    QuirksMode, RegisteredSpeculativePainter, RegisteredSpeculativePainters, SharedStyleContext,
};
use style::device::Device;
use style::device::servo::{FontMetricsProvider, MediaData};
use style::dom::{OpaqueNode, ShowSubtreeDataAndPrimaryValues, TDocument, TElement, TNode};
use style::font_metrics::FontMetrics;
use style::global_style_data::GLOBAL_STYLE_DATA;
use style::invalidation::element::relative_selector::forget_handled_anchors;
use style::invalidation::element::restyle_hints::RestyleHint;
use style::invalidation::stylesheets::{RuleChangeKind, StylesheetInvalidationSet};
use style::media_queries::{MediaList, MediaType};
use style::properties::style_structs::Font;
use style::properties::{ComputedValues, LonghandId, PropertyId};
use style::queries::values::{
    PrefersColorScheme, PrefersContrast, PrefersReducedMotion, PrefersReducedTransparency,
};
use style::selector_parser::{PseudoElement, SnapshotMap};
use style::servo::media_features::PointerCapabilities;
use style::shared_lock::{SharedRwLock, StylesheetGuards};
use style::stylesheets::scope_rule::ImplicitScopeRoot;
use style::stylesheets::view_transition_rule::NavigationType;
use style::stylesheets::{CssRule, DocumentStyleSheet, Origin, Stylesheet};
use style::stylist::Stylist;
use style::traversal::DomTraversal;
use style::traversal_flags::TraversalFlags;
use style::values::computed::font::GenericFontFamily;
use style::values::computed::{
    CSSPixelLength, FontSize, Length, NonNegativeLength, ScrollSnapStrictness, ScrollSnapType,
};
use style::values::specified::color::ColorSchemeFlags;
use style::values::specified::font::{KeywordInfo, QueryFontMetricsFlags};
use style::{Zero, driver};
use style_traits::{CSSPixel, SpeculativePainter};
use stylo_atoms::Atom;
use url::Url;
use webrender_api::ExternalScrollId;
use webrender_api::units::{DevicePixel, LayoutRect, LayoutVector2D};

use crate::accessibility::{AccessibilityContext, AccessibilityDamageMap, AccessibilityTree};
use crate::anchor_positioning::{AnchorContext, AnchoredBoxes};
use crate::context::{ImageResolver, LayoutContext, StyleImage};
use crate::display_list::{
    DisplayListBuilder, DisplayListScratch, HitTest, Masks, PaintTimingHandler, PaintedParts,
    ScrollBarStyles, StackingContextTree, ToWebRender, TopLayerContents,
};
use crate::disposal::{collect_unused_rules, dispose};
use crate::dom::NodeExt;
use crate::fades::{Fades, FadingFragment, Names};
use crate::flow::inline::text_run::height_of_upright_letter;
use crate::fragment_tree::{BoxFragment, Fragment};
use crate::layout_box_base::LayoutBoxBase;
use crate::moves::{self, Move, MovingNodes};
use crate::numbering::{CurrentNumbering, Numbering};
use crate::query::{
    BoxAreaInclusion, Movement, block_around_text, find_caret_place_in_fragment_descendants,
    find_character_offset_in_fragment_descendants, get_the_text_steps, is_moved_by_scroll_tree,
    process_box_area_request, process_box_areas_request, process_client_rect_request,
    process_containing_block_descendant_query, process_containing_block_query,
    process_current_css_zoom_query, process_effective_overflow_query,
    process_node_scroll_area_request, process_offset_parent_query, process_padding_request,
    process_resolved_font_style_query, process_resolved_style_request,
    process_scroll_container_query, process_text_areas_request, scroll_offset_around,
};
use crate::scroll_anchoring::{ScrollAnchors, Scroller};
use crate::selection::PositionInInlineFormattingContext;
use crate::style_ext::ComputedValuesExt;
use crate::traversal::{RecalcStyle, compute_damage_and_rebuild_box_tree};
use crate::{BoxTree, FragmentTree, container_queries, skipping, has_selector, host_context};

// This mutex is necessary due to syncronisation issues between two different types of thread-local storage
// which manifest themselves when the layout thread tries to layout iframes in parallel with the main page
//
// See: https://github.com/servo/servo/pull/29792
// And: https://gist.github.com/mukilan/ed57eb61b83237a05fbf6360ec5e33b0
static STYLE_THREAD_POOL: Mutex<&LazyLock<style::global_style_data::StyleThreadPool>> =
    Mutex::new(&style::global_style_data::STYLE_THREAD_POOL);

/// A CSS file to style the user agent stylesheet.
static USER_AGENT_CSS: &[u8] = include_bytes!("./stylesheets/user-agent.css");

/// A CSS file to style the user agent stylesheet in HTML documents.
static HTML_MODE_CSS: &[u8] = include_bytes!("./stylesheets/html-mode.css");

/// A CSS file to style the Servo browser.
static SERVO_CSS: &[u8] = include_bytes!("./stylesheets/servo.css");

/// A CSS file to style the presentational hints.
static PRESENTATIONAL_HINTS_CSS: &[u8] = include_bytes!("./stylesheets/presentational-hints.css");

/// Sanderling: A CSS file to style formulas.
static MATHML_CSS: &[u8] = include_bytes!("./stylesheets/mathml.css");

/// A CSS file to style the quirks mode.
static QUIRKS_MODE_CSS: &[u8] = include_bytes!("./stylesheets/quirks-mode.css");

/// A CSS file to style documents that use the ISO-8859-8 encoding.
static ISO_8859_8_CSS: &[u8] = include_bytes!("./stylesheets/iso-8859-8.css");

/// Sanderling: how many times one reflow computes styles again for containers that change their size
/// each time.
const MAX_CONTAINER_SIZE_PASSES: usize = 10;

/// Sanderling: how many times one reflow looks for contents that were left out and are near now.
const MAX_PASSES_FOR_NEW_CONTENTS: usize = 8;

/// Information needed by layout.
pub struct LayoutThread {
    /// The ID of the pipeline that we belong to.
    id: PipelineId,

    /// The webview that contains the pipeline we belong to.
    webview_id: WebViewId,

    /// The URL of the pipeline that we belong to.
    url: ServoUrl,

    /// Performs CSS selector matching and style resolution.
    stylist: Stylist,

    /// Is the current reflow of an iframe, as opposed to a root window?
    is_iframe: bool,

    /// The channel on which messages can be sent to the time profiler.
    time_profiler_chan: profile_time::ProfilerChan,

    /// The channel to send messages to the Embedder.
    embedder_chan: ScriptToEmbedderChan,

    /// Reference to the script thread image cache.
    image_cache: Arc<dyn ImageCache>,

    /// A FontContext to be used during layout.
    font_context: Arc<FontContext>,

    /// Whether or not user agent stylesheets have been added to the Stylist or not.
    have_added_user_agent_stylesheets: bool,

    // A vector of parsed `DocumentStyleSheet`s representing the corresponding `UserStyleSheet`s
    // associated with the `WebView` to which this `Layout` belongs. The `DocumentStylesheet`s might
    // be shared with `Layout`s in the same `ScriptThread`.
    user_stylesheets: Rc<Vec<DocumentStyleSheet>>,

    /// Whether or not this [`LayoutImpl`]'s [`Device`] has changed since the last restyle.
    /// If it has, a restyle is pending.
    device_has_changed: bool,

    /// Is this the first reflow in this LayoutThread?
    have_ever_generated_display_list: Cell<bool>,

    /// Whether the last display list we sent was effectively empty.
    last_display_list_was_empty: Cell<bool>,

    /// Whether a new display list is necessary due to changes to layout or stacking
    /// contexts. This is set to true every time layout changes, even when a display list
    /// isn't requested for this layout, such as for layout queries. The next time a
    /// layout requests a display list, it is produced unconditionally, even when the
    /// layout trees remain the same.
    need_new_display_list: Cell<bool>,

    /// Sanderling: Where to paint a caret that is not in a text.
    caret_place: Cell<Option<CaretPlace>>,

    /// Sanderling: The elements that the next display list names, see [`Fades`].
    fading_names: RefCell<Names>,

    /// Sanderling: What the current display list names.
    fading_fragments: RefCell<Vec<FadingFragment>>,

    /// Sanderling: Whether the painter has a new opacity for some elements, but was not told to
    /// paint them yet.
    has_new_opacities: Cell<bool>,

    /// Sanderling: What the current display list has of long things that scroll.
    painted_parts: RefCell<PaintedParts>,
    /// Sanderling: whether the page is painted as a whole by now, however long it is.
    is_page_whole: Cell<bool>,

    /// Sanderling: Whether there are changes since the last display list that the painter cannot
    /// make without a new one, see [`moves`].
    needs_whole_display_list: Cell<bool>,

    /// Sanderling: Whether something looks different than in the current display list, but too far
    /// away to be seen, see [`Fades::are_out_of_sight`].
    has_old_looks_out_of_sight: Cell<bool>,

    /// Sanderling: The transforms that the next display list names.
    moving_nodes: RefCell<MovingNodes>,

    /// Sanderling: What has moved, but was not passed on to the painter yet.
    new_moves: RefCell<Vec<Move>>,

    /// Sanderling: monotonically increasing generation counter (starting at `1`, `0` is
    /// reserved as uncomputed) incremented whenever layout runs (`ReflowPhasesRun::RanLayout`).
    /// Memoizes O(depth) lazy cumulative parent origin calculations on fragments.
    layout_generation: Cell<u64>,

    /// Whether or not the existing stacking context tree is dirty and needs to be
    /// rebuilt. This happens after a relayout or overflow update. The reason that we
    /// don't simply clear the stacking context tree when it becomes dirty is that we need
    /// to preserve scroll offsets from the old tree to the new one.
    need_new_stacking_context_tree: Cell<bool>,

    /// Sanderling: what the `<clipPath>` elements look like that boxes are cut with, and the ids of
    /// all that boxes ask for.
    clip_paths: RefCell<ClipPaths>,
    wanted_clip_paths: RefCell<FxHashSet<String>>,

    /// Sanderling: the same for the `<filter>` elements.
    svg_filters: RefCell<SvgFilters>,
    wanted_filters: RefCell<FxHashSet<String>>,

    /// Sanderling: The viewport of the latest reflow, for building a [`StackingContextTree`] when
    /// a layout query turns out to need one.
    viewport_details: Cell<ViewportDetails>,

    /// Sanderling: Whether there may be containers for size queries.
    has_containers: Cell<bool>,

    /// Sanderling: Whether `content-visibility: auto` has left something out.
    has_skipped_contents: Cell<bool>,

    /// Sanderling: Whether elements are to get their contents, which has not happened yet.
    has_new_contents: Cell<bool>,

    /// Sanderling: The boxes in the latest stacking context tree whose contents are left out. Only to
    /// be used within a reflow, see `skipping.rs`.
    skipped: RefCell<Vec<Weak<BoxFragment>>>,

    /// Sanderling: How far everything was scrolled when it was last checked which of them are near.
    looked_for_skipped_from: RefCell<FxHashMap<ExternalScrollId, LayoutVector2D>>,

    /// Sanderling: The boxes in it whose sizes have to be remembered after the next layout for the
    /// display.
    remembered: RefCell<Vec<Weak<BoxFragment>>>,

    /// Sanderling: See [`Layout::take_skipping_changes`].
    skipping_changes: RefCell<Vec<(UntrustedNodeAddress, bool)>>,

    /// Sanderling: Whether `RecalcStyle` has styled the document at least once.
    has_styled_once: Cell<bool>,

    /// Sanderling: Whether a style-only flush deferred box/fragment tree layout.
    has_pending_layout_damage: Cell<bool>,

    /// Sanderling: Whether a device change occurred during a deferred style-only flush.
    pending_device_damage: Cell<bool>,

    /// Sanderling: Deferred numbering flags accumulated during style-only flushes.
    pending_numbering_box_changes: Cell<bool>,
    pending_numbering_has_numbers: Cell<bool>,
    /// Sanderling: whether those flushes found changes in stylesheets.
    pending_stylesheets: Cell<bool>,

    /// Sanderling: The boxes that are anchored to others in the last layout.
    anchored_boxes: RefCell<AnchoredBoxes>,

    /// Sanderling: Whether some of these have to be laid out again, as their anchors were scrolled.
    has_moved_anchors: Cell<bool>,

    /// Sanderling: see the fields with these names in [`AnchorContext`].
    anchor_rules_version: Cell<usize>,
    shown_times: Cell<usize>,

    /// Sanderling: The texts of counters, list items and quotes, if there are any.
    numbering: RefCell<Option<Arc<Numbering>>>,

    /// Whether stylesheets had `@counter-style` rules in the last layout.
    has_counter_styles: Cell<bool>,

    /// Sanderling: The result of [`Self::has_scrolled`], until something may have been scrolled.
    has_scrolled: Cell<Option<bool>>,

    /// Sanderling: What keeps its place when the next layout moves it, the elements that scroll,
    /// and those that were scrolled for it since the last reflow.
    scroll_anchors: RefCell<ScrollAnchors>,
    scrollers: RefCell<Vec<Scroller>>,
    adjusted_scrolls: RefCell<Vec<ExternalScrollId>>,

    /// Sanderling: The boxes with a `scroll-snap-type` in the current layout, and those of them that
    /// a script has not heard of.
    snap_containers: RefCell<Vec<(ExternalScrollId, ScrollSnapType)>>,
    new_snap_containers: RefCell<Vec<ExternalScrollId>>,

    /// Sanderling: The top-level fragments that [`Self::stacking_context_tree`] was made from, if
    /// they are not part of [`Self::fragment_tree`] anymore. See [`Self::replace_fragment_tree`].
    old_fragments: RefCell<Vec<Fragment>>,

    /// The box tree.
    box_tree: RefCell<Option<Arc<BoxTree>>>,

    /// The fragment tree.
    fragment_tree: RefCell<Option<Rc<FragmentTree>>>,

    /// The [`StackingContextTree`] cached from previous layouts.
    stacking_context_tree: RefCell<Option<StackingContextTree>>,

    // A cache that maps image resources specified in CSS (e.g as the `url()` value
    // for `background-image` or `content` properties) to either the final resolved
    // image data, or an error if the image cache failed to load/decode the image.
    resolved_images_cache: Arc<RwLock<FxHashMap<ServoUrl, StyleImage>>>,

    /// The executors for paint worklets.
    registered_painters: RegisteredPaintersImpl,

    /// Cross-process access to the `Paint` API.
    paint_api: CrossProcessPaintApi,

    /// Sanderling: the masks that the display list uses, as images.
    masks: RefCell<Masks>,
    /// Sanderling: see [`DisplayListBuilder::build`].
    display_list_builder: RefCell<Option<webrender_api::DisplayListBuilder>>,
    /// Sanderling: reusable scratch buffers persisted across display list builds.
    display_list_scratch: RefCell<DisplayListScratch>,

    /// Debug options, copied from configuration to this `LayoutThread` in order
    /// to avoid having to constantly access the thread-safe global options.
    debug: DiagnosticsLogging,

    /// Tracks the node that was highlighted by the devtools during the last reflow.
    ///
    /// If this changed, then we need to create a new display list.
    previously_highlighted_dom_node: Cell<Option<OpaqueNode>>,

    /// The nodes in the top layer, in painting order, as of the latest reflow.
    ///
    /// If this changed, then we need to create a new stacking context tree and display list.
    top_layer: RefCell<Vec<OpaqueNode>>,

    /// Sanderling: what is painted into pictures for a view transition.
    transition_captures: RefCell<Option<Arc<TransitionCaptures>>>,

    /// Handler for all Paint Timings
    paint_timing_handler: RefCell<Option<PaintTimingHandler>>,

    /// The Container Timing records produced by the display list build of the reflow
    /// currently in progress, waiting to be handed to script on the [`ReflowResult`].
    /// Paint receives only their [`servo_base::id::ContainerTimingID`]s, via the display
    /// list, and hands them back once it knows the frame's real paint time.
    pending_container_timing_records: RefCell<Vec<ContainerTimingRecord>>,

    /// Whether accessibility is active for this Layout.
    accessibility_active: Cell<bool>,

    /// Layout's internal representation of its accessibility tree.
    /// This is `None` if accessibility is not active.
    accessibility_tree: RefCell<Option<AccessibilityTree>>,

    /// Added for Sanderling: whether something may have another place now than the accessibility tree
    /// says, and when that was last looked at, with the time it took.
    accessibility_places_are_old: Cell<bool>,
    last_accessibility_places: Cell<Option<(Instant, Duration)>>,

    /// See [Layout::force_accessibility_update()].
    force_accessibility_update_if_active: Cell<bool>,

    /// Accessibility action requests which have arrived from assistive technology since the last
    /// reflow, in chronological order.
    /// This will be `None` unless [`Self::accessibility_active`] is true.
    /// During reflow, these actions are drained and sent to the accessibility tree.
    /// A reflow will be forced if this vec is non-empty.
    pending_accessibility_actions: RefCell<Vec<ActionRequest>>,

    /// A callback to run whenever a web font from a `@font-face` rule finishes loading.
    web_font_finished_loading_callback: StylesheetWebFontLoadFinishedCallback,
}

pub struct LayoutFactoryImpl();

impl LayoutFactory for LayoutFactoryImpl {
    fn create(&self, config: LayoutConfig) -> Box<dyn Layout> {
        Box::new(LayoutThread::new(config))
    }
}

impl Drop for LayoutThread {
    fn drop(&mut self) {
        let (keys, instance_keys) = self
            .font_context
            .collect_unused_webrender_resources(true /* all */);
        self.paint_api
            .remove_unused_font_resources(self.webview_id.into(), keys, instance_keys)
    }
}

impl Layout for LayoutThread {
    fn device(&self) -> &Device {
        self.stylist.device()
    }

    fn set_theme(&mut self, theme: Theme) -> bool {
        let theme: PrefersColorScheme = theme.into();
        let device = self.stylist.device_mut();
        if theme == device.color_scheme() {
            return false;
        }

        device.set_color_scheme(theme);
        self.device_has_changed = true;
        true
    }

    fn set_page_color_schemes(&mut self, color_schemes: ColorSchemeFlags) -> bool {
        let device = self.stylist.device_mut();
        if color_schemes == device.page_color_schemes() {
            return false;
        }

        device.set_page_color_schemes(color_schemes);
        self.device_has_changed = true;
        true
    }

    fn set_viewport_details(&mut self, viewport_details: ViewportDetails) -> bool {
        let device = self.stylist.device_mut();
        let device_pixel_ratio = Scale::new(viewport_details.hidpi_scale_factor.get());
        let device_size = viewport_details.device_size.cast_unit();
        if device.viewport_size() == viewport_details.size &&
            device.device_pixel_ratio() == device_pixel_ratio &&
            device.device_size() == device_size
        {
            return false;
        }

        device.set_viewport_size(viewport_details.size);
        device.set_device_pixel_ratio(device_pixel_ratio);
        device.set_device_size(device_size);
        self.device_has_changed = true;
        true
    }

    #[servo_tracing::instrument(skip_all)]
    fn add_stylesheet(
        &mut self,
        stylesheet: ServoArc<Stylesheet>,
        before_stylesheet: Option<ServoArc<Stylesheet>>,
        scope_root: Option<ImplicitScopeRoot>,
    ) {
        let guard = stylesheet.shared_lock.read();
        let stylesheet = DocumentStyleSheet(stylesheet.clone(), scope_root);

        match before_stylesheet {
            Some(insertion_point) => self.stylist.insert_stylesheet_before(
                stylesheet,
                DocumentStyleSheet(insertion_point, None),
                &guard,
            ),
            None => self.stylist.append_stylesheet(stylesheet, &guard),
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn remove_stylesheet(&mut self, stylesheet: ServoArc<Stylesheet>) {
        let guard = stylesheet.shared_lock.read();
        let stylesheet = DocumentStyleSheet(stylesheet.clone(), None);
        self.stylist.remove_stylesheet(stylesheet, &guard);
    }

    fn note_rule_change(
        &mut self,
        stylesheet: ServoArc<Stylesheet>,
        rule: &CssRule,
        kind: RuleChangeKind,
    ) {
        let guard = stylesheet.shared_lock.read();
        let stylesheet = DocumentStyleSheet(stylesheet.clone(), None);
        self.stylist
            .rule_changed(&stylesheet, rule, &guard, kind, &[]);
    }

    #[servo_tracing::instrument(skip_all)]
    fn remove_cached_image(&mut self, url: &ServoUrl) {
        let mut resolved_images_cache = self.resolved_images_cache.write();
        resolved_images_cache.remove(url);
    }

    fn invalidate_has_selectors_before_removal(
        &self,
        node: TrustedNodeAddress,
        changes: Vec<(TrustedNodeAddress, PendingRestyle)>,
    ) -> bool {
        with_layout_state(|| has_selector::invalidate_before_removal(&self.stylist, node, changes))
    }

    fn node_rendering_type(
        &self,
        node: TrustedNodeAddress,
        pseudo: Option<PseudoElement>,
    ) -> NodeRenderingType {
        with_layout_state(|| {
            let node = unsafe { ServoLayoutNode::new(&node) };

            // Nodes that are not currently styled are never being rendered.
            if node
                .as_element()
                .is_none_or(|element| element.style_data().is_none())
            {
                return NodeRenderingType::NotRendered;
            }

            let node = match pseudo {
                Some(pseudo) => node.with_pseudo(pseudo),
                None => Some(node),
            };
            let Some(node) = node else {
                return NodeRenderingType::NotRendered;
            };
            node.rendering_type()
        })
    }

    /// Return the node corresponding to the containing block of the provided node.
    #[servo_tracing::instrument(skip_all)]
    fn query_containing_block(&self, node: TrustedNodeAddress) -> Option<UntrustedNodeAddress> {
        with_layout_state(|| {
            let node = unsafe { ServoLayoutNode::new(&node) };
            process_containing_block_query(node)
        })
    }

    /// Return the node corresponding to the containing block of the provided node.
    #[servo_tracing::instrument(skip_all)]
    fn query_containing_block_is_descendant(
        &self,
        root: TrustedNodeAddress,
        possible_descendant: TrustedNodeAddress,
    ) -> bool {
        with_layout_state(|| {
            let (root, possible_descendant) = unsafe {
                (
                    ServoLayoutNode::new(&root),
                    ServoLayoutNode::new(&possible_descendant),
                )
            };
            process_containing_block_descendant_query(root, possible_descendant)
        })
    }

    /// Return the resolved values of this node's padding rect.
    #[servo_tracing::instrument(skip_all)]
    fn query_padding(&self, node: TrustedNodeAddress) -> Option<PhysicalSides<Au>> {
        with_layout_state(|| {
            // If we have not built a fragment tree yet, there is no way we have layout information for
            // this query, which can be run without forcing a layout (for IntersectionObserver).
            if self.fragment_tree.borrow().is_none() {
                return None;
            }

            let node = unsafe { ServoLayoutNode::new(&node) };
            process_padding_request(node)
        })
    }

    /// Return the union of this node's areas in the coordinate space of the Document. This is used
    /// to implement `getBoundingClientRect()` and support many other API where the such query is
    /// required.
    ///
    /// Part of <https://drafts.csswg.org/cssom-view-1/#element-get-the-bounding-box>.
    #[servo_tracing::instrument(skip_all)]
    fn query_box_area(
        &self,
        node: TrustedNodeAddress,
        area: BoxAreaType,
        exclude_transform_and_inline: bool,
    ) -> Option<Rect<Au, CSSPixel>> {
        with_layout_state(|| {
            // If we have not built a fragment tree yet, there is no way we have layout information for
            // this query, which can be run without forcing a layout (for IntersectionObserver).
            if self.fragment_tree.borrow().is_none() {
                return None;
            }

            let node = unsafe { ServoLayoutNode::new(&node) };
            let mut stacking_context_tree = None;
            let movement = if exclude_transform_and_inline {
                Movement::Scrolled(LayoutVector2D::zero())
            } else {
                self.movement_of(node, false, &mut stacking_context_tree)?
            };
            let inclusion = if exclude_transform_and_inline {
                BoxAreaInclusion::empty()
            } else {
                BoxAreaInclusion::Transforms | BoxAreaInclusion::Inlines
            };

            process_box_area_request(self, &movement, node, area, inclusion)
        })
    }

    /// Added for Sanderling.
    fn query_box_area_at_rest(
        &self,
        node: TrustedNodeAddress,
        area: BoxAreaType,
    ) -> Option<Rect<Au, CSSPixel>> {
        with_layout_state(|| {
            self.fragment_tree.borrow().as_ref()?;
            let node = unsafe { ServoLayoutNode::new(&node) };
            let movement = Movement::Scrolled(LayoutVector2D::zero());
            process_box_area_request(self, &movement, node, area, BoxAreaInclusion::Inlines)
        })
    }

    /// Get a `Vec` of bounding boxes of this node's `Fragment`s specific area in the coordinate space of
    /// the Document. This is used to implement `getClientRects()`.
    ///
    /// See <https://drafts.csswg.org/cssom-view/#dom-element-getclientrects>.
    #[servo_tracing::instrument(skip_all)]
    fn query_box_areas(&self, node: TrustedNodeAddress, area: BoxAreaType) -> CSSPixelRectVec {
        with_layout_state(|| {
            // If we have not built a fragment tree yet, there is no way we have layout information for
            // this query, which can be run without forcing a layout (for IntersectionObserver).
            if self.fragment_tree.borrow().is_none() {
                return None;
            }

            let node = unsafe { ServoLayoutNode::new(&node) };
            let mut stacking_context_tree = None;
            let movement = self.movement_of(node, false, &mut stacking_context_tree)?;
            Some(process_box_areas_request(self, &movement, node, area))
        })
        .unwrap_or_default()
    }

    #[servo_tracing::instrument(skip_all)]
    fn query_client_rect(&self, node: TrustedNodeAddress) -> Rect<i32, CSSPixel> {
        with_layout_state(|| {
            let node = unsafe { ServoLayoutNode::new(&node) };
            process_client_rect_request(node)
        })
    }

    #[servo_tracing::instrument(skip_all)]
    fn query_current_css_zoom(&self, node: TrustedNodeAddress) -> f32 {
        with_layout_state(|| {
            let node = unsafe { ServoLayoutNode::new(&node) };
            process_current_css_zoom_query(node)
        })
    }

    #[servo_tracing::instrument(skip_all)]
    fn query_element_inner_outer_text(&self, node: layout_api::TrustedNodeAddress) -> String {
        with_layout_state(|| {
            let node = unsafe { ServoLayoutNode::new(&node) };
            get_the_text_steps(node)
        })
    }

    #[servo_tracing::instrument(skip_all)]
    fn query_offset_parent(&self, node: TrustedNodeAddress) -> OffsetParentResponse {
        with_layout_state(|| {
            let node = unsafe { ServoLayoutNode::new(&node) };
            // Only sticky positioning matters here.
            let stacking_context_tree =
                is_moved_by_scroll_tree(node, false).then(|| self.current_stacking_context_tree());
            let scroll_tree = stacking_context_tree
                .as_ref()
                .and_then(|tree| tree.as_ref())
                .map(|tree| &tree.paint_info.scroll_tree);
            process_offset_parent_query(self, scroll_tree, node)
        })
        .unwrap_or_default()
    }

    #[servo_tracing::instrument(skip_all)]
    fn query_scroll_container(
        &self,
        node: Option<TrustedNodeAddress>,
        flags: ScrollContainerQueryFlags,
    ) -> Option<ScrollContainerResponse> {
        with_layout_state(|| {
            let node = unsafe { node.as_ref().map(|node| ServoLayoutNode::new(node)) };
            let box_tree = self.box_tree.borrow();
            let box_tree = box_tree.as_ref()?;
            process_scroll_container_query(
                node,
                flags,
                box_tree.viewport_overflow,
                box_tree.writing_mode(),
            )
        })
    }

    #[servo_tracing::instrument(skip_all)]
    fn query_resolved_style(
        &self,
        node: TrustedNodeAddress,
        pseudo: Option<PseudoElement>,
        property_id: PropertyId,
        animations: DocumentAnimationSet,
        animation_timeline_value: f64,
    ) -> String {
        with_layout_state(|| {
            let node = unsafe { ServoLayoutNode::new(&node) };
            let document = unsafe { node.dangerous_style_node() }.owner_doc();
            let shared_locks = document.shared_style_locks();
            let guards = StylesheetGuards {
                author: &shared_locks.author.read(),
                ua_or_user: &shared_locks.ua_or_user.read(),
            };
            let snapshot_map = SnapshotMap::new();

            let shared_style_context = self.build_shared_style_context(
                guards,
                &snapshot_map,
                animation_timeline_value,
                &animations,
                TraversalFlags::empty(),
            );

            let fragment_tree = self.fragment_tree.borrow();
            let initial_containing_block = fragment_tree
                .as_ref()
                .map(|fragment_tree| &fragment_tree.initial_containing_block);

            process_resolved_style_request(
                &shared_style_context,
                initial_containing_block,
                node,
                &pseudo,
                &property_id,
            )
        })
    }

    fn query_accesskit_node(&self, node: TrustedNodeAddress) -> Option<Node> {
        with_layout_state(|| {
            let node = unsafe { ServoLayoutNode::new(&node) };
            let accessibility_tree = self.accessibility_tree.borrow();
            let accessibility_tree = accessibility_tree.as_ref()?;
            accessibility_tree.accesskit_node_for_dom_node(&node)
        })
    }

    #[servo_tracing::instrument(skip_all)]
    fn query_resolved_font_style(
        &self,
        node: TrustedNodeAddress,
        value: &str,
        animations: DocumentAnimationSet,
        animation_timeline_value: f64,
    ) -> Option<ServoArc<Font>> {
        with_layout_state(|| {
            let node = unsafe { ServoLayoutNode::new(&node) };
            let document = unsafe { node.dangerous_style_node() }.owner_doc();
            let shared_locks = document.shared_style_locks();
            let shared_author_lock = &shared_locks.author;
            let guards = StylesheetGuards {
                author: &shared_author_lock.read(),
                ua_or_user: &shared_locks.ua_or_user.read(),
            };
            let snapshot_map = SnapshotMap::new();
            let shared_style_context = self.build_shared_style_context(
                guards,
                &snapshot_map,
                animation_timeline_value,
                &animations,
                TraversalFlags::empty(),
            );

            process_resolved_font_style_query(
                &shared_style_context,
                node,
                value,
                self.url.clone(),
                shared_author_lock,
            )
        })
    }

    #[servo_tracing::instrument(skip_all)]
    fn query_scrolling_area(&self, node: Option<TrustedNodeAddress>) -> Rect<i32, CSSPixel> {
        with_layout_state(|| {
            let node = node.map(|node| unsafe { ServoLayoutNode::new(&node) });
            process_node_scroll_area_request(node, self.fragment_tree.borrow().clone())
        })
    }

    #[servo_tracing::instrument(skip_all)]
    fn query_text_index(
        &self,
        node: TrustedNodeAddress,
        point_in_viewport: Point2D<Au, CSSPixel>,
    ) -> Option<(OpaqueNode, Utf32CodeUnits)> {
        with_layout_state(|| {
            let node = unsafe { ServoLayoutNode::new(&node) };
            let stacking_context_tree = self.stacking_context_tree.borrow();
            let stacking_context_tree = stacking_context_tree.as_ref()?;
            find_character_offset_in_fragment_descendants(
                &node,
                stacking_context_tree,
                point_in_viewport,
            )
        })
    }

    #[servo_tracing::instrument(skip_all)]
    fn query_caret_place(
        &self,
        node: TrustedNodeAddress,
        point_in_viewport: Point2D<Au, CSSPixel>,
    ) -> Option<(OpaqueNode, Utf32CodeUnits)> {
        with_layout_state(|| {
            let node = unsafe { ServoLayoutNode::new(&node) };
            let stacking_context_tree = self.stacking_context_tree.borrow();
            find_caret_place_in_fragment_descendants(
                &node,
                stacking_context_tree.as_ref()?,
                point_in_viewport,
            )
        })
    }

    #[servo_tracing::instrument(skip_all)]
    fn query_text_areas(
        &self,
        node: TrustedNodeAddress,
        range: RangeAny<Utf32CodeUnits>,
    ) -> CSSPixelRectVec {
        with_layout_state(|| {
            if self.fragment_tree.borrow().is_none() {
                return Vec::new();
            }
            let node = unsafe { ServoLayoutNode::new(&node) };
            let mut stacking_context_tree = None;
            let Some(movement) = block_around_text(node)
                .and_then(|(block, _)| self.movement_of(block, true, &mut stacking_context_tree))
            else {
                return Vec::new();
            };
            process_text_areas_request(self, &movement, node, range)
        })
    }

    fn wanted_clip_paths(&self) -> Vec<String> {
        self.wanted_clip_paths.borrow().iter().cloned().collect()
    }

    fn set_clip_paths(&self, clip_paths: ClipPaths) {
        *self.clip_paths.borrow_mut() = clip_paths;
        self.need_new_stacking_context_tree.set(true);
        self.set_needs_new_display_list();
    }

    fn wanted_filters(&self) -> Vec<String> {
        self.wanted_filters.borrow().iter().cloned().collect()
    }

    fn set_filters(&self, filters: SvgFilters) {
        *self.svg_filters.borrow_mut() = filters;
        self.need_new_stacking_context_tree.set(true);
        self.set_needs_new_display_list();
    }

    fn set_transition_captures(&self, captures: Option<TransitionCaptures>) {
        let mut current = self.transition_captures.borrow_mut();
        if current.as_deref() != captures.as_ref() {
            *current = captures.map(Arc::new);
            self.need_new_stacking_context_tree.set(true);
            self.set_needs_new_display_list();
        }
    }

    fn query_transition_candidates(&self) -> Vec<TransitionCandidate> {
        with_layout_state(|| {
            self.stacking_context_tree
                .borrow()
                .as_ref()
                .map(crate::view_transitions::candidates)
                .unwrap_or_default()
        })
    }

    fn query_transition_between_pages(&self) -> Option<Vec<Atom>> {
        let descriptors = &self.stylist.last_view_transition_rule()?.descriptors;
        (descriptors.navigation? == NavigationType::Auto).then(|| {
            let types = descriptors.types.iter().flat_map(|types| types.iter());
            types.map(|name| name.0.clone()).collect()
        })
    }

    fn set_caret_place(&self, place: Option<CaretPlace>) {
        if self.caret_place.replace(place) != place {
            self.need_new_display_list.set(true);
            self.needs_whole_display_list.set(true);
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn query_text_segment(
        &self,
        node: TrustedNodeAddress,
        offset: Utf32CodeUnitsOrNodeOffset,
        granularity: SegmentGranularity,
    ) -> Option<(
        (OpaqueNode, Utf32CodeUnitsOrNodeOffset),
        (OpaqueNode, Utf32CodeUnitsOrNodeOffset),
    )> {
        with_layout_state(|| {
            let node = unsafe { ServoLayoutNode::new(&node) };
            PositionInInlineFormattingContext::from_dom_position_in_text_node(&node, offset)?
                .segment(granularity)
        })
    }

    #[servo_tracing::instrument(skip_all)]
    fn hit_test(
        &self,
        flags: HitTestFlags,
        point: webrender_api::units::LayoutPoint,
    ) -> HitTestResult {
        with_layout_state(|| {
            self.stacking_context_tree
                .borrow_mut()
                .as_mut()
                .map(|tree| HitTest::run(flags, tree, point))
                .unwrap_or_default()
        })
    }

    #[servo_tracing::instrument(skip_all)]
    fn query_effective_overflow(&self, node: TrustedNodeAddress) -> Option<AxesOverflow> {
        with_layout_state(|| {
            let node = unsafe { ServoLayoutNode::new(&node) };
            process_effective_overflow_query(node)
        })
    }

    fn exit_now(&mut self) {}

    fn collect_reports(&self, reports: &mut Vec<Report>, ops: &mut MallocSizeOfOps) {
        // TODO: Measure more than just display list, stylist, and font context.
        let formatted_url = &format!("url({})", self.url);
        reports.push(Report {
            path: path![formatted_url, "layout-thread", "display-list"],
            kind: ReportKind::ExplicitJemallocHeapSize,
            size: 0,
        });

        reports.push(Report {
            path: path![formatted_url, "layout-thread", "stylist"],
            kind: ReportKind::ExplicitJemallocHeapSize,
            size: self.stylist.size_of(ops),
        });

        reports.push(Report {
            path: path![formatted_url, "layout-thread", "font-context"],
            kind: ReportKind::ExplicitJemallocHeapSize,
            size: self.font_context.conditional_size_of(ops),
        });

        reports.push(Report {
            path: path![formatted_url, "layout-thread", "box-tree"],
            kind: ReportKind::ExplicitJemallocHeapSize,
            size: self
                .box_tree
                .borrow()
                .as_ref()
                .map_or(0, |tree| tree.conditional_size_of(ops)),
        });

        reports.push(Report {
            path: path![formatted_url, "layout-thread", "fragment-tree"],
            kind: ReportKind::ExplicitJemallocHeapSize,
            size: self
                .fragment_tree
                .borrow()
                .as_ref()
                .map(|tree| tree.conditional_size_of(ops))
                .unwrap_or_default(),
        });

        reports.push(Report {
            path: path![formatted_url, "layout-thread", "stacking-context-tree"],
            kind: ReportKind::ExplicitJemallocHeapSize,
            size: self.stacking_context_tree.size_of(ops),
        });

        reports.extend(self.image_cache.memory_reports(formatted_url, ops));
    }

    fn set_quirks_mode(&mut self, quirks_mode: QuirksMode) {
        self.stylist.set_quirks_mode(quirks_mode);
    }

    fn reflow(&mut self, reflow_request: ReflowRequest) -> Option<ReflowResult> {
        let is_shown = matches!(reflow_request.reflow_goal, ReflowGoal::UpdateTheRendering);
        forget_handled_anchors();
        let result = time_profile!(
            profile_time::ProfilerCategory::Layout,
            self.profiler_metadata(),
            self.time_profiler_chan.clone(),
            || with_layout_state(|| self.handle_reflow(reflow_request)),
        );
        forget_handled_anchors();
        if is_shown {
            self.shown_times.set(self.shown_times.get() + 1);
        }
        result
    }

    fn ensure_stacking_context_tree(&self, viewport_details: ViewportDetails) {
        with_layout_state(|| {
            if self.stacking_context_tree.borrow().is_some() &&
                !self.need_new_stacking_context_tree.get()
            {
                return;
            }
            self.build_stacking_context_tree(viewport_details);
        })
    }

    fn register_paint_worklet_modules(
        &mut self,
        _name: Atom,
        _properties: Vec<Atom>,
        _painter: Box<dyn Painter>,
    ) {
    }

    fn set_scroll_offsets_from_renderer(
        &mut self,
        scroll_states: &FxHashMap<ExternalScrollId, ScrollPosition>,
    ) {
        self.has_scrolled.set(None);
        if self.has_old_looks_out_of_sight.get() {
            self.set_needs_new_display_list();
        }
        let mut stacking_context_tree_ref = self.stacking_context_tree.borrow_mut();
        let Some(stacking_context_tree) = stacking_context_tree_ref.as_mut() else {
            warn!("Received scroll offsets before finishing layout.");
            return;
        };

        let offsets = stacking_context_tree
            .paint_info
            .scroll_tree
            .set_all_scroll_offsets(scroll_states);
        self.note_scrolling(&stacking_context_tree.paint_info.scroll_tree);
        drop(stacking_context_tree_ref);
        if !offsets.is_empty() {
            self.note_moved_anchors();
            self.note_scrolling_to_skipped(&offsets);
        }

        // Accessibility node bounds are relative to the viewport origin, so a renderer scroll
        // makes every one of them stale without any reflow occurring. Requesting an accessibility
        // update schedules a rendering update and prevents that update's reflow from being skipped,
        // allowing the bounds to be recomputed against the new scroll offsets. See #47161 for a
        // transform-based alternative to recomputing every node.
        if self.accessibility_active() {
            let mut accessibility_tree = self.accessibility_tree.borrow_mut();
            if let Some(accessibility_tree) = accessibility_tree.as_mut() {
                accessibility_tree.add_pending_scroll_updates(offsets);
            };

            self.set_force_accessibility_update_if_active();
        }
    }

    fn scroll_offset(
        &self,
        id: ExternalScrollId,
        node: Option<TrustedNodeAddress>,
    ) -> Option<LayoutVector2D> {
        with_layout_state(|| {
            if self.needs_stacking_context_tree() {
                if !self.has_scrolled() {
                    return None;
                }
                let node = node.map(|node| unsafe { ServoLayoutNode::new(&node) });
                if let Some(offset) = self.scroll_offset_without_new_tree(node) {
                    return Some(offset);
                }
            }
            self.current_stacking_context_tree()
                .as_ref()
                .and_then(|tree| tree.paint_info.scroll_tree.scroll_offset(id))
        })
    }

    fn show_skipped_contents(&self, node: TrustedNodeAddress, inside: bool) -> bool {
        if !self.has_skipped_contents.get() {
            return false;
        }
        let has_shown = with_layout_state(|| {
            skipping::measure_around(unsafe { ServoLayoutNode::new(&node) }, inside)
        });
        if has_shown {
            self.has_new_contents.set(true);
        }
        has_shown
    }

    fn take_skipping_changes(&self) -> Vec<(UntrustedNodeAddress, bool)> {
        self.skipping_changes.take()
    }

    fn show_skipped_contents_for_style(
        &self,
        node: TrustedNodeAddress,
        property: &PropertyId,
    ) -> bool {
        let goal = ReflowGoal::LayoutQuery(QueryMsg::ResolvedStyleQuery(property.clone()));
        self.has_skipped_contents.get() &&
            !ReflowPhases::necessary(&goal).is_empty() &&
            self.show_skipped_contents(node, false)
    }

    fn needs_new_display_list(&self) -> bool {
        self.need_new_display_list.get() ||
            self.has_new_opacities.get() ||
            self.has_pending_layout_damage.get()
    }

    fn set_needs_new_display_list(&self) {
        self.need_new_display_list.set(true);
        self.needs_whole_display_list.set(true);
    }

    fn paint_whole_page(&self) {
        if self.is_page_whole.replace(true) {
            return;
        }
        if let Some(tree) = self.stacking_context_tree.borrow().as_ref() &&
            self.painted_parts
                .borrow()
                .lack_some_of_page(&tree.paint_info.scroll_tree)
        {
            self.set_needs_new_display_list();
        }
    }

    fn has_pending_layout_damage(&self) -> bool {
        self.has_pending_layout_damage.get()
    }

    /// <https://drafts.css-houdini.org/css-properties-values-api-1/#the-registerproperty-function>
    fn stylist_mut(&mut self) -> &mut Stylist {
        &mut self.stylist
    }

    fn set_accessibility_active(&self, active: bool, epoch: Epoch) {
        self.accessibility_active.set(active);
        if !active {
            self.accessibility_places_are_old.set(false);
            self.last_accessibility_places.set(None);
            self.accessibility_tree.replace(None);
            self.pending_accessibility_actions.borrow_mut().clear();
            return;
        }

        self.set_force_accessibility_update_if_active();
        let mut accessibility_tree = self.accessibility_tree.borrow_mut();
        if accessibility_tree.is_none() {
            *accessibility_tree = Some(AccessibilityTree::new(self.id.into(), epoch));
        }
    }

    fn accessibility_active(&self) -> bool {
        self.accessibility_active.get()
    }

    fn needs_accessibility_update(&self) -> bool {
        if !self.accessibility_active() {
            return false;
        }
        if self.force_accessibility_update_if_active.get() {
            return true;
        }
        if !self.pending_accessibility_actions.borrow().is_empty() {
            return true;
        }

        self.accessibility_places_are_old.get()
    }

    fn set_force_accessibility_update_if_active(&self) {
        self.force_accessibility_update_if_active.set(true);
    }

    fn handle_accessibility_action(&self, action_request: ActionRequest) {
        self.pending_accessibility_actions
            .borrow_mut()
            .push(action_request);
    }

    fn font_context(&self) -> &Arc<FontContext> {
        &self.font_context
    }
}

impl LayoutThread {
    fn new(config: LayoutConfig) -> LayoutThread {
        // Let webrender know about this pipeline by sending an empty display list.
        config
            .paint_api
            .send_initial_transaction(config.webview_id, config.id.into());

        let mut font = Font::initial_values();
        let default_font_size = pref!(fonts_default_size);
        font.font_size = FontSize {
            computed_size: NonNegativeLength::new(default_font_size as f32),
            used_size: NonNegativeLength::new(default_font_size as f32),
            keyword_info: KeywordInfo::medium(),
        };

        // The device pixel ratio is incorrect (it does not have the hidpi value),
        // but it will be set correctly when the initial reflow takes place.
        let device = Device::new(
            ComputedValues::initial_values_with_font_override(font),
            Box::new(LayoutFontMetricsProvider(config.font_context.clone())),
            Box::from(HTML_INPUT_TYPE_SUBMIT_DEFAULT_VALUE),
            config.document_random_hasher_key,
            MediaData {
                media_type: if config.viewport_details.is_paper {
                    MediaType::print()
                } else {
                    MediaType::screen()
                },
                quirks_mode: QuirksMode::NoQuirks,
                viewport_size: config.viewport_details.size,
                device_size: config.viewport_details.device_size.cast_unit(),
                device_pixel_ratio: Scale::new(config.viewport_details.hidpi_scale_factor.get()),
                prefers_color_scheme: config.theme.into(),
                primary_pointer_capabilities: PointerCapabilities::default(),
                // Changed for Sanderling: there may be a touch screen beside the mouse.
                all_pointer_capabilities: if TOUCH_POINTS.load(Ordering::Relaxed) > 0 {
                    PointerCapabilities::default() | PointerCapabilities::COARSE
                } else {
                    PointerCapabilities::default()
                },
                // TODO: Obtain these from the embedder via a delegate or preferences.
                prefers_contrast: PrefersContrast::NoPreference,
                // Changed for Sanderling: what the system says.
                prefers_reduced_motion: if REDUCES_MOTION.load(Ordering::Relaxed) {
                    PrefersReducedMotion::Reduce
                } else {
                    PrefersReducedMotion::NoPreference
                },
                prefers_reduced_transparency: PrefersReducedTransparency::NoPreference,
            },
        );

        let locked_script_channel = Mutex::new(config.script_chan.clone());
        let pipeline_id = config.id;
        let web_font_finished_loading_callback = Arc::new(move |event| {
            let _ = locked_script_channel
                .lock()
                .send(ScriptThreadMessage::WebFontLoadFinished(pipeline_id, event));
        })
            as StylesheetWebFontLoadFinishedCallback;
        // Added for Sanderling: for fonts that scripts have added and that text needs now.
        config
            .font_context
            .set_script_font_callback(web_font_finished_loading_callback.clone());

        LayoutThread {
            id: config.id,
            webview_id: config.webview_id,
            url: config.url,
            is_iframe: config.is_iframe,
            time_profiler_chan: config.time_profiler_chan,
            embedder_chan: config.embedder_chan.clone(),
            registered_painters: RegisteredPaintersImpl(Default::default()),
            image_cache: config.image_cache,
            font_context: config.font_context,
            have_added_user_agent_stylesheets: false,
            have_ever_generated_display_list: Cell::new(false),
            last_display_list_was_empty: Cell::new(true),
            device_has_changed: false,
            layout_generation: Cell::new(1),
            need_new_display_list: Cell::new(false),
            caret_place: Default::default(),
            fading_names: Default::default(),
            fading_fragments: Default::default(),
            has_new_opacities: Cell::new(false),
            has_old_looks_out_of_sight: Cell::new(false),
            painted_parts: Default::default(),
            is_page_whole: Default::default(),
            needs_whole_display_list: Cell::new(true),
            moving_nodes: Default::default(),
            new_moves: Default::default(),
            need_new_stacking_context_tree: Cell::new(false),
            clip_paths: Default::default(),
            wanted_clip_paths: Default::default(),
            svg_filters: Default::default(),
            wanted_filters: Default::default(),
            viewport_details: Cell::new(config.viewport_details),
            has_containers: Cell::new(false),
            has_skipped_contents: Cell::new(false),
            has_new_contents: Cell::new(false),
            skipped: Default::default(),
            looked_for_skipped_from: Default::default(),
            remembered: Default::default(),
            skipping_changes: Default::default(),
            has_styled_once: Cell::new(false),
            has_pending_layout_damage: Cell::new(false),
            pending_device_damage: Cell::new(false),
            pending_numbering_box_changes: Cell::new(false),
            pending_numbering_has_numbers: Cell::new(false),
            pending_stylesheets: Cell::new(false),
            anchored_boxes: RefCell::default(),
            has_moved_anchors: Cell::new(false),
            anchor_rules_version: Cell::new(0),
            shown_times: Cell::new(0),
            numbering: Default::default(),
            has_counter_styles: Cell::new(false),
            has_scrolled: Cell::new(None),
            scroll_anchors: Default::default(),
            scrollers: Default::default(),
            adjusted_scrolls: Default::default(),
            snap_containers: Default::default(),
            new_snap_containers: Default::default(),
            old_fragments: Default::default(),
            box_tree: Default::default(),
            fragment_tree: Default::default(),
            stacking_context_tree: Default::default(),
            masks: RefCell::new(Masks::new(config.paint_api.clone())),
            display_list_builder: Default::default(),
            display_list_scratch: Default::default(),
            paint_api: config.paint_api,
            stylist: Stylist::new(device, QuirksMode::NoQuirks),
            resolved_images_cache: Default::default(),
            debug: opts::get().debug.clone(),
            previously_highlighted_dom_node: Cell::new(None),
            top_layer: Default::default(),
            transition_captures: Default::default(),
            paint_timing_handler: Default::default(),
            pending_container_timing_records: Default::default(),
            user_stylesheets: config.user_stylesheets,
            accessibility_active: Cell::new(false),
            accessibility_tree: Default::default(),
            accessibility_places_are_old: Cell::new(false),
            last_accessibility_places: Cell::new(None),
            force_accessibility_update_if_active: Cell::new(false),
            pending_accessibility_actions: RefCell::new(vec![]),
            web_font_finished_loading_callback,
        }
    }

    fn build_shared_style_context<'a>(
        &'a self,
        guards: StylesheetGuards<'a>,
        snapshot_map: &'a SnapshotMap,
        animation_timeline_value: f64,
        animations: &DocumentAnimationSet,
        traversal_flags: TraversalFlags,
    ) -> SharedStyleContext<'a> {
        SharedStyleContext {
            stylist: &self.stylist,
            options: GLOBAL_STYLE_DATA.options.clone(),
            guards,
            visited_styles_enabled: true,
            animations: animations.clone(),
            registered_speculative_painters: &self.registered_painters,
            current_time_for_animations: animation_timeline_value,
            traversal_flags,
            snapshot_map,
        }
    }

    /// In some cases, if a restyle isn't necessary we can skip doing any work for layout
    /// entirely. This check allows us to return early from layout without doing any work
    /// at all.
    fn can_skip_reflow_request_entirely(&self, reflow_request: &ReflowRequest) -> bool {
        // If a restyle is necessary, restyle and reflow is a necessity.
        if reflow_request.restyle.is_some() {
            return false;
        }
        if self.has_to_move_anchored_boxes(reflow_request) || self.has_new_contents.get() {
            return false;
        }
        // If the accessibility tree needs an update, we need reflow to build the accessibility tree.
        if self.needs_accessibility_update() || reflow_request.accessibility.is_some() {
            return false;
        }

        let necessary_phases = ReflowPhases::necessary(&reflow_request.reflow_goal);

        // Sanderling: style-only queries can skip reflow once we have styled at least once,
        // even if box/fragment tree layout is still deferred.
        if necessary_phases.is_empty() {
            return self.has_styled_once.get();
        }

        // We need at least a box/fragment tree and no deferred layout damage.
        if self.has_pending_layout_damage.get() || self.fragment_tree.borrow().is_none() {
            return false;
        }

        // If only box/fragment tree layout is required, and it's up-to-date, we can skip.
        if necessary_phases == ReflowPhases::Layout {
            return true;
        }

        // If only layout and stacking context tree are required, and SCT is up-to-date,
        // layout is unnecessary, otherwise a layout is necessary.
        if necessary_phases == (ReflowPhases::Layout | ReflowPhases::StackingContextTreeConstruction)
        {
            return self.stacking_context_tree.borrow().is_some() &&
                !self.need_new_stacking_context_tree.get();
        }

        // Otherwise, the only interesting thing is whether the current display
        // list is up-to-date.
        assert_eq!(
            necessary_phases,
            ReflowPhases::Layout |
                ReflowPhases::StackingContextTreeConstruction |
                ReflowPhases::DisplayListConstruction
        );
        !self.need_new_display_list.get() && !self.has_new_opacities.get()
    }

    fn maybe_print_reflow_event(&self, reflow_request: &ReflowRequest) {
        if !self
            .debug
            .is_enabled(DiagnosticsLoggingOption::RelayoutEvent)
        {
            return;
        }

        println!(
            "**** Reflow({}) => {:?}, {:?}",
            self.id,
            reflow_request.reflow_goal,
            reflow_request
                .restyle
                .as_ref()
                .map(|restyle| restyle.reason)
                .unwrap_or_default()
        );
    }

    /// Checks whether we need to update the scroll node, and report whether the
    /// node is scrolled. We need to update the scroll node whenever it is requested.
    fn handle_update_scroll_node_request(&self, reflow_request: &ReflowRequest) -> bool {
        if let ReflowGoal::UpdateScrollNode(external_scroll_id, offset) = reflow_request.reflow_goal
        {
            self.set_scroll_offset_from_script(external_scroll_id, offset)
        } else {
            false
        }
    }

    fn handle_accessibility_tree_update(
        &self,
        root_element: &ServoLayoutNode,
        accessibility_damage: Option<AccessibilityDamageMap>,
        reflow_accessibility: Option<ReflowRequestAccessibility>,
        pending_accessibility_actions: &mut Vec<AccessibilityActionRequest>,
        reflow_statistics: &mut ReflowStatistics,
    ) -> bool {
        let Some(reflow_accessibility) = reflow_accessibility else {
            return false;
        };
        let Some(damage) = accessibility_damage else {
            return false;
        };
        if damage.is_empty() &&
            !self.force_accessibility_update_if_active.get() &&
            self.pending_accessibility_actions.borrow().is_empty()
        {
            return false;
        }

        let mut accessibility_tree = self.accessibility_tree.borrow_mut();
        let Some(accessibility_tree) = accessibility_tree.as_mut() else {
            return false;
        };

        let accessibility_tree = &mut *accessibility_tree;

        let stacking_context_tree = self.stacking_context_tree.borrow();
        let Some(stacking_context_tree) = stacking_context_tree.as_ref() else {
            return false;
        };
        debug_assert!(!self.need_new_stacking_context_tree.get());

        let accessibility_context = AccessibilityContext {
            layout_thread: self,
            stacking_context_tree,
            focused_element: reflow_accessibility.focused_element,
            rooted_nodes_for_integrity_check: reflow_accessibility.rooted_nodes_for_integrity_check,
        };

        let action_requests = self.pending_accessibility_actions.take();

        let (tree_update, counters) = accessibility_tree.update_tree(
            root_element,
            damage,
            action_requests,
            accessibility_context,
        );
        if let Some(tree_update) = tree_update {
            // FIXME: Handle send error. Could have a method on accessibility tree to
            // finalise after sending, removing accessibility damage? On fail, retain damage
            // for next reflow, as well as retaining document.needs_accessibility_update.
            let _ = self
                .embedder_chan
                .send(EmbedderMsg::AccessibilityTreeUpdate(
                    self.webview_id,
                    tree_update,
                    accessibility_tree.embedder_epoch(),
                ));
        }

        reflow_statistics.nodes_updated_from_dom = counters.nodes_updated_from_dom;
        reflow_statistics.nodes_updated_from_tree = counters.nodes_updated_from_tree;
        reflow_statistics.nodes_updated_bounds = counters.nodes_updated_bounds;
        reflow_statistics.nodes_in_tree_update = counters.nodes_in_tree_update;

        self.force_accessibility_update_if_active.set(false);

        *pending_accessibility_actions = accessibility_tree.take_pending_actions();

        true
    }

    /// The high-level routine that performs layout.
    #[servo_tracing::instrument(
        skip_all,
        fields(
            goal = tracing::field::debug(&reflow_request.reflow_goal),
            webview_id = tracing::field::display(self.webview_id),
        )
    )]
    fn handle_reflow(&mut self, mut reflow_request: ReflowRequest) -> Option<ReflowResult> {
        self.maybe_print_reflow_event(&reflow_request);
        self.viewport_details.set(reflow_request.viewport_details);

        // Sanderling: what a script scrolls to may not be painted yet.
        if !self.needs_stacking_context_tree() &&
            self.has_to_paint_before_scrolling(&reflow_request)
        {
            self.set_needs_new_display_list();
        }

        if self.can_skip_reflow_request_entirely(&reflow_request) {
            // We can skip layout, but we might need to update a scroll node.
            return self
                .handle_update_scroll_node_request(&reflow_request)
                .then(|| ReflowResult {
                    reflow_phases_run: ReflowPhasesRun::UpdatedScrollNodeOffset,
                    ..Default::default()
                });
        }
        self.has_scrolled.set(None);

        let document = unsafe { ServoLayoutNode::new(&reflow_request.document) };
        let document = unsafe { document.dangerous_style_node() }
            .as_document()
            .unwrap();
        let Some(root_element) = document.root_element() else {
            debug!("layout: No root node: bailing");
            return self.maybe_clear_layout_trees_and_send_empty_display_list(&reflow_request);
        };

        let image_resolver = Arc::new(ImageResolver {
            origin: reflow_request.origin.clone(),
            image_cache: self.image_cache.clone(),
            resolved_images_cache: self.resolved_images_cache.clone(),
            pending_images: Mutex::default(),
            pending_rasterization_images: Mutex::default(),
            pending_svg_elements_for_serialization: Mutex::default(),
            animating_images: reflow_request.animating_images.clone(),
            animation_timeline_value: reflow_request.animation_timeline_value,
            device_pixel_ratio: self.device().device_pixel_ratio().get(),
        });
        let mut reflow_statistics = Default::default();

        // Sanderling: this is a layout for new places only, without new styles.
        let restyle_nothing = || ReflowRequestRestyle {
            reason: RestyleReason::DOMChanged,
            dirty_root: Some(root_element.as_node().trusted_address()),
            stylesheets_changed: false,
            has_unknown_stylesheet_changes: false,
            pending_restyles: Vec::new(),
            changed_parents: Vec::new(),
            moved_nodes: Vec::new(),
        };
        if self.has_to_move_anchored_boxes(&reflow_request) {
            reflow_request.restyle = Some(restyle_nothing());
        }
        if self.has_new_contents.take() {
            let root = root_element.as_node().trusted_address();
            reflow_request
                .restyle
                .get_or_insert_with(restyle_nothing)
                .dirty_root = Some(root);
        }

        let mut reflow_accessibility = std::mem::take(&mut reflow_request.accessibility);
        let mut accessibility_damage = to_accessibility_damage_map(
            reflow_accessibility
                .as_mut()
                .map(|accessibility| std::mem::take(&mut accessibility.damage)),
        );

        let (mut reflow_phases_run, mut iframe_sizes, changed_web_fonts) = self
            .restyle_and_build_trees(
                &mut reflow_request,
                document,
                root_element,
                &image_resolver,
                accessibility_damage.as_mut(),
            );

        // Sanderling: styles may depend on the sizes that this layout has given to containers. A size
        // that keeps changing is left as it is after a while.
        let mut pass = 0;
        while self.has_containers.get() &&
            reflow_phases_run.contains(ReflowPhasesRun::RanLayout) &&
            container_queries::note_sizes(root_element, pass >= MAX_CONTAINER_SIZE_PASSES)
        {
            pass += 1;
            reflow_request.restyle = Some(restyle_nothing());
            let (phases_run, sizes, _) = self.restyle_and_build_trees(
                &mut reflow_request,
                document,
                root_element,
                &image_resolver,
                accessibility_damage.as_mut(),
            );
            iframe_sizes.extend(sizes);
            if !phases_run.contains(ReflowPhasesRun::RanLayout) {
                break;
            }
        }

        if self.build_stacking_context_tree_for_reflow(&reflow_request) {
            reflow_phases_run.insert(ReflowPhasesRun::BuiltStackingContextTree);

            // Sanderling: with less in it, something may not be scrolled as far as it was.
            if self.has_moved_anchors.get() {
                reflow_request.restyle = Some(restyle_nothing());
                let (phases_run, sizes, _) = self.restyle_and_build_trees(
                    &mut reflow_request,
                    document,
                    root_element,
                    &image_resolver,
                    accessibility_damage.as_mut(),
                );
                reflow_phases_run.insert(phases_run);
                iframe_sizes.extend(sizes);
                self.build_stacking_context_tree_for_reflow(&reflow_request);
            }
        }

        // Sanderling: what is near gets its contents. There may be more such elements in them, and
        // what was far away can have moved.
        let mut pass = 0;
        while pass < MAX_PASSES_FOR_NEW_CONTENTS &&
            ReflowPhases::necessary(&reflow_request.reflow_goal)
                .contains(ReflowPhases::DisplayListConstruction) &&
            self.show_near_contents()
        {
            pass += 1;
            self.has_new_contents.set(false);
            loop {
                reflow_request.restyle = Some(restyle_nothing());
                let (phases_run, sizes, _) = self.restyle_and_build_trees(
                    &mut reflow_request,
                    document,
                    root_element,
                    &image_resolver,
                    accessibility_damage.as_mut(),
                );
                reflow_phases_run.insert(phases_run);
                iframe_sizes.extend(sizes);
                // Containers for size queries may be among the new contents.
                if !self.has_containers.get() || !container_queries::note_sizes(root_element, true) {
                    break;
                }
            }
            self.build_stacking_context_tree_for_reflow(&reflow_request);
        }

        if ReflowPhases::necessary(&reflow_request.reflow_goal)
            .contains(ReflowPhases::DisplayListConstruction)
        {
            let boxes = self.remembered.take();
            let skipped = self.skipped.borrow();
            if (!boxes.is_empty() || !skipped.is_empty()) && !self.needs_stacking_context_tree() {
                self.note_where_skipped_was_looked_for();
                // SAFETY: The stacking context tree was built above, in this reflow or in one after
                // which no box has changed.
                let mut changes = self.skipping_changes.borrow_mut();
                unsafe {
                    skipping::remember_sizes(&boxes);
                    skipping::changes(&boxes, false, &mut changes);
                    skipping::changes(&skipped, true, &mut changes);
                }
            }
        }

        let mut early_scroll = None;
        if self.has_to_paint_before_scrolling(&reflow_request) &&
            let ReflowGoal::UpdateScrollNode(id, offset) = reflow_request.reflow_goal
        {
            self.set_needs_new_display_list();
            early_scroll = self
                .scroll_in_scroll_tree(id, offset)
                .map(|offset| (id, offset));
        }
        if let Some(tree) = self.stacking_context_tree.borrow_mut().as_mut() {
            tree.paint_info.early_scroll = early_scroll;
        }
        if self.build_display_list(
            &reflow_request,
            document,
            root_element,
            &image_resolver,
            &mut reflow_statistics,
        ) {
            reflow_phases_run.insert(ReflowPhasesRun::BuiltDisplayList);
        }
        if self.has_new_opacities.get() &&
            ReflowPhases::necessary(&reflow_request.reflow_goal)
                .contains(ReflowPhases::DisplayListConstruction)
        {
            self.has_new_opacities.set(false);
            // What this asks for is a new frame, nothing more.
            reflow_phases_run.insert(ReflowPhasesRun::UpdatedImageData);
        }
        if let Some((id, offset)) = early_scroll {
            self.pass_on_scroll_offset(id, offset);
            reflow_phases_run.insert(ReflowPhasesRun::UpdatedScrollNodeOffset);
        } else if self.handle_update_scroll_node_request(&reflow_request) {
            reflow_phases_run.insert(ReflowPhasesRun::UpdatedScrollNodeOffset);
        }
        // Changed for Sanderling: to ask for the place of everything takes long on a large page, and
        // pages with something moving are laid out all the time. So most of the time stays theirs.
        let is_due = (self.last_accessibility_places.get())
            .is_none_or(|(at, took)| at.elapsed() >= (took * 8).max(Duration::from_millis(50)));
        let mut places_since = None;
        if is_due &&
            self.accessibility_places_are_old.get() &&
            let Some(damage) = accessibility_damage.as_mut()
        {
            let node = root_element.as_node();
            damage
                .entry(node.opaque())
                .or_insert((node, AccessibilityDamage::empty()))
                .1
                .insert(AccessibilityDamage::Layout);
            places_since = Some(Instant::now());
        }
        let mut pending_accessibility_actions = vec![];
        if self.handle_accessibility_tree_update(
            &root_element.as_node(),
            accessibility_damage,
            reflow_accessibility,
            &mut pending_accessibility_actions,
            &mut reflow_statistics,
        ) {
            reflow_phases_run.insert(ReflowPhasesRun::UpdatedAccessibilityTree);
            if let Some(since) = places_since {
                self.accessibility_places_are_old.set(false);
                self.last_accessibility_places
                    .set(Some((Instant::now(), since.elapsed())));
            }
        }

        if self.debug.is_enabled(DiagnosticsLoggingOption::FlowTree) &&
            reflow_phases_run.contains(ReflowPhasesRun::RanLayout) &&
            let Some(fragment_tree) = &*self.fragment_tree.borrow()
        {
            fragment_tree.print();
        }

        let pending_images = std::mem::take(&mut *image_resolver.pending_images.lock());
        let pending_rasterization_images =
            std::mem::take(&mut *image_resolver.pending_rasterization_images.lock());
        let pending_svg_elements_for_serialization =
            std::mem::take(&mut *image_resolver.pending_svg_elements_for_serialization.lock());

        let lcp_candidate = self
            .paint_timing_handler
            .borrow()
            .as_ref()
            .map(|handler| handler.largest_contentful_paint_candidate())
            .unwrap_or_default();

        Some(ReflowResult {
            reflow_phases_run,
            pending_images,
            pending_rasterization_images,
            pending_svg_elements_for_serialization,
            // Sanderling: do not overwrite iframe sizes with an empty map when layout was deferred.
            iframe_sizes: (!reflow_phases_run.contains(ReflowPhasesRun::DeferredLayout))
                .then_some(iframe_sizes),
            reflow_statistics,
            changed_web_fonts,
            lcp_candidate,
            pending_accessibility_actions,
            container_timing_records: std::mem::take(
                &mut *self.pending_container_timing_records.borrow_mut(),
            ),
            adjusted_scrolls: self.take_adjusted_scrolls(),
            new_snap_containers: self.take_new_snap_containers(),
        })
    }

    #[servo_tracing::instrument(skip_all)]
    fn prepare_stylist_for_reflow<'dom>(
        &mut self,
        reflow_request: &ReflowRequest,
        document: ServoDangerousStyleDocument<'dom>,
        guards: &StylesheetGuards,
        ua_stylesheets: &UserAgentStylesheets,
    ) -> StylistStylesheetUpdate {
        let need_user_agent_stylesheet_addition = !self.have_added_user_agent_stylesheets;
        if need_user_agent_stylesheet_addition {
            for stylesheet in &ua_stylesheets.user_agent_stylesheets {
                self.stylist
                    .append_stylesheet(stylesheet.clone(), guards.ua_or_user);
            }

            if document.is_html_document() {
                self.stylist.append_stylesheet(
                    ua_stylesheets.html_mode_stylesheet.clone(),
                    guards.ua_or_user,
                );

                if document.encoding() == ISO_8859_8 {
                    self.stylist.append_stylesheet(
                        ua_stylesheets.iso_8859_8_stylesheet.clone(),
                        guards.ua_or_user,
                    );
                }
            }

            for user_stylesheet in self.user_stylesheets.iter() {
                self.stylist
                    .append_stylesheet(user_stylesheet.clone(), guards.ua_or_user);
            }

            if self.stylist.quirks_mode() == QuirksMode::Quirks {
                self.stylist.append_stylesheet(
                    ua_stylesheets.quirks_mode_stylesheet.clone(),
                    guards.ua_or_user,
                );
            }
            self.have_added_user_agent_stylesheets = true;
        }

        // Sanderling: only then. The stylist finds out by itself which elements the stylesheets and
        // rules matter for that have come and gone.
        if (reflow_request.restyle.as_ref())
            .is_some_and(|restyle| restyle.has_unknown_stylesheet_changes)
        {
            self.stylist
                .force_stylesheet_origins_dirty(Origin::Author.into());
        }

        let have_shadow_styles_changed =
            document.flush_shadow_root_stylesheets_if_necessary(&mut self.stylist, guards.author);

        let invalidation_set = self.stylist.flush(guards);

        let changed_web_fonts =
            if need_user_agent_stylesheet_addition || reflow_request.stylesheets_changed() {
                self.font_context.invalidate_font_feature_values_map();
                // Load new @font-face rules and remove old ones if necessary.
                // TODO: Can we make the invalidation set tell us whether any @font-face rules changed?
                self.font_context.rebuild_font_face_set(
                    self.webview_id,
                    &self.stylist,
                    guards,
                    self.web_font_finished_loading_callback.clone(),
                    &reflow_request.document_context,
                )
            } else {
                WebFontSetDifference::default()
            };

        StylistStylesheetUpdate {
            invalidation_set,
            changed_web_fonts,
            have_shadow_styles_changed,
        }
    }

    #[servo_tracing::instrument(skip_all)]
    fn restyle_and_build_trees<'dom>(
        &mut self,
        reflow_request: &mut ReflowRequest,
        document: ServoDangerousStyleDocument<'_>,
        root_element: ServoLayoutElement<'dom>,
        image_resolver: &Arc<ImageResolver>,
        mut accessibility_damage: Option<&mut AccessibilityDamageMap<'dom>>,
    ) -> (ReflowPhasesRun, IFrameSizes, WebFontSetDifference) {
        let necessary_phases = ReflowPhases::necessary(&reflow_request.reflow_goal);
        let has_restyle = reflow_request.restyle.is_some();
        let needs_deferred_layout =
            necessary_phases.contains(ReflowPhases::Layout) && self.has_pending_layout_damage.get();

        if !has_restyle && !needs_deferred_layout {
            return Default::default();
        }

        let mut snapshot_map = SnapshotMap::new();
        let snapshot_setter = reflow_request
            .restyle
            .as_mut()
            .map(|restyle| SnapshotSetter::new(restyle, &mut snapshot_map));

        let shared_locks = document.shared_style_locks();
        let guards = StylesheetGuards {
            author: &shared_locks.author.read(),
            ua_or_user: &shared_locks.ua_or_user.read(),
        };

        let rayon_pool = STYLE_THREAD_POOL.lock();
        let rayon_pool = rayon_pool.pool();
        let rayon_pool = rayon_pool.as_ref();

        let dangerous_root_element = unsafe { root_element.dangerous_style_element() };

        let mut device_has_changed = false;
        let mut have_stylesheets_affected = false;
        let mut have_shadow_styles_changed = false;
        let mut has_selectors_affected = false;
        let mut changed_web_fonts = WebFontSetDifference::default();

        if has_restyle {
            let user_agent_stylesheets = get_ua_stylesheets(&shared_locks.ua_or_user);
            device_has_changed = std::mem::replace(&mut self.device_has_changed, false);
            if device_has_changed {
                let sheet_origins_affected_by_device_change = self
                    .stylist
                    .media_features_change_changed_style(&guards, self.device());
                self.stylist
                    .force_stylesheet_origins_dirty(sheet_origins_affected_by_device_change);

                if let Some(mut data) = dangerous_root_element.mutate_data() {
                    data.hint.insert(RestyleHint::recascade_subtree());
                }
            }

            let stylist_update = self.prepare_stylist_for_reflow(
                reflow_request,
                document,
                &guards,
                &user_agent_stylesheets,
            );
            changed_web_fonts = stylist_update.changed_web_fonts;
            have_shadow_styles_changed = stylist_update.have_shadow_styles_changed;
            have_stylesheets_affected = stylist_update
                .invalidation_set
                .process_style(dangerous_root_element, Some(&snapshot_map));
            has_selectors_affected = {
                let restyle = reflow_request
                    .restyle
                    .as_ref()
                    .expect("Should not get here if there is not restyle.");
                let snapshot_setter = snapshot_setter
                    .as_ref()
                    .expect("SnapshotSetter should exist when restyle is Some.");
                let has_affected = has_selector::invalidate_before_restyle(
                    &self.stylist,
                    dangerous_root_element,
                    &snapshot_setter.elements_with_snapshot,
                    &snapshot_map,
                    restyle,
                );
                let host_context_affected = host_context::invalidate_before_restyle(
                    document,
                    &snapshot_setter.elements_with_snapshot,
                    &snapshot_map,
                );
                has_affected || host_context_affected
            };
        }

        if self.previously_highlighted_dom_node.get() != reflow_request.highlighted_dom_node {
            // Need to manually force layout to build a new display list regardless of whether the box tree
            // changed or not.
            self.need_new_display_list.set(true);
            self.needs_whole_display_list.set(true);
        }

        if *self.top_layer.borrow() != reflow_request.new_top_layer {
            self.need_new_stacking_context_tree.set(true);
            self.need_new_display_list.set(true);
            self.needs_whole_display_list.set(true);
            self.top_layer
                .borrow_mut()
                .clone_from(&reflow_request.new_top_layer);
        }

        let have_rules_changed = have_stylesheets_affected ||
            device_has_changed ||
            reflow_request.stylesheets_changed() ||
            have_shadow_styles_changed;
        if have_rules_changed {
            self.anchor_rules_version
                .set(self.anchor_rules_version.get() + 1);
            if !self.anchored_boxes.borrow().boxes.is_empty() {
                self.has_moved_anchors.set(true);
            }
        }

        let layout_context = LayoutContext {
            anchoring: self.anchor_context(),
            fades: Fades::default(),
            has_containers: AtomicBool::new(false),
            has_skipped_contents: AtomicBool::new(false),
            may_skip_contents: !reflow_request.viewport_details.is_paper &&
                !self.accessibility_active(),
            has_device_changed: device_has_changed || self.pending_device_damage.get(),
            numbering: CurrentNumbering::new(self.numbering.borrow().clone().unwrap_or_default()),
            style_context: self.build_shared_style_context(
                guards,
                &snapshot_map,
                reflow_request.animation_timeline_value,
                &reflow_request.animations,
                match reflow_request.stylesheets_changed() {
                    true => TraversalFlags::ForCSSRuleChanges,
                    false => TraversalFlags::empty(),
                },
            ),
            font_context: self.font_context.clone(),
            iframe_sizes: Mutex::default(),
            allow_parallel_layout: rayon_pool.is_some(),
            rayon_pool,
            image_resolver: image_resolver.clone(),
            painter_id: self.webview_id.into(),
            parallelism_job_count_minimum: pref!(layout_parallelism_job_count_minimum) as usize,
            parallelism_job_size_minimum: pref!(layout_parallelism_job_size_minimum) as usize,
            device_size: reflow_request.viewport_details.device_size.cast_unit(),
        };

        let mut dirty_root = dangerous_root_element.as_node();
        let mut ran_recalc_style = false;
        if let Some(restyle) = reflow_request.restyle.as_ref() {
            let _span = profile_traits::trace_span!("Styling").entered();

            let mut original_dirty_root = unsafe {
                ServoLayoutNode::new(&restyle.dirty_root.unwrap())
                    .as_element()
                    .unwrap()
                    .dangerous_style_element()
            };
            if has_selectors_affected || have_stylesheets_affected || device_has_changed {
                // Those may be anywhere in the document.
                has_selector::mark_way_to(original_dirty_root);
                original_dirty_root = dangerous_root_element;
            }

            let is_style_only =
                !necessary_phases.contains(ReflowPhases::Layout) && !self.has_containers.get();
            let recalc_style_traversal = RecalcStyle::new(&layout_context, is_style_only);
            let token = {
                let shared = DomTraversal::<ServoDangerousStyleElement>::shared_context(
                    &recalc_style_traversal,
                );
                RecalcStyle::pre_traverse(original_dirty_root, shared)
            };

            if token.should_traverse() {
                let traversed_root =
                    driver::traverse_dom(&recalc_style_traversal, token, rayon_pool);
                self.has_styled_once.set(true);
                if layout_context.has_skipped_contents.load(Ordering::Relaxed) {
                    self.has_skipped_contents.set(true);
                }
                if layout_context.has_containers.load(Ordering::Relaxed) {
                    self.has_containers.set(true);
                }

                // Sanderling: if this query only needs computed styles (and no container queries
                // need layout to resolve sizes), defer box and fragment tree construction.
                if !necessary_phases.contains(ReflowPhases::Layout) && !self.has_containers.get() {
                    let had_damage =
                        transfer_dirty_descendants_to_layout(traversed_root, root_element);
                    if layout_context
                        .numbering
                        .has_box_changes
                        .load(Ordering::Relaxed)
                    {
                        self.pending_numbering_box_changes.set(true);
                    }
                    if layout_context.numbering.has_numbers.load(Ordering::Relaxed) {
                        self.pending_numbering_has_numbers.set(true);
                    }
                    if device_has_changed {
                        self.pending_device_damage.set(true);
                    }
                    // Lists may have to be numbered in another way, without any damage.
                    if have_stylesheets_affected &&
                        (self.has_counter_styles.get() || self.stylist.has_counter_styles())
                    {
                        self.pending_stylesheets.set(true);
                        self.has_pending_layout_damage.set(true);
                    }
                    if had_damage || device_has_changed || self.box_tree.borrow().is_none() {
                        self.has_pending_layout_damage.set(true);
                    }
                    // Boxes with anchors have to be placed again, once there is a layout.
                    let have_anchors_moved =
                        layout_context.anchoring.has_moved.load(Ordering::Relaxed);
                    if have_anchors_moved {
                        self.has_moved_anchors.set(true);
                    }
                    if self.has_moved_anchors.get() && (have_anchors_moved || have_rules_changed) {
                        self.has_pending_layout_damage.set(true);
                    }
                    collect_unused_rules(layout_context.style_context.stylist.rule_tree());
                    return (
                        ReflowPhasesRun::DeferredLayout,
                        IFrameSizes::default(),
                        changed_web_fonts,
                    );
                }

                dirty_root = traversed_root.as_node();
                ran_recalc_style = true;
            } else if !needs_deferred_layout &&
                !(self.has_moved_anchors.get() && necessary_phases.contains(ReflowPhases::Layout))
            {
                if device_has_changed && !necessary_phases.contains(ReflowPhases::Layout) {
                    self.pending_device_damage.set(true);
                    self.has_pending_layout_damage.set(true);
                }
                collect_unused_rules(layout_context.style_context.stylist.rule_tree());
                return (
                    ReflowPhasesRun::empty(),
                    IFrameSizes::default(),
                    changed_web_fonts,
                );
            }
        }

        // Sanderling: layout is running now; consume any deferred state from earlier style-only
        // flushes and expand `dirty_root` to `root_element` so both deferred and newly styled
        // subtrees are visited.
        let had_pending = self.has_pending_layout_damage.replace(false);
        let pending_device_damage = self.pending_device_damage.replace(false);
        let pending_numbering_box_changes = self.pending_numbering_box_changes.replace(false);
        let pending_numbering_has_numbers = self.pending_numbering_has_numbers.replace(false);
        let pending_stylesheets = self.pending_stylesheets.replace(false);

        if had_pending && ran_recalc_style && dirty_root != dangerous_root_element.as_node() {
            if let Some(dirty_element) = dirty_root.as_element() {
                has_selector::mark_way_to(dirty_element);
            }
            dirty_root = dangerous_root_element.as_node();
        }

        let has_moved_anchors = self.has_moved_anchors.replace(false) ||
            layout_context.anchoring.has_moved.load(Ordering::Relaxed);
        if has_moved_anchors {
            self.anchored_boxes.borrow().mark_for_layout();
            if let Some(dirty_element) = dirty_root.as_element() {
                has_selector::mark_way_to(dirty_element);
            }
            dirty_root = dangerous_root_element.as_node();
        }

        if ran_recalc_style &&
            layout_context.fades.pass_on(
                self.id,
                &mut self.fading_names.borrow_mut(),
                &self.fading_fragments.borrow(),
                self.stacking_context_tree
                    .borrow()
                    .as_ref()
                    .filter(|_| !self.need_new_stacking_context_tree.get()),
            )
        {
            self.has_new_opacities.set(true);
        }

        let root_node = root_element.as_node();
        let numbering = &layout_context.numbering;
        let has_new_counter_styles = (have_stylesheets_affected || pending_stylesheets) && {
            let has_counter_styles = layout_context.style_context.stylist.has_counter_styles();
            self.has_counter_styles.replace(has_counter_styles) || has_counter_styles
        };
        let has_numbering_box_changes = numbering.has_box_changes.load(Ordering::Relaxed) ||
            pending_numbering_box_changes ||
            has_new_counter_styles;
        let has_numbering_numbers =
            numbering.has_numbers.load(Ordering::Relaxed) || pending_numbering_has_numbers;
        if has_numbering_box_changes &&
            (has_numbering_numbers || self.numbering.borrow().is_some())
        {
            let _span = profile_traits::trace_span!("Numbering").entered();
            let (new_numbering, has_changes) = numbering.update(&layout_context, root_node);
            *self.numbering.borrow_mut() = Some(new_numbering);
            if has_changes {
                // Those may be anywhere in the document.
                if let Some(dirty_element) = dirty_root.as_element() {
                    has_selector::mark_way_to(dirty_element);
                }
                dirty_root = dangerous_root_element.as_node();
            }
        }

        let damage_from_environment = if device_has_changed || pending_device_damage {
            LayoutDamage::Relayout
        } else {
            LayoutDamage::empty()
        };

        self.pick_scroll_anchors();

        let mut box_tree = self.box_tree.borrow_mut();
        let mut layout_roots = Vec::new();
        let damage = {
            let box_tree = &mut *box_tree;
            compute_damage_and_rebuild_box_tree(
                box_tree,
                &layout_context,
                dirty_root.layout_node(),
                root_node,
                damage_from_environment,
                &mut layout_roots,
            )
        };

        if damage.contains(LayoutDamage::RebuildStackingContextTree) {
            self.need_new_stacking_context_tree.set(true);
        }
        let is_out_of_sight = damage == LayoutDamage::Repaint &&
            damage_from_environment.is_empty() &&
            !self.need_new_display_list.get() &&
            !self.need_new_stacking_context_tree.get() &&
            self.stacking_context_tree
                .borrow()
                .as_ref()
                .is_some_and(|tree| layout_context.fades.are_out_of_sight(tree));
        if is_out_of_sight {
            self.has_old_looks_out_of_sight.set(true);
        } else if damage.contains(LayoutDamage::Repaint) {
            self.need_new_display_list.set(true);
            if !damage.contains(LayoutDamage::RebuildStackingContextTree) &&
                let Some(stacking_context_tree) = self.stacking_context_tree.borrow_mut().as_mut()
            {
                // Sanderling: repaint-only `repair_style` can toggle `mix-blend-mode` on an
                // existing stacking context without rebuilding the `StackingContextTree`.
                stacking_context_tree.may_have_repaired_styles = true;
            }
            let only_moves = layout_context.fades.only_moves() &&
                !self.has_old_looks_out_of_sight.get() &&
                damage_from_environment.is_empty() &&
                LayoutDamage::RecalculateOverflow.contains(damage);
            if !only_moves {
                self.needs_whole_display_list.set(true);
            }
        }

        let mut insert_accessibility_damage_if_necessary = |node: ServoLayoutNode<'dom>| {
            if let Some(map) = accessibility_damage.as_mut() {
                map.entry(node.opaque())
                    .or_insert((node, AccessibilityDamage::empty()))
                    .1
                    .insert(AccessibilityDamage::Layout);
            } else if self.accessibility_active() {
                self.accessibility_places_are_old.set(true);
            }
        };
        // For what only becomes visible or invisible, without another place for anything.
        if damage.contains(LayoutDamage::Repaint) &&
            self.accessibility_active() &&
            !layout_context.fades.only_moves()
        {
            self.accessibility_places_are_old.set(true);
        }

        if !damage.contains(LayoutDamage::Relayout) && self.fragment_tree.borrow().is_some() {
            if damage.contains(LayoutDamage::RecalculateOverflow) {
                assert!(self.need_new_display_list.get());
                assert!(self.need_new_stacking_context_tree.get());
                self.fragment_tree
                    .borrow()
                    .as_ref()
                    .expect("Should always have a FragmentTree when layout unnecessary")
                    .clear_scrollable_overflow();
            }

            if !damage.contains(LayoutDamage::DescendantCollectedAsLayoutRoot) {
                collect_unused_rules(layout_context.style_context.stylist.rule_tree());
                return (
                    ReflowPhasesRun::empty(),
                    IFrameSizes::default(),
                    changed_web_fonts,
                );
            }

            debug_assert!(!layout_roots.is_empty());

            for layout_root in &layout_roots {
                insert_accessibility_damage_if_necessary(layout_root.node());
            }

            if layout_roots
                .iter()
                .all(|layout_root| layout_root.try_layout(&layout_context))
            {
                self.bump_layout_generation();
                self.anchored_boxes
                    .borrow_mut()
                    .update(std::mem::take(&mut *layout_context.anchoring.found.lock()));
                return (
                    ReflowPhasesRun::RanLayout,
                    std::mem::take(&mut *layout_context.iframe_sizes.lock()),
                    changed_web_fonts,
                );
            }

            // LayoutRoot layout has failed and now the layout root and descendants may have
            // been only partially laid out. As the next step is to do a full `FragmentTree`
            // layout, we need to ensure that none of the partial layout results corrupt
            // the upcoming full layout.
            layout_context.iframe_sizes.lock().clear();
            for layout_root in layout_roots {
                layout_root.handle_failed_layout_root_layout();
                // Sanderling: also clear layout and inline-content-size caches on all DOM
                // ancestors (in case a prior `TryRebuild` left `parent_box` unwired) so the
                // fallback full layout cannot read stale ancestor caches.
                let mut ancestor = unsafe { layout_root.node().dangerous_flat_tree_parent() };
                while let Some(parent_node) = ancestor {
                    parent_node
                        .with_layout_box_base_including_pseudos(LayoutBoxBase::forget_layout);
                    ancestor = unsafe { parent_node.dangerous_flat_tree_parent() };
                }
            }
        }

        if self.accessibility_active() {
            self.accessibility_places_are_old.set(true);
        }

        let box_tree = &*box_tree;
        let viewport_size = self.stylist.device().au_viewport_size();
        // Sanderling: enter the Rayon pool once around fragment tree layout instead of doing
        // per-subtree pool bounces inside layout phases (box tree damage stays lazy).
        let run_layout = || {
            box_tree
                .as_ref()
                .unwrap()
                .layout(&layout_context, viewport_size)
        };
        let fragment_tree = Rc::new(if let Some(pool) = rayon_pool {
            pool.install(run_layout)
        } else {
            run_layout()
        });

        self.replace_fragment_tree(fragment_tree);
        self.bump_layout_generation();
        self.anchored_boxes
            .borrow_mut()
            .update(std::mem::take(&mut *layout_context.anchoring.found.lock()));

        if self.debug.is_enabled(DiagnosticsLoggingOption::StyleTree) {
            println!(
                "{:?}",
                ShowSubtreeDataAndPrimaryValues(dangerous_root_element.as_node())
            );
        }
        if self.debug.is_enabled(DiagnosticsLoggingOption::RuleTree) {
            layout_context
                .style_context
                .stylist
                .rule_tree()
                .dump_stdout(&layout_context.style_context.guards);
        }

        // GC the rule tree if some heuristics are met.
        collect_unused_rules(layout_context.style_context.stylist.rule_tree());

        let mut iframe_sizes = layout_context.iframe_sizes.lock();
        (
            ReflowPhasesRun::RanLayout,
            std::mem::take(&mut *iframe_sizes),
            changed_web_fonts,
        )
    }

    /// Sanderling: Whether the latest layout has no [`StackingContextTree`] yet.
    fn needs_stacking_context_tree(&self) -> bool {
        self.need_new_stacking_context_tree.get() || self.stacking_context_tree.borrow().is_none()
    }

    /// Sanderling: The [`StackingContextTree`] of the latest layout.
    fn current_stacking_context_tree(&self) -> Ref<'_, Option<StackingContextTree>> {
        if self.needs_stacking_context_tree() {
            self.build_stacking_context_tree(self.viewport_details.get());
        }
        self.stacking_context_tree.borrow()
    }

    /// Sanderling: How the boxes of `node`, or with `inclusive` what is in them, are moved from
    /// where layout has put them.
    ///
    /// Building the [`StackingContextTree`] goes through the whole page, and scripts ask for sizes
    /// and positions often, with changes in between. So this only does it if sticky positioning or
    /// transforms can move `node`, or if a new layout limits how far something is scrolled.
    fn movement_of<'a, 'b>(
        &'a self,
        node: ServoLayoutNode<'_>,
        inclusive: bool,
        tree: &'b mut Option<Ref<'a, StackingContextTree>>,
    ) -> Option<Movement<'b>> {
        if self.needs_stacking_context_tree() && !is_moved_by_scroll_tree(node, true) {
            if !self.has_scrolled() {
                return Some(Movement::Scrolled(LayoutVector2D::zero()));
            }
            let offset = scroll_offset_around(node, inclusive, |node| {
                self.scroll_offset_without_new_tree(node)
            });
            if let Some(offset) = offset {
                return Some(Movement::Scrolled(offset));
            }
        }
        let current = Ref::filter_map(self.current_stacking_context_tree(), Option::as_ref).ok()?;
        Some(Movement::ByTree(tree.insert(current)))
    }

    /// Sanderling: How far an element is scrolled, or the viewport if there is none, when the
    /// [`StackingContextTree`] is from before the latest layout. This is `None` if that layout may
    /// limit the offset, as only a new tree has the right one then.
    fn scroll_offset_without_new_tree(
        &self,
        node: Option<ServoLayoutNode<'_>>,
    ) -> Option<LayoutVector2D> {
        let tree = self.stacking_context_tree.borrow();
        let paint_info = &tree.as_ref()?.paint_info;
        let (offset, content_rect, clip_rect) = if let Some(node) = node {
            let fragments = node.fragments_for_pseudo(None);
            let [fragment] = &fragments[..] else {
                return fragments.is_empty().then(LayoutVector2D::zero);
            };
            let Some(fragment) = fragment.retrieve_box_fragment() else {
                return Some(LayoutVector2D::zero());
            };
            let with_style = fragment.with_style();
            if !with_style
                .style()
                .establishes_scroll_container(fragment.base.flags)
            {
                return Some(LayoutVector2D::zero());
            }
            let id = ExternalScrollId(
                fragment.base.tag?.to_display_list_fragment_id(),
                paint_info.pipeline_id,
            );
            let offset = paint_info.scroll_tree.scroll_offset(id).unwrap_or_default();
            if offset == LayoutVector2D::zero() {
                return Some(offset);
            }
            if self.scroll_anchors.borrow().movement_in(id, &fragment) != 0. {
                return None;
            }
            let in_page = |rect| fragment.offset_by_cumulative_content_offset(rect, self.into());
            (
                offset,
                in_page(&with_style.scrollable_overflow()).to_webrender(),
                in_page(&fragment.padding_rect()).to_webrender(),
            )
        } else {
            let id = PipelineId::from(paint_info.pipeline_id).root_scroll_id();
            let offset = paint_info.scroll_tree.scroll_offset(id).unwrap_or_default();
            if offset == LayoutVector2D::zero() {
                return Some(offset);
            }
            let fragment_tree = self.fragment_tree.borrow();
            let fragment_tree = fragment_tree.as_ref()?;
            let anchors = self.scroll_anchors.borrow();
            if anchors.movement_in_viewport(id, fragment_tree) != 0. {
                return None;
            }
            let sensitivity = &fragment_tree.viewport_scroll_sensitivity;
            if !sensitivity.x.contains(ScrollType::Script) ||
                !sensitivity.y.contains(ScrollType::Script)
            {
                return None;
            }
            (
                offset,
                fragment_tree
                    .scrollable_overflow()
                    .union(&fragment_tree.initial_containing_block)
                    .to_webrender(),
                LayoutRect::from_size(self.viewport_details.get().layout_size()),
            )
        };
        let (min, max) = ScrollableNodeInfo::scroll_range_of(&content_rect, &clip_rect);
        let is_within = (min.x..=max.x).contains(&offset.x) && (min.y..=max.y).contains(&offset.y);
        is_within.then_some(offset)
    }

    /// Sanderling: Whether the viewport or anything in it is scrolled.
    fn has_scrolled(&self) -> bool {
        if let Some(has_scrolled) = self.has_scrolled.get() {
            return has_scrolled;
        }
        let has_scrolled = self
            .stacking_context_tree
            .borrow()
            .as_ref()
            .is_some_and(|tree| {
                tree.paint_info
                    .scroll_tree
                    .scroll_offsets()
                    .values()
                    .any(|offset| *offset != LayoutVector2D::zero())
            });
        self.has_scrolled.set(Some(has_scrolled));
        has_scrolled
    }

    /// Sanderling: Call this before a layout. If there was another one since the last
    /// [`StackingContextTree`], the anchors from before that are still the right ones.
    fn pick_scroll_anchors(&self) {
        if self.needs_stacking_context_tree() || !self.has_scrolled() {
            return;
        }
        let fragment_tree = self.fragment_tree.borrow();
        let stacking_context_tree = self.stacking_context_tree.borrow();
        let (Some(fragment_tree), Some(stacking_context_tree)) =
            (fragment_tree.as_ref(), stacking_context_tree.as_ref())
        else {
            return;
        };
        let offsets = stacking_context_tree
            .paint_info
            .scroll_tree
            .scroll_offsets()
            .into_iter()
            .filter(|(_, offset)| offset.y != 0.)
            .map(|(id, offset)| (id, offset.y))
            .collect();
        self.scroll_anchors.borrow_mut().pick(
            fragment_tree,
            self.layout_generation.get(),
            self.id.root_scroll_id(),
            &self.scrollers.borrow(),
            offsets,
        );
    }

    /// Sanderling: What a script has to hear of. Only what is in the latest layout, as the others
    /// may not exist any more.
    fn take_adjusted_scrolls(&self) -> Vec<ExternalScrollId> {
        if self.needs_stacking_context_tree() {
            return Vec::new();
        }
        let scrollers = self.scrollers.borrow();
        let mut adjusted = self.adjusted_scrolls.take();
        adjusted.retain(|id| {
            *id == self.id.root_scroll_id() || scrollers.iter().any(|(scroller, _)| scroller == id)
        });
        adjusted
    }

    /// Sanderling: Looks for boxes that snap, among the few that scroll.
    fn find_snap_containers(&self, fragment_tree: &FragmentTree) {
        let mut containers = Vec::new();
        let mut note = |id: ExternalScrollId, style: &ComputedValues| {
            let snap = style.get_box().scroll_snap_type;
            if snap.strictness != ScrollSnapStrictness::None {
                containers.push((id, snap));
            }
        };
        if let Some(root) = fragment_tree.root_box_fragment() {
            note(self.id.root_scroll_id(), &root.style());
        }
        for (id, fragment) in self.scrollers.borrow().iter() {
            if let Some(fragment) = fragment.upgrade() {
                note(*id, &fragment.style());
            }
        }
        let mut known = self.snap_containers.borrow_mut();
        if containers.is_empty() && known.is_empty() {
            return;
        }
        let mut new = self.new_snap_containers.borrow_mut();
        new.retain(|id| containers.iter().any(|(container, _)| container == id));
        for container in &containers {
            if !known.contains(container) && !new.contains(&container.0) {
                new.push(container.0);
            }
        }
        *known = containers;
    }

    /// Sanderling: Like [`Self::take_adjusted_scrolls`].
    fn take_new_snap_containers(&self) -> Vec<ExternalScrollId> {
        match self.needs_stacking_context_tree() {
            true => Vec::new(),
            false => self.new_snap_containers.take(),
        }
    }

    /// Sanderling: Replace the [`FragmentTree`] and free the old one on another thread.
    ///
    /// The [`StackingContextTree`] keeps the fragments that it was made from until there is a
    /// new one. This holds on to them for as long, so that they are not freed together with the
    /// [`StackingContextTree`], which can only be freed on this thread.
    fn replace_fragment_tree(&self, fragment_tree: Rc<FragmentTree>) {
        let old_tree = self.fragment_tree.borrow_mut().replace(fragment_tree);
        let Some(old_tree) = old_tree.and_then(Rc::into_inner) else {
            return;
        };
        let mut old_fragments = self.old_fragments.borrow_mut();
        if self.stacking_context_tree.borrow().is_some() && old_fragments.is_empty() {
            *old_fragments = old_tree.root_fragments;
        } else {
            dispose(old_tree.root_fragments, usize::MAX);
        }
    }

    fn build_stacking_context_tree_for_reflow(&self, reflow_request: &ReflowRequest) -> bool {
        if !ReflowPhases::necessary(&reflow_request.reflow_goal)
            .contains(ReflowPhases::StackingContextTreeConstruction)
        {
            return false;
        }
        if !self.need_new_stacking_context_tree.get() {
            return false;
        }

        self.build_stacking_context_tree(reflow_request.viewport_details)
    }

    #[servo_tracing::instrument(name = "Stacking Context Tree Construction", skip_all)]
    fn build_stacking_context_tree(&self, viewport_details: ViewportDetails) -> bool {
        let Some(fragment_tree) = &*self.fragment_tree.borrow() else {
            return false;
        };

        let mut stacking_context_tree = self.stacking_context_tree.borrow_mut();
        let (old_scroll_offsets, prev_scroll_nodes_cap, prev_clips_cap) =
            match stacking_context_tree.as_ref() {
                Some(tree) => (
                    Some(tree.paint_info.scroll_tree.scroll_positions()),
                    tree.paint_info.scroll_tree.nodes.len(),
                    tree.clip_store.clips.len(),
                ),
                None => (None, 0, 0),
            };

        // Build the StackingContextTree. This turns the `FragmentTree` into a
        // tree of fragments in CSS painting order and also creates all
        // applicable spatial and clip nodes.
        let mut new_stacking_context_tree = StackingContextTree::new(
            fragment_tree,
            viewport_details,
            self.id.into(),
            TopLayerContents::new(&self.top_layer.borrow()),
            !self.have_ever_generated_display_list.get(),
            self.clip_paths.borrow().clone(),
            self.svg_filters.borrow().clone(),
            self.layout_generation.get(),
            self.transition_captures.borrow().clone(),
            prev_scroll_nodes_cap,
            prev_clips_cap,
            &self.debug,
        );
        *self.wanted_clip_paths.borrow_mut() =
            std::mem::take(&mut new_stacking_context_tree.clip_store.wanted_clip_paths);
        *self.wanted_filters.borrow_mut() =
            std::mem::take(&mut new_stacking_context_tree.wanted_filters);

        // When a new StackingContextTree is built, it contains a freshly built
        // ScrollTree. We want to preserve any existing scroll offsets in that tree,
        // adjusted by any new scroll constraints.
        *self.scrollers.borrow_mut() = std::mem::take(&mut new_stacking_context_tree.scrollers);
        *self.skipped.borrow_mut() = std::mem::take(&mut new_stacking_context_tree.skipped);
        *self.remembered.borrow_mut() = std::mem::take(&mut new_stacking_context_tree.remembered);
        self.find_snap_containers(fragment_tree);
        if let Some(old_scroll_offsets) = old_scroll_offsets {
            let adjustments = self.scroll_anchors.borrow().adjustments(
                fragment_tree,
                self.id.root_scroll_id(),
                &self.scrollers.borrow(),
            );
            if !adjustments.is_empty() {
                self.needs_whole_display_list.set(true);
                let mut adjusted = self.adjusted_scrolls.borrow_mut();
                for (id, _) in &adjustments {
                    if !adjusted.contains(id) {
                        adjusted.push(*id);
                    }
                }
            }
            new_stacking_context_tree
                .paint_info
                .scroll_tree
                .set_adjustments(&old_scroll_offsets, &adjustments);
            let new_scroll_tree = &mut new_stacking_context_tree.paint_info.scroll_tree;
            new_scroll_tree.set_all_scroll_offsets(&old_scroll_offsets);

            // Sanderling: what had to scroll back because its content is smaller now has scrolled,
            // too. Mostly nothing is scrolled, or the page alone.
            for (id, old_position) in &old_scroll_offsets {
                if old_position.offset == LayoutVector2D::zero() {
                    continue;
                }
                let new_offset = new_scroll_tree.scroll_offset(*id);
                let mut adjusted = self.adjusted_scrolls.borrow_mut();
                if new_offset.is_some_and(|new_offset| new_offset != old_position.offset) &&
                    !adjusted.contains(id)
                {
                    adjusted.push(*id);
                }
            }

            if self.anchored_boxes.borrow().depend_on_scrolling() {
                let new_scroll_offsets = new_stacking_context_tree
                    .paint_info
                    .scroll_tree
                    .scroll_offsets();
                let has_changes = old_scroll_offsets.iter().any(|(id, offset)| {
                    new_scroll_offsets
                        .get(id)
                        .is_some_and(|new_offset| *new_offset != offset.offset)
                });
                if has_changes {
                    self.has_moved_anchors.set(true);
                }
            }
        }

        self.scroll_anchors.borrow_mut().clear();
        self.has_scrolled.set(None);

        if self.debug.is_enabled(DiagnosticsLoggingOption::ScrollTree) {
            new_stacking_context_tree
                .paint_info
                .scroll_tree
                .debug_print();
        }

        // Sanderling: if things have only moved, the tree that belongs to the display list stays.
        if !self.needs_whole_display_list.get() {
            let moves = stacking_context_tree
                .as_ref()
                .and_then(|old_tree| moves::find(old_tree, &new_stacking_context_tree));
            match (moves, stacking_context_tree.as_mut()) {
                (Some(moves), Some(tree)) if self.moving_nodes.borrow_mut().allow(&moves) => {
                    tree.paint_info.scroll_tree.set_transforms(&moves);
                    self.new_moves.borrow_mut().extend(moves);
                    self.need_new_stacking_context_tree.set(false);
                    return true;
                },
                _ => self.needs_whole_display_list.set(true),
            }
        }

        *stacking_context_tree = Some(new_stacking_context_tree);
        dispose(
            std::mem::take(&mut *self.old_fragments.borrow_mut()),
            usize::MAX,
        );

        // The stacking context tree is up-to-date again.
        self.need_new_stacking_context_tree.set(false);
        assert!(self.need_new_display_list.get());

        true
    }

    /// Build the display list for the current layout and send it to the renderer. If no display
    /// list is built, returns false.
    #[servo_tracing::instrument(name = "Display List Construction", skip_all)]
    fn build_display_list(
        &self,
        reflow_request: &ReflowRequest,
        document: ServoDangerousStyleDocument<'_>,
        root_element: ServoLayoutElement<'_>,
        image_resolver: &Arc<ImageResolver>,
        reflow_statistics: &mut ReflowStatistics,
    ) -> bool {
        if !ReflowPhases::necessary(&reflow_request.reflow_goal)
            .contains(ReflowPhases::DisplayListConstruction)
        {
            return false;
        }
        let Some(fragment_tree) = &*self.fragment_tree.borrow() else {
            return false;
        };
        let mut stacking_context_tree = self.stacking_context_tree.borrow_mut();
        let Some(stacking_context_tree) = stacking_context_tree.as_mut() else {
            return false;
        };

        // If a non-display-list-generating reflow updated layout in a previous refow, we
        // cannot skip display list generation here the next time a display list is
        // requested.
        if !self.need_new_display_list.get() {
            return false;
        }

        // Sanderling: see `moves`.
        let new_moves = std::mem::take(&mut *self.new_moves.borrow_mut());
        let mut moving_nodes = self.moving_nodes.borrow_mut();
        if !self.needs_whole_display_list.get() {
            let values: Option<Vec<_>> = new_moves
                .into_iter()
                .map(|(node, transform)| {
                    Some((moving_nodes.key(self.id, node, &transform)?, transform))
                })
                .collect();
            if values
                .is_some_and(|values| values.is_empty() || transforms::update(self.id, &values))
            {
                self.need_new_display_list.set(false);
                self.has_new_opacities.set(true);
                return false;
            }
        }
        moving_nodes.forget_if_too_many();

        // TODO: Eventually this should be set when `paint_info` is created, but that requires
        // ensuring that the Epoch is passed to any method that can creates `StackingContextTree`.
        stacking_context_tree.paint_info.epoch = reflow_request.epoch;

        let mut paint_timing_handler = self.paint_timing_handler.borrow_mut();
        // This ensures that we only create the PaintTimingHandler once per layout thread.
        let paint_timing_handler = match paint_timing_handler.as_mut() {
            Some(paint_timing_handler) => paint_timing_handler,
            None => {
                *paint_timing_handler = Some(PaintTimingHandler::new(
                    stacking_context_tree
                        .paint_info
                        .viewport_details
                        .layout_size(),
                ));
                paint_timing_handler.as_mut().unwrap()
            },
        };

        let shared_locks = document.shared_style_locks();
        let guards = StylesheetGuards {
            author: &shared_locks.author.read(),
            ua_or_user: &shared_locks.ua_or_user.read(),
        };
        let snapshot_map = SnapshotMap::new();
        let style_context = self.build_shared_style_context(
            guards,
            &snapshot_map,
            reflow_request.animation_timeline_value,
            &reflow_request.animations,
            TraversalFlags::empty(),
        );
        let root_node = root_element.as_node();
        let body = root_node.dom_children().find(|child| {
            child
                .as_html_element()
                .is_some_and(|element| element.is_body_element_of_html_element_root())
        });
        let scroll_bar_styles = ScrollBarStyles {
            root_style: root_element.style(&style_context),
            root_nodes: body
                .into_iter()
                .chain([root_node])
                .map(|node| node.opaque())
                .collect(),
            context: style_context,
        };

        let build_started = Instant::now();
        let mut fading = Vec::new();
        let built_display_list = DisplayListBuilder::build(
            stacking_context_tree,
            fragment_tree,
            image_resolver.clone(),
            self.device().device_pixel_ratio(),
            reflow_request.highlighted_dom_node,
            &self.debug,
            paint_timing_handler,
            reflow_request.paint_timing_eligible,
            reflow_request.halt_lcp,
            reflow_statistics,
            reflow_request.frame_focused,
            self.caret_place.get(),
            self.device().color_scheme() == PrefersColorScheme::Dark,
            self.device().page_color_schemes(),
            &self.fading_names.borrow(),
            &moving_nodes,
            &mut fading,
            &mut self.masks.borrow_mut(),
            &mut self.display_list_builder.borrow_mut(),
            &mut self.painted_parts.borrow_mut(),
            self.is_page_whole.get(),
            &scroll_bar_styles,
            &mut self.display_list_scratch.borrow_mut(),
        );
        image_resolver.forget_old_images(build_started);
        let opacities = fading
            .iter()
            .map(|fragment| (fragment.key, fragment.opacity()))
            .collect();
        opacities::set(self.id, opacities);
        *self.fading_fragments.borrow_mut() = fading;
        transforms::set(
            self.id,
            moving_nodes.values(self.id, &stacking_context_tree.paint_info.scroll_tree),
        );

        stacking_context_tree.paint_info.paint_timing_info = reflow_request.paint_timing_info;
        stacking_context_tree.paint_info.paint_timing_report = paint_timing_handler
            .mark_paint_timing(
                reflow_request.paint_timing_eligible,
                reflow_request.halt_lcp,
            );

        if let Some(lcp_candidate) = paint_timing_handler.largest_contentful_paint_candidate() {
            stacking_context_tree.paint_info.lcp_candidate =
                Some((lcp_candidate.id, lcp_candidate.area));
        } else {
            stacking_context_tree.paint_info.lcp_candidate = None;
        }

        // Paint only needs the IDs in order to attach a paint time to them; the records
        // themselves go to script on the `ReflowResult`.
        let container_timing_records = paint_timing_handler.take_container_timing_records();
        stacking_context_tree.paint_info.has_old_transition_pictures = self
            .transition_captures
            .borrow()
            .as_ref()
            .is_some_and(|captures| captures.shows_pictures || captures.overlay.is_some());
        stacking_context_tree.paint_info.container_timing_candidates = container_timing_records
            .iter()
            .map(|record| record.id)
            .collect();
        *self.pending_container_timing_records.borrow_mut() = container_timing_records;

        self.paint_api.send_display_list(
            self.webview_id,
            &stacking_context_tree.paint_info,
            built_display_list,
        );
        self.masks.borrow_mut().remove_unused();

        let (keys, instance_keys) = self
            .font_context
            .collect_unused_webrender_resources(false /* all */);
        self.paint_api
            .remove_unused_font_resources(self.webview_id.into(), keys, instance_keys);
        self.last_display_list_was_empty.set(false);
        self.have_ever_generated_display_list.set(true);
        self.need_new_display_list.set(false);
        self.needs_whole_display_list.set(false);
        self.has_old_looks_out_of_sight.set(false);
        self.previously_highlighted_dom_node
            .set(reflow_request.highlighted_dom_node);
        true
    }

    fn set_scroll_offset_from_script(
        &self,
        external_scroll_id: ExternalScrollId,
        offset: LayoutVector2D,
    ) -> bool {
        let Some(offset) = self.scroll_in_scroll_tree(external_scroll_id, offset) else {
            return false;
        };
        self.pass_on_scroll_offset(external_scroll_id, offset);
        true
    }

    /// Sets a scroll offset in our own tree. Returns what it is now, if it has changed.
    fn scroll_in_scroll_tree(
        &self,
        external_scroll_id: ExternalScrollId,
        offset: LayoutVector2D,
    ) -> Option<LayoutVector2D> {
        self.has_scrolled.set(None);
        if self.has_old_looks_out_of_sight.get() {
            self.set_needs_new_display_list();
        }
        let offset = self
            .stacking_context_tree
            .borrow_mut()
            .as_mut()?
            .paint_info
            .scroll_tree
            .set_scroll_offset_for_node_with_external_scroll_id(
                external_scroll_id,
                offset,
                ScrollType::Script,
            );
        if offset.is_some() {
            self.note_moved_anchors();
            // The next display list looks for what is near now.
            if !self.skipped.borrow().is_empty() {
                self.set_needs_new_display_list();
            }
        }
        offset
    }

    /// Sanderling: Asks for another layout after something was scrolled, if boxes are anchored to
    /// what is in it.
    fn note_moved_anchors(&self) {
        if self.anchored_boxes.borrow().depend_on_scrolling() {
            self.has_moved_anchors.set(true);
            self.set_needs_new_display_list();
        }
    }

    /// Sanderling: Keeps how far everything was scrolled when [`Self::show_near_contents`] was last
    /// asked.
    fn note_where_skipped_was_looked_for(&self) {
        if !self.skipped.borrow().is_empty() &&
            let Some(tree) = self.stacking_context_tree.borrow().as_ref()
        {
            *self.looked_for_skipped_from.borrow_mut() = tree.paint_info.scroll_tree.scroll_offsets();
        }
    }

    /// Sanderling: Asks for a layout that looks for what is near, once something was scrolled a good
    /// way since the last time. Elements are not looked at here: a script may have removed them.
    fn note_scrolling_to_skipped(&self, offsets: &FxHashMap<ExternalScrollId, LayoutVector2D>) {
        if self.skipped.borrow().is_empty() {
            return;
        }
        let viewport = self.viewport_details.get().size;
        let far = skipping::FAR * viewport.height;
        let before = self.looked_for_skipped_from.borrow();
        let has_come_far = offsets.iter().any(|(id, offset)| {
            let way = *offset - before.get(id).copied().unwrap_or_default();
            way.x.abs() > far || way.y.abs() > far
        });
        if has_come_far {
            self.set_needs_new_display_list();
        }
    }

    /// Sanderling: What was left out and is near now gets its contents with the next layout. Only
    /// for within a reflow, see [`skipping::show_near`].
    fn show_near_contents(&self) -> bool {
        // Without a new tree the list would be an old one.
        if self.skipped.borrow().is_empty() || self.needs_stacking_context_tree() {
            return false;
        }
        let viewport = self.viewport_details.get().size;
        let viewport = Size2D::new(
            Au::from_f32_px(viewport.width),
            Au::from_f32_px(viewport.height),
        );
        let tree = self.stacking_context_tree.borrow();
        let Some(tree) = tree.as_ref() else {
            return false;
        };
        let movement = Movement::ByTree(tree);
        let place_of = |node: ServoLayoutNode<'_>| {
            process_box_area_request(
                self,
                &movement,
                node,
                BoxAreaType::Border,
                BoxAreaInclusion::Transforms,
            )
            .map(|place| place.to_untyped())
        };
        // SAFETY: This is within a reflow, and the tree is the one of the document as it is now.
        unsafe { skipping::show_near(&self.skipped.borrow(), viewport, place_of) }
    }

    /// Sanderling: Whether scrolling is a reason for a layout. As in other browsers, scripts do not
    /// see that before the page is shown again.
    fn has_to_move_anchored_boxes(&self, reflow_request: &ReflowRequest) -> bool {
        self.has_moved_anchors.get() &&
            reflow_request.restyle.is_none() &&
            matches!(reflow_request.reflow_goal, ReflowGoal::UpdateTheRendering)
    }

    /// Sanderling: What the layout of boxes with anchors has to know.
    fn anchor_context(&self) -> AnchorContext {
        let mut scroll_offsets = FxHashMap::default();
        if self.has_scrolled() &&
            let Some(tree) = self.stacking_context_tree.borrow().as_ref()
        {
            scroll_offsets = tree.paint_info.scroll_tree.scroll_offsets();
            scroll_offsets.retain(|_, offset| *offset != LayoutVector2D::zero());
        }
        let anchored_boxes = self.anchored_boxes.borrow();
        AnchorContext {
            pipeline_id: self.id,
            scroll_offsets,
            top_layer: self.top_layer.borrow().clone(),
            rules_version: self.anchor_rules_version.get(),
            shown_times: self.shown_times.get(),
            has_anchored_boxes: !anchored_boxes.boxes.is_empty(),
            around_anchors: anchored_boxes.around_anchors.clone(),
            has_moved: AtomicBool::new(false),
            found: Mutex::default(),
        }
    }

    /// Tells the painter and the accessibility tree how far a script has scrolled something.
    fn pass_on_scroll_offset(&self, external_scroll_id: ExternalScrollId, offset: LayoutVector2D) {
        self.paint_api.scroll_node_by_delta(
            self.webview_id,
            self.id.into(),
            offset,
            external_scroll_id,
        );

        if self.accessibility_active() &&
            let Some(accessibility_tree) = self.accessibility_tree.borrow_mut().as_mut()
        {
            accessibility_tree.add_pending_scroll_update(external_scroll_id, offset);

            // Ensure the scroll updates are applied in the accessibility tree and sent to the
            // embedder, even if there are no other changes which affect the accessibility tree.
            self.set_force_accessibility_update_if_active();
        }
    }

    /// Sanderling: Whether this asks to scroll to something that the painter doesn't have. The
    /// display list then goes out first, already made for the new offset.
    fn has_to_paint_before_scrolling(&self, reflow_request: &ReflowRequest) -> bool {
        let ReflowGoal::UpdateScrollNode(id, offset) = reflow_request.reflow_goal else {
            return false;
        };
        self.stacking_context_tree
            .borrow()
            .as_ref()
            .is_some_and(|tree| {
                !self.painted_parts.borrow().are_enough_for_scroll(
                    &tree.paint_info.scroll_tree,
                    id,
                    offset,
                    self.need_new_display_list.get(),
                )
            })
    }

    /// Sanderling: Asks for a new display list if something is scrolled so far that the current
    /// one soon doesn't have what is shown.
    fn note_scrolling(&self, scroll_tree: &ScrollTree) {
        if !self.painted_parts.borrow().are_enough(scroll_tree) {
            self.is_page_whole.set(
                self.is_page_whole.get() ||
                    self.painted_parts.borrow().lack_some_of_page(scroll_tree),
            );
            self.set_needs_new_display_list();
        }
    }

    /// Returns profiling information which is passed to the time profiler.
    fn profiler_metadata(&self) -> Option<TimerMetadata> {
        Some(TimerMetadata {
            url: self.url.to_string(),
            iframe: if self.is_iframe {
                TimerMetadataFrameType::IFrame
            } else {
                TimerMetadataFrameType::RootWindow
            },
            incremental: if self.have_ever_generated_display_list.get() {
                TimerMetadataReflowType::Incremental
            } else {
                TimerMetadataReflowType::FirstReflow
            },
        })
    }

    /// Clear all cached layout trees and send an empty display list to paint (if necessary).
    fn maybe_clear_layout_trees_and_send_empty_display_list(
        &self,
        reflow_request: &ReflowRequest,
    ) -> Option<ReflowResult> {
        // Clear layout trees.
        self.box_tree.borrow_mut().take();
        self.fragment_tree.borrow_mut().take();
        self.stacking_context_tree.borrow_mut().take();
        self.old_fragments.borrow_mut().clear();
        self.need_new_display_list.set(false);
        self.needs_whole_display_list.set(true);
        self.has_old_looks_out_of_sight.set(false);
        self.new_moves.borrow_mut().clear();
        self.has_styled_once.set(false);
        self.has_pending_layout_damage.set(false);
        self.pending_device_damage.set(false);
        self.pending_numbering_box_changes.set(false);
        self.pending_numbering_has_numbers.set(false);
        self.pending_stylesheets.set(false);

        // If the last display list was also empty a new one is not necessary.
        if self.last_display_list_was_empty.get() {
            return None;
        }

        // Send empty display list.
        let paint_info = PaintDisplayListInfo::new(
            reflow_request.viewport_details,
            LayoutRect::zero(),
            self.id.into(),
            reflow_request.epoch,
            AxesScrollSensitivity {
                x: ScrollType::InputEvents | ScrollType::Script,
                y: ScrollType::InputEvents | ScrollType::Script,
            },
            !self.have_ever_generated_display_list.get(),
        );
        let mut builder = webrender_api::DisplayListBuilder::new(paint_info.pipeline_id);
        builder.begin();
        let (_, empty_display_list) = builder.end();

        self.paint_api
            .send_display_list(self.webview_id, &paint_info, empty_display_list);
        opacities::remove(self.id);
        transforms::remove(self.id);
        self.fading_fragments.borrow_mut().clear();
        *self.painted_parts.borrow_mut() = Default::default();
        self.last_display_list_was_empty.set(true);
        self.have_ever_generated_display_list.set(true);

        Some(ReflowResult {
            reflow_phases_run: ReflowPhasesRun::BuiltDisplayList,
            ..Default::default()
        })
    }

    #[inline]
    pub(crate) fn layout_generation(&self) -> u64 {
        self.layout_generation.get()
    }

    #[inline]
    fn bump_layout_generation(&self) {
        self.layout_generation
            .set(self.layout_generation.get().wrapping_add(1).max(1));
    }
}

fn to_accessibility_damage_map<'dom>(
    damage_from_dom: Option<Vec<(TrustedNodeAddress, AccessibilityDamage)>>,
) -> Option<AccessibilityDamageMap<'dom>> {
    damage_from_dom.map(|vec| {
        vec.into_iter()
            .map(|(address, damage)| {
                let node = unsafe { ServoLayoutNode::new(&address) };
                (node.opaque(), (node, damage))
            })
            .collect()
    })
}

fn get_ua_stylesheets(shared_lock: &SharedRwLock) -> Rc<UserAgentStylesheets> {
    // There is an assumption here that there is only a single ScriptThread per thread, which
    // is currently the case in Servo. If this were to change, these user agent stylesheets
    // would need to be managed by the ScriptThread instance.
    thread_local! {
        static USER_AGENT_STYLESHEETS: OnceCell<Rc<UserAgentStylesheets>> = const { OnceCell::new() };
    }

    fn parse_ua_stylesheet(
        shared_lock: &SharedRwLock,
        filename: &str,
        content: &[u8],
    ) -> DocumentStyleSheet {
        let url = Url::parse(&format!("chrome://resources/{filename}")).unwrap_or_else(|_| {
            panic!("Could not parse user stylesheet URL: {filename}");
        });
        let stylesheet = Stylesheet::from_bytes(
            content,
            url.into(),
            None,
            None,
            Origin::UserAgent,
            ServoArc::new(shared_lock.wrap(MediaList::empty())),
            shared_lock.clone(),
            None,
            None,
            QuirksMode::NoQuirks,
        );
        DocumentStyleSheet(ServoArc::new(stylesheet), None)
    }

    USER_AGENT_STYLESHEETS.with(|user_stylesheets| {
        user_stylesheets
            .get_or_init(|| {
                // FIXME: presentational-hints.css should be at author origin with zero specificity.
                //        (Does it make a difference?)
                let user_agent_stylesheets = vec![
                    parse_ua_stylesheet(shared_lock, "user-agent.css", USER_AGENT_CSS),
                    parse_ua_stylesheet(shared_lock, "servo.css", SERVO_CSS),
                    parse_ua_stylesheet(shared_lock, "mathml.css", MATHML_CSS),
                    parse_ua_stylesheet(
                        shared_lock,
                        "presentational-hints.css",
                        PRESENTATIONAL_HINTS_CSS,
                    ),
                ];

                let html_mode_stylesheet =
                    parse_ua_stylesheet(shared_lock, "html-mode.css", HTML_MODE_CSS);

                let quirks_mode_stylesheet =
                    parse_ua_stylesheet(shared_lock, "quirks-mode.css", QUIRKS_MODE_CSS);

                let iso_8859_8_stylesheet =
                    parse_ua_stylesheet(shared_lock, "iso-8859-8.css", ISO_8859_8_CSS);

                Rc::new(UserAgentStylesheets {
                    user_agent_stylesheets,
                    html_mode_stylesheet,
                    quirks_mode_stylesheet,
                    iso_8859_8_stylesheet,
                })
            })
            .clone()
    })
}

/// This structure holds the user-agent stylesheets.
pub struct UserAgentStylesheets {
    /// The user agent stylesheets.
    pub user_agent_stylesheets: Vec<DocumentStyleSheet>,
    /// The user agent stylesheet for HTML documents.
    pub html_mode_stylesheet: DocumentStyleSheet,
    /// The quirks mode stylesheet.
    pub quirks_mode_stylesheet: DocumentStyleSheet,
    /// The user agent stylesheet for documents that use the ISO-8859-8 encoding.
    pub iso_8859_8_stylesheet: DocumentStyleSheet,
}

struct RegisteredPainterImpl {
    painter: Box<dyn Painter>,
    name: Atom,
    // FIXME: Should be a PrecomputedHashMap.
    properties: style::FxHashMap<Atom, PropertyId>,
}

impl SpeculativePainter for RegisteredPainterImpl {
    fn speculatively_draw_a_paint_image(
        &self,
        properties: Vec<(Atom, String)>,
        arguments: Vec<String>,
    ) {
        self.painter
            .speculatively_draw_a_paint_image(properties, arguments);
    }
}

impl RegisteredSpeculativePainter for RegisteredPainterImpl {
    fn properties(&self) -> &style::FxHashMap<Atom, PropertyId> {
        &self.properties
    }

    fn name(&self) -> Atom {
        self.name.clone()
    }
}

impl Painter for RegisteredPainterImpl {
    fn draw_a_paint_image(
        &self,
        size: Size2D<f32, CSSPixel>,
        device_pixel_ratio: Scale<f32, CSSPixel, DevicePixel>,
        properties: Vec<(Atom, String)>,
        arguments: Vec<String>,
    ) -> Result<DrawAPaintImageResult, PaintWorkletError> {
        self.painter
            .draw_a_paint_image(size, device_pixel_ratio, properties, arguments)
    }
}

struct RegisteredPaintersImpl(HashMap<Atom, RegisteredPainterImpl>);

impl RegisteredSpeculativePainters for RegisteredPaintersImpl {
    fn get(&self, name: &Atom) -> Option<&dyn RegisteredSpeculativePainter> {
        self.0
            .get(name)
            .map(|painter| painter as &dyn RegisteredSpeculativePainter)
    }
}

struct LayoutFontMetricsProvider(Arc<FontContext>);

impl FontMetricsProvider for LayoutFontMetricsProvider {
    fn query_font_metrics(
        &self,
        vertical: bool,
        font: &Font,
        base_size: CSSPixelLength,
        flags: QueryFontMetricsFlags,
    ) -> FontMetrics {
        let font_context = &self.0;
        let font_group = self
            .0
            .font_group_with_size(ServoArc::new(font.clone()), base_size.into());

        let Some(first_font) = font_group.first(font_context) else {
            return Default::default();
        };
        let first_font_metrics = first_font.metrics().clone();

        // Only use the x-height of this font if it is non-zero. Some fonts return
        // inaccurate metrics, which shouldn't be used.
        let x_height = Some(first_font_metrics.x_height)
            .filter(|x_height| !x_height.is_zero())
            .map(CSSPixelLength::from);

        let zero_advance_measure = first_font_metrics
            .zero_horizontal_advance
            .or_else(|| {
                font_group
                    .find_by_codepoint(font_context, '0', None, Language::UNKNOWN)?
                    .metrics()
                    .zero_horizontal_advance
            })
            .map(|width| match vertical {
                true => height_of_upright_letter(first_font.clone(), '0'),
                false => width,
            })
            .map(CSSPixelLength::from);

        let ic_width = first_font_metrics
            .ic_horizontal_advance
            .or_else(|| {
                font_group
                    .find_by_codepoint(font_context, '\u{6C34}', None, Language::UNKNOWN)?
                    .metrics()
                    .ic_horizontal_advance
            })
            .map(|width| match vertical {
                true => height_of_upright_letter(first_font.clone(), '\u{6C34}'),
                false => width,
            })
            .map(CSSPixelLength::from);

        // Sanderling: only formulas need these.
        let (script_percent_scale_down, script_script_percent_scale_down) =
            if flags.contains(QueryFontMetricsFlags::NEEDS_MATH_SCALES) {
                first_font.math_script_scales()
            } else {
                (None, None)
            };

        FontMetrics {
            x_height,
            zero_advance_measure,
            cap_height: first_font.cap_height().map(CSSPixelLength::from),
            ic_width,
            ascent: first_font_metrics.ascent.into(),
            script_percent_scale_down,
            script_script_percent_scale_down,
        }
    }

    fn base_size_for_generic(&self, generic: GenericFontFamily) -> Length {
        Length::new(match generic {
            GenericFontFamily::Monospace => pref!(fonts_default_monospace_size),
            _ => pref!(fonts_default_size),
        } as f32)
        .max(Length::new(0.0))
    }
}

impl Debug for LayoutFontMetricsProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("LayoutFontMetricsProvider").finish()
    }
}

struct SnapshotSetter<'dom> {
    elements_with_snapshot: Vec<ServoLayoutElement<'dom>>,
}

impl SnapshotSetter<'_> {
    fn new(restyle: &mut ReflowRequestRestyle, snapshot_map: &mut SnapshotMap) -> Self {
        debug!("Draining restyles: {}", restyle.pending_restyles.len());
        let restyles = std::mem::take(&mut restyle.pending_restyles);

        let elements_with_snapshot: Vec<_> = restyles
            .iter()
            .filter(|r| r.1.snapshot.is_some())
            .map(|r| unsafe { ServoLayoutNode::new(&r.0).as_element().unwrap() })
            .collect();

        for (element, restyle) in restyles {
            let element = unsafe { ServoLayoutNode::new(&element).as_element().unwrap() };

            // If we haven't styled this node yet, we don't need to track a
            // restyle.
            let Some(mut style_data) = element
                .style_data()
                .map(|data| data.element_data.borrow_mut())
            else {
                match restyle.snapshot {
                    // Sanderling: a `:has()` may look into parts that are not shown.
                    Some(snapshot) if has_selector::may_be_searched(element) => {
                        element.set_has_snapshot();
                        snapshot_map.insert(element.as_node().opaque(), snapshot);
                    },
                    _ => element.unset_snapshot_flags(),
                }
                continue;
            };

            debug!("Noting restyle for {:?}: {:?}", element, style_data);
            if let Some(s) = restyle.snapshot {
                element.set_has_snapshot();
                snapshot_map.insert(element.as_node().opaque(), s);
            }

            // Stash the data on the element for processing by the style system.
            // Sanderling: OR damage instead of overwriting so a later PendingRestyle does not
            // discard deferred layout damage left by an earlier style-only flush.
            style_data.hint.insert(restyle.hint);
            style_data.damage |= restyle.damage;
        }
        Self {
            elements_with_snapshot,
        }
    }
}

impl Drop for SnapshotSetter<'_> {
    fn drop(&mut self) {
        for element in &self.elements_with_snapshot {
            element.unset_snapshot_flags();
        }
    }
}

/// Sanderling: transfer Stylo's `dirty_descendants` flags from a style-only flush into
/// `StyleData::has_dirty_layout_descendants` so that:
/// 1. Every `HAS_DIRTY_DESCENDANTS` flag is cleared (preserving `Document::set_dirty_root`
///    invariants for subsequent DOM mutations).
/// 2. Any element with non-empty `element_data.damage` remains reachable from `root_element`
///    via `has_dirty_layout_descendants` when box/fragment tree layout eventually runs.
///
/// Walks only elements that have `has_dirty_descendants()` set (`O(dirty)`).
/// Returns `true` if any element in the visited subtree had non-empty `element_data.damage`.
fn transfer_dirty_descendants_to_layout<'dom>(
    dirty_root: ServoDangerousStyleElement<'dom>,
    root_element: ServoLayoutElement<'dom>,
) -> bool {
    fn visit<'dom>(element: ServoDangerousStyleElement<'dom>) -> bool {
        let had_dirty_descendants = element.has_dirty_descendants();
        unsafe { element.unset_dirty_descendants() };

        let layout_element = element.layout_element();
        let Some(style_data) = layout_element.style_data() else {
            return false;
        };

        let mut had_damage = !style_data.element_data.borrow().damage.is_empty();

        if had_dirty_descendants {
            let mut child_had_damage = false;
            for child in element.traversal_children() {
                if let Some(child_element) = child.as_element() {
                    child_had_damage |= visit(child_element);
                }
            }
            if child_had_damage {
                style_data.set_dirty_layout_descendants();
                had_damage = true;
            }
        }

        had_damage
    }

    let had_damage = visit(dirty_root);

    if had_damage {
        let dangerous_root_element = unsafe { root_element.dangerous_style_element() };
        let mut ancestor = dirty_root.traversal_parent();
        while let Some(element) = ancestor {
            if let Some(style_data) = element.layout_element().style_data() {
                style_data.set_dirty_layout_descendants();
            }
            if element == dangerous_root_element {
                break;
            }
            ancestor = element.traversal_parent();
        }
    }

    had_damage
}

bitflags! {
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct ReflowPhases: u8 {
        /// Sanderling: box tree and fragment tree layout. `ReflowPhases::empty()` means
        /// style-only (restyle without rebuilding boxes or fragments).
        const Layout = 1 << 0;
        const StackingContextTreeConstruction = 1 << 1;
        const DisplayListConstruction = 1 << 2;
    }
}

impl ReflowPhases {
    /// Return the necessary phases of layout for the given [`ReflowGoal`].
    /// Sanderling: [`ReflowPhases::empty()`] implies style-only (no box/fragment tree layout).
    fn necessary(reflow_goal: &ReflowGoal) -> Self {
        match reflow_goal {
            ReflowGoal::LayoutQuery(query) => match query {
                // Sanderling: pure style queries do not inspect boxes or fragments.
                QueryMsg::StyleQuery |
                QueryMsg::ResolvedFontStyleQuery |
                QueryMsg::ResolvedStyleQuery(PropertyId::Custom(_)) => Self::empty(),
                // Resolving insets requires the stacking context tree; other layout-dependent
                // longhands require box/fragment layout; shorthands and remaining longhands
                // only need computed styles. Kept in sync with `process_resolved_style_request()`.
                QueryMsg::ResolvedStyleQuery(PropertyId::NonCustom(id)) => {
                    match id.longhand_or_shorthand() {
                        Err(_) => Self::empty(),
                        Ok(longhand) => match longhand {
                            LonghandId::Top |
                            LonghandId::Right |
                            LonghandId::Bottom |
                            LonghandId::Left |
                            LonghandId::InsetBlockStart |
                            LonghandId::InsetBlockEnd |
                            LonghandId::InsetInlineStart |
                            LonghandId::InsetInlineEnd => {
                                Self::Layout | Self::StackingContextTreeConstruction
                            },
                            LonghandId::Transform |
                            LonghandId::TransformOrigin |
                            LonghandId::PerspectiveOrigin |
                            LonghandId::GridTemplateRows |
                            LonghandId::GridTemplateColumns |
                            LonghandId::Width |
                            LonghandId::Height |
                            LonghandId::InlineSize |
                            LonghandId::BlockSize |
                            LonghandId::MinWidth |
                            LonghandId::MinHeight |
                            LonghandId::MinInlineSize |
                            LonghandId::MinBlockSize |
                            LonghandId::MarginTop |
                            LonghandId::MarginRight |
                            LonghandId::MarginBottom |
                            LonghandId::MarginLeft |
                            LonghandId::MarginBlockStart |
                            LonghandId::MarginBlockEnd |
                            LonghandId::MarginInlineStart |
                            LonghandId::MarginInlineEnd |
                            LonghandId::PaddingTop |
                            LonghandId::PaddingRight |
                            LonghandId::PaddingBottom |
                            LonghandId::PaddingLeft |
                            LonghandId::PaddingBlockStart |
                            LonghandId::PaddingBlockEnd |
                            LonghandId::PaddingInlineStart |
                            LonghandId::PaddingInlineEnd => Self::Layout,
                            _ => Self::empty(),
                        },
                    }
                },
                QueryMsg::NodesFromPointQuery => {
                    Self::Layout |
                        Self::StackingContextTreeConstruction |
                        Self::DisplayListConstruction
                },
                QueryMsg::AccessKitNodeQuery |
                QueryMsg::ElementsFromPoint |
                QueryMsg::FlushForUpdateTheRenderingQuery |
                QueryMsg::TextIndexOrSegmentQuery => {
                    Self::Layout | Self::StackingContextTreeConstruction
                },
                QueryMsg::BoxArea |
                QueryMsg::BoxAreas |
                QueryMsg::BoxTreeQuery |
                QueryMsg::ScrollingAreaOrOffsetQuery |
                QueryMsg::ClientRectQuery |
                QueryMsg::CurrentCSSZoomQuery |
                QueryMsg::EffectiveOverflow |
                QueryMsg::ElementInnerOuterTextQuery |
                QueryMsg::InnerWindowDimensionsQuery |
                QueryMsg::OffsetParentQuery |
                QueryMsg::PaddingQuery |
                QueryMsg::ScrollParentQuery |
                QueryMsg::TextAreasQuery => Self::Layout,
            },
            ReflowGoal::UpdateScrollNode(..) | ReflowGoal::UpdateTheRendering => {
                Self::Layout |
                    Self::StackingContextTreeConstruction |
                    Self::DisplayListConstruction
            },
        }
    }
}

/// Summarizes changes after flushing stylesheets on the `Stylist`.
struct StylistStylesheetUpdate {
    /// Sanderling: Whether a shadow tree has other style sheets now.
    have_shadow_styles_changed: bool,
    /// Information about what kind of selectors changed.
    invalidation_set: StylesheetInvalidationSet,
    /// A list of changes to the set of web fonts.
    changed_web_fonts: WebFontSetDifference,
}
