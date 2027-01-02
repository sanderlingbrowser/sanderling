/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! This module contains traits in script used generically in the rest of Servo.
//! The traits are here instead of in script so that these modules won't have
//! to depend on script.

#![deny(unsafe_code)]

mod accessibility;
mod container_size;
mod container_timing_record;
mod largest_contentful_paint_candidate;
mod layout_damage;
mod layout_dom;
mod layout_element;
mod layout_node;
mod pseudo_element_chain;
mod writing_mode_ext;

use std::any::Any;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

pub use accessibility::{
    ACCESSKIT_ROLE_TO_ARIA_ROLE, ARIA_ROLE_TO_ACCESSKIT_ROLE, AccessibilityDamage,
};
use accesskit::{Action, ActionData, ActionRequest};
use app_units::Au;
use background_hang_monitor_api::BackgroundHangMonitorRegister;
use bitflags::bitflags;
pub use container_size::{ContainerQueryData, ContainerSize};
pub use container_timing_record::ContainerTimingRecord;
use embedder_traits::{Cursor, ScriptToEmbedderChan, Theme, UntrustedNodeAddress, ViewportDetails};
use euclid::{Point2D, Rect};
use fonts::{FontContext, WebFontDocumentContext, WebFontSetDifference};
pub use largest_contentful_paint_candidate::LCPCandidate;
pub use layout_damage::LayoutDamage;
pub use layout_dom::{
    DangerousStyleElementOf, DangerousStyleNodeOf, LayoutDomTypeBundle, LayoutElementOf,
    LayoutNodeOf,
};
pub use layout_element::{DangerousStyleElement, LayoutElement};
pub use layout_node::{DangerousStyleNode, LayoutNode};
use libc::c_void;
use malloc_size_of::{MallocSizeOf as MallocSizeOfTrait, MallocSizeOfOps, malloc_size_of_is_0};
use malloc_size_of_derive::MallocSizeOf;
use net_traits::image_cache::{ImageCache, ImageCacheFactory, PendingImageId};
use net_traits::request::InternalRequest;
use paint_api::CrossProcessPaintApi;
use paint_api::display_list::{PaintTimingInfo, ScrollPosition};
use parking_lot::RwLock;
use pixels::{RasterImage, Repeat};
use profile_traits::mem::Report;
use profile_traits::time;
pub use pseudo_element_chain::PseudoElementChain;
use rustc_hash::{FxHashMap, FxHashSet};
use script_traits::{InitialScriptState, Painter, ScriptThreadMessage};
use serde::{Deserialize, Serialize};
use servo_arc::Arc as ServoArc;
use servo_base::Epoch;
use servo_base::generic_channel::GenericSender;
use servo_base::id::{BrowsingContextId, PipelineId, WebViewId};
use servo_base::text::{RangeAny, Utf32CodeUnits, Utf32CodeUnitsOrNodeOffset};
use servo_url::{ImmutableOrigin, ServoUrl};
use style::Atom;
use style::animation::DocumentAnimationSet;
use style::attr::AttrValue;
use style::context::QuirksMode;
use style::data::ElementDataWrapper;
use style::device::Device;
use style::dom::OpaqueNode;
use style::invalidation::element::restyle_hints::RestyleHint;
use style::invalidation::stylesheets::RuleChangeKind;
use style::logical_geometry::WritingMode;
use style::properties::style_structs::Font;
use style::properties::{ComputedValues, PropertyId};
use style::selector_parser::{PseudoElement, RestyleDamage, Snapshot};
use style::stylesheets::scope_rule::ImplicitScopeRoot;
use style::stylesheets::{CssRule, DocumentStyleSheet, Stylesheet};
use style::stylist::Stylist;
#[cfg(debug_assertions)]
use style::thread_state::{self, ThreadState};
use style::values::computed::{Contain, Overflow};
use style::values::specified::color::ColorSchemeFlags;
use style_traits::CSSPixel;
use uuid::Uuid;
use webrender_api::units::{DeviceIntSize, LayoutPoint, LayoutVector2D};
use webrender_api::{ExternalScrollId, ImageKey};

pub use crate::writing_mode_ext::WritingModeExt;

pub trait GenericLayoutDataTrait: Any + MallocSizeOfTrait + Send + Sync + 'static {
    fn as_any(&self) -> &dyn Any;

    /// Returns whether `new_range` was successfully set on an existing text run
    fn set_text_run_selection(
        &self,
        new_range: Option<RangeAny<Utf32CodeUnits>>,
        new_paints_caret: bool,
    ) -> bool;

    /// Added for Sanderling: says which parts of the text are misspelled, in characters. Returns
    /// false if there is no text run.
    fn set_misspellings(&self, misspellings: Option<Arc<[Range<u32>]>>) -> bool;

    /// Set whether or not this node is selected when it is an element. Returns `true`
    /// if anything changed that requires a new display list.
    fn set_element_selection(&self, selected: bool) -> bool;

    /// Get the text rendered by this node, if it is a `CharacterData` node and produces
    /// a `TextRun` in the box tree.
    fn rendered_text(&self, range: RangeAny<Utf32CodeUnits>) -> Option<String>;
}

pub trait LayoutDataTrait: GenericLayoutDataTrait + Default {}
pub type GenericLayoutData = dyn GenericLayoutDataTrait;

#[derive(Default, MallocSizeOf)]
pub struct StyleData {
    /// Data that the style system associates with a node. When the
    /// style system is being used standalone, this is all that hangs
    /// off the node. This must be first to permit the various
    /// transmutations between ElementData and PersistentLayoutData.
    pub element_data: ElementDataWrapper,

    /// Information needed during parallel traversals.
    pub parallel: DomParallelInfo,

    /// Sanderling: what container queries need.
    pub container_query: ContainerQueryData,

    /// Sanderling: whether a descendant has deferred layout damage from a style-only flush.
    /// Fits in existing struct alignment padding next to `ContainerQueryData`.
    pub has_dirty_layout_descendants: AtomicBool,

    /// Sanderling: for `content-visibility`, see `skipping.rs` in the layout.
    pub skipping: SkippingState,
}

/// Sanderling: whether the contents of an element have styles and boxes. Several threads compute
/// styles, so it can be read and changed from all of them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Skipping {
    /// `content-visibility` is `visible`, or the element has had no style yet.
    No,
    /// `auto`, and it is too far away to be seen.
    UntilNear,
    /// `auto`, and it has been near once.
    NoMore,
    /// `hidden`
    Always,
    /// Like `UntilNear`, but a script has asked about something in there. So there are boxes, which
    /// are not painted and have no influence on the size of the element.
    MeasuredUntilNear,
    /// The same with `hidden`.
    MeasuredAlways,
}

#[derive(Default, MallocSizeOf)]
pub struct SkippingState {
    state: AtomicU8,
    /// The size that the element had when its contents counted, for `contain-intrinsic-size: auto`.
    /// <https://drafts.csswg.org/css-sizing-4/#last-remembered>
    /// The width is in the lower half. The highest bit says that there is a size.
    #[ignore_malloc_size_of = "No memory of its own"]
    remembered: AtomicU64,
    /// What the last `contentvisibilityautostatechange` said: 0 for none, or 1, or 2 for `skipped`.
    told: AtomicU8,
}

impl SkippingState {
    pub fn get(&self) -> Skipping {
        match self.state.load(Ordering::Relaxed) {
            1 => Skipping::UntilNear,
            2 => Skipping::NoMore,
            3 => Skipping::Always,
            4 => Skipping::MeasuredUntilNear,
            5 => Skipping::MeasuredAlways,
            _ => Skipping::No,
        }
    }

    pub fn set(&self, state: Skipping) {
        self.state.store(state as u8, Ordering::Relaxed);
    }

    /// Whether what is in the element is not rendered.
    pub fn skips(&self) -> bool {
        !matches!(self.get(), Skipping::No | Skipping::NoMore)
    }

    /// Whether what is in the element has no styles and no boxes.
    pub fn leaves_out(&self) -> bool {
        matches!(self.get(), Skipping::UntilNear | Skipping::Always)
    }

    /// Whether the element has to come near before its contents are rendered.
    pub fn waits(&self) -> bool {
        matches!(
            self.get(),
            Skipping::UntilNear | Skipping::MeasuredUntilNear
        )
    }

    /// Returns whether an event has to say something new.
    pub fn tell(&self, is_skipped: bool) -> bool {
        let new = is_skipped as u8 + 1;
        self.told.swap(new, Ordering::Relaxed) != new
    }

    /// For when `content-visibility` is not `auto` any more.
    pub fn forget_what_was_told(&self) {
        self.told.store(0, Ordering::Relaxed);
    }

    pub fn remember(&self, width: Au, height: Au) {
        let size = (height.0 as u32 as u64) << 32 | width.0 as u32 as u64 | 1 << 63;
        self.remembered.store(size, Ordering::Relaxed);
    }

    pub fn remembered(&self) -> Option<(Au, Au)> {
        let size = self.remembered.load(Ordering::Relaxed);
        let height = (size >> 32) as u32 & !(1 << 31);
        (size >> 63 == 1).then(|| (Au(size as u32 as i32), Au(height as i32)))
    }
}

impl StyleData {
    /// Sanderling: mark this element as having a descendant with deferred layout damage.
    #[inline]
    pub fn set_dirty_layout_descendants(&self) {
        self.has_dirty_layout_descendants
            .store(true, Ordering::Relaxed);
    }

    /// Sanderling: check and clear whether this element has a descendant with deferred layout
    /// damage.
    #[inline]
    pub fn take_dirty_layout_descendants(&self) -> bool {
        if self.has_dirty_layout_descendants.load(Ordering::Relaxed) {
            self.has_dirty_layout_descendants
                .store(false, Ordering::Relaxed);
            true
        } else {
            false
        }
    }
}

/// Information that we need stored in each DOM node.
#[derive(Default, MallocSizeOf)]
pub struct DomParallelInfo {
    /// The number of children remaining to process during bottom-up traversal.
    pub children_to_process: AtomicIsize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LayoutNodeType {
    Element(LayoutElementType),
    Text,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LayoutElementType {
    Element,
    HTMLBodyElement,
    HTMLButtonElement,
    HTMLBRElement,
    HTMLCanvasElement,
    HTMLHtmlElement,
    HTMLIFrameElement,
    HTMLImageElement,
    HTMLInputElement,
    HTMLMediaElement,
    HTMLMeterElement,
    HTMLObjectElement,
    HTMLOptGroupElement,
    HTMLOptionElement,
    HTMLParagraphElement,
    HTMLPreElement,
    HTMLProgressElement,
    HTMLSelectElement,
    HTMLTableCellElement,
    HTMLTableColElement,
    HTMLTableElement,
    HTMLTableRowElement,
    HTMLTableSectionElement,
    HTMLTextAreaElement,
    SVGImageElement,
    SVGSVGElement,
}

pub struct HTMLCanvasData {
    pub image_key: Option<ImageKey>,
    pub width: u32,
    pub height: u32,
}

pub struct SVGElementData<'dom> {
    /// The SVG's XML source represented as a base64 encoded `data:` url.
    pub source: Option<Result<ServoUrl, ()>>,
    pub view_box_ratio: Option<f32>,
    pub width: Option<&'dom AttrValue>,
    pub height: Option<&'dom AttrValue>,
    pub svg_id: Uuid,
}

/// The address of a node known to be valid. These are sent from script to layout.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct TrustedNodeAddress(pub *const c_void);

#[expect(unsafe_code)]
unsafe impl Send for TrustedNodeAddress {}

/// Whether the pending image needs to be fetched or is waiting on an existing fetch.
#[derive(Debug)]
pub enum PendingImageState {
    Unrequested(ServoUrl),
    PendingResponse,
}

/// The destination in layout where an image is needed.
#[derive(Debug, MallocSizeOf)]
pub enum LayoutImageDestination {
    BoxTreeConstruction,
    DisplayListBuilding,
}

/// The data associated with an image that is not yet present in the image cache.
/// Used by the script thread to hold on to DOM elements that need to be repainted
/// when an image fetch is complete.
#[derive(Debug)]
pub struct PendingImage {
    pub state: PendingImageState,
    pub node: UntrustedNodeAddress,
    pub id: PendingImageId,
    pub origin: ImmutableOrigin,
    pub destination: LayoutImageDestination,
    pub is_internal_request: InternalRequest,
}

/// A data structure to track vector image that are fully loaded (i.e has a parsed SVG
/// tree) but not yet rasterized to the size needed by layout. The rasterization is
/// happening in the image cache.
#[derive(Debug)]
pub struct PendingRasterizationImage {
    pub node: UntrustedNodeAddress,
    pub id: PendingImageId,
    pub size: DeviceIntSize,
}

#[derive(Clone, Copy, Debug, MallocSizeOf)]
pub struct MediaFrame {
    pub image_key: webrender_api::ImageKey,
    pub width: i32,
    pub height: i32,
    /// Sanderling: if this is there, `image_key` has only the brightness.
    pub color: Option<MediaFrameColor>,
}

/// Added for Sanderling: the colours of a video's frame, at half the size. The graphics card turns
/// them into red, green and blue.
#[derive(Clone, Copy, Debug, MallocSizeOf, PartialEq)]
pub struct MediaFrameColor {
    /// The blue and red differences in pairs, or only the blue ones if there is `red_key`.
    pub image_key: webrender_api::ImageKey,
    pub red_key: Option<webrender_api::ImageKey>,
    #[ignore_malloc_size_of = "It has nothing on the heap"]
    pub space: webrender_api::YuvColorSpace,
    #[ignore_malloc_size_of = "It has nothing on the heap"]
    pub range: webrender_api::ColorRange,
}

impl MediaFrame {
    /// Added for Sanderling: all the images that it is made of.
    pub fn image_keys(&self) -> impl Iterator<Item = webrender_api::ImageKey> + use<> {
        let color = self.color;
        [
            Some(self.image_key),
            color.map(|color| color.image_key),
            color.and_then(|color| color.red_key),
        ]
        .into_iter()
        .flatten()
    }
}

impl MediaFrameColor {
    pub fn planes(&self, brightness: webrender_api::ImageKey) -> webrender_api::YuvData {
        match self.red_key {
            Some(red) => webrender_api::YuvData::PlanarYCbCr(brightness, self.image_key, red),
            None => webrender_api::YuvData::NV12(brightness, self.image_key),
        }
    }
}

pub struct MediaMetadata {
    pub width: u32,
    pub height: u32,
}

pub struct HTMLMediaData {
    pub current_frame: Option<MediaFrame>,
    pub metadata: Option<MediaMetadata>,
    pub poster_or_src_url: Option<ServoUrl>,
}

#[derive(Debug)]
pub struct AccessibilityActionRequest {
    pub action: Action,
    pub target: OpaqueNode,
    pub data: Option<ActionData>,
}

pub struct LayoutConfig {
    pub id: PipelineId,
    pub webview_id: WebViewId,
    pub url: ServoUrl,
    pub is_iframe: bool,
    pub script_chan: GenericSender<ScriptThreadMessage>,
    pub image_cache: Arc<dyn ImageCache>,
    pub font_context: Arc<FontContext>,
    pub time_profiler_chan: time::ProfilerChan,
    pub paint_api: CrossProcessPaintApi,
    pub viewport_details: ViewportDetails,
    pub user_stylesheets: Rc<Vec<DocumentStyleSheet>>,
    pub theme: Theme,
    pub embedder_chan: ScriptToEmbedderChan,
    /// Document-scoped key for hashing the inputs of CSS `random()` functions.
    /// This random value is 128 bits, as required for the key of the SipHash-1-3
    /// keyed hash function (see [`style::device::Device::document_random_hasher()`]).
    pub document_random_hasher_key: (u64, u64),
}

bitflags! {
    #[derive(Copy, Clone)]
    pub struct HitTestFlags: u8 {
        /// Whether to populate [`HitTestResult::dom_position_for_selection`]
        const IncludeDomPosition = 0b0000_0001;
        /// Sanderling: whether to find what `pointer-events: none` hides from the mouse too.
        const IgnorePointerEvents = 0b0000_0010;
    }
}

pub trait LayoutFactory: Send + Sync {
    fn create(&self, config: LayoutConfig) -> Box<dyn Layout>;
}

pub trait Layout {
    /// Get a reference to this Layout's Stylo `Device` used to handle media queries and
    /// resolve font metrics.
    fn device(&self) -> &Device;

    /// Set the theme on this [`Layout`]'s [`Device`]. The caller should also trigger a
    /// new layout when this happens, though it can happen later. Returns `true` if the
    /// [`Theme`] actually changed or `false` otherwise.
    fn set_theme(&mut self, theme: Theme) -> bool;

    /// Added for Sanderling: like [`Self::set_theme`], for the color schemes that the page says it
    /// supports.
    fn set_page_color_schemes(&mut self, color_schemes: ColorSchemeFlags) -> bool;

    /// Set the [`ViewportDetails`] on this [`Layout`]'s [`Device`]. The caller should also
    /// trigger a new layout when this happens, though it can happen later. Returns `true`
    /// if the [`ViewportDetails`] actually changed or `false` otherwise.
    fn set_viewport_details(&mut self, viewport_details: ViewportDetails) -> bool;

    /// Add a stylesheet to this Layout's `Stylist`.
    ///
    /// The second stylesheet is the insertion point (if it exists, the sheet needs to be
    /// inserted before it). Sanderling: `scope_root` is the root of `@scope` rules without a
    /// selector, if it isn't the document element.
    fn add_stylesheet(
        &mut self,
        stylesheet: ServoArc<Stylesheet>,
        before_stylesheet: Option<ServoArc<Stylesheet>>,
        scope_root: Option<ImplicitScopeRoot>,
    );

    /// Inform the layout that its ScriptThread is about to exit.
    fn exit_now(&mut self);

    /// Requests that layout measure its memory usage. The resulting reports are sent back
    /// via the supplied channel.
    fn collect_reports(&self, reports: &mut Vec<Report>, ops: &mut MallocSizeOfOps);

    /// Sets quirks mode for the document, causing the quirks mode stylesheet to be used.
    fn set_quirks_mode(&mut self, quirks_mode: QuirksMode);

    /// Removes a stylesheet from the Layout.
    fn remove_stylesheet(&mut self, stylesheet: ServoArc<Stylesheet>);

    /// Sanderling: call this when a rule at the top level of a stylesheet has come or gone.
    fn note_rule_change(
        &mut self,
        stylesheet: ServoArc<Stylesheet>,
        rule: &CssRule,
        kind: RuleChangeKind,
    );

    /// Removes an image from the Layout image resolver cache.
    fn remove_cached_image(&mut self, image_url: &ServoUrl);

    /// Requests a reflow.
    fn reflow(&mut self, reflow_request: ReflowRequest) -> Option<ReflowResult>;

    /// Do not request a reflow, but ensure that any previous reflow completes building a stacking
    /// context tree so that it is ready to query the final size of any elements in script.
    fn ensure_stacking_context_tree(&self, viewport_details: ViewportDetails);

    /// Tells layout that script has added some paint worklet modules.
    fn register_paint_worklet_modules(
        &mut self,
        name: Atom,
        properties: Vec<Atom>,
        painter: Box<dyn Painter>,
    );

    /// Set the scroll states of this layout after a `Paint` scroll.
    fn set_scroll_offsets_from_renderer(
        &mut self,
        scroll_states: &FxHashMap<ExternalScrollId, ScrollPosition>,
    );

    /// Get the scroll offset of the given scroll node with id of [`ExternalScrollId`] or `None` if it does
    /// not exist in the tree.
    /// Sanderling: `node` is what `id` belongs to, or `None` for the viewport.
    fn scroll_offset(
        &self,
        id: ExternalScrollId,
        node: Option<TrustedNodeAddress>,
    ) -> Option<LayoutVector2D>;

    /// Sanderling: gives elements whose contents are skipped boxes for them, with the next layout:
    /// those that `node` is in, and with `inside` also those with `content-visibility: auto` that
    /// are in `node`. Returns whether there are any.
    fn show_skipped_contents(&self, node: TrustedNodeAddress, inside: bool) -> bool;

    /// Sanderling: the elements with `content-visibility: auto` whose contents are skipped since the
    /// last layout for the display, or are not any more. Nothing keeps these elements alive, so this
    /// has to be asked right after each reflow, before any script runs.
    fn take_skipping_changes(&self) -> Vec<(UntrustedNodeAddress, bool)>;

    /// Sanderling: the same around `node`, if the value of a property depends on its box.
    fn show_skipped_contents_for_style(
        &self,
        node: TrustedNodeAddress,
        property: &PropertyId,
    ) -> bool;

    /// Returns true if this layout needs to produce a new display list for rendering updates.
    fn needs_new_display_list(&self) -> bool;

    /// Marks that this layout needs to produce a new display list for rendering updates.
    fn set_needs_new_display_list(&self);

    /// Sanderling: the page has loaded, so what is far from the shown part is painted too.
    fn paint_whole_page(&self);

    /// Sanderling: returns true if a style-only flush deferred box/fragment tree layout.
    fn has_pending_layout_damage(&self) -> bool;

    /// Sanderling: finds the elements whose style may change because of a `:has()` when `node` is
    /// removed, and gives them a restyle hint. It has to be called right before. `changes` are
    /// those in the node and its descendants since the last reflow. Returns whether there are any,
    /// in which case the next restyle has to start from the document element, to which
    /// all elements in between are then marked as having dirty descendants.
    fn invalidate_has_selectors_before_removal(
        &self,
        node: TrustedNodeAddress,
        changes: Vec<(TrustedNodeAddress, PendingRestyle)>,
    ) -> bool;

    /// Returns the [`NodeRenderingType`] for this node and pseudo. This is used to determine
    /// if a node is being rendered, delegating its rendering, or not being rendered at all.
    fn node_rendering_type(
        &self,
        node: TrustedNodeAddress,
        pseudo: Option<PseudoElement>,
    ) -> NodeRenderingType;

    fn query_containing_block(&self, node: TrustedNodeAddress) -> Option<UntrustedNodeAddress>;
    fn query_containing_block_is_descendant(
        &self,
        root: TrustedNodeAddress,
        possible_descendant: TrustedNodeAddress,
    ) -> bool;
    fn query_padding(&self, node: TrustedNodeAddress) -> Option<PhysicalSides<Au>>;
    fn query_box_area(
        &self,
        node: TrustedNodeAddress,
        area: BoxAreaType,
        exclude_transform_and_inline: bool,
    ) -> Option<Rect<Au, CSSPixel>>;
    /// Added for Sanderling: where the border box of a node, or its padding box, is in the page when
    /// nothing is scrolled and without transforms. It is only approximate for what sticks.
    fn query_box_area_at_rest(
        &self,
        node: TrustedNodeAddress,
        area: BoxAreaType,
    ) -> Option<Rect<Au, CSSPixel>>;
    fn query_box_areas(&self, node: TrustedNodeAddress, area: BoxAreaType) -> CSSPixelRectVec;
    fn query_client_rect(&self, node: TrustedNodeAddress) -> Rect<i32, CSSPixel>;
    fn query_current_css_zoom(&self, node: TrustedNodeAddress) -> f32;
    fn query_element_inner_outer_text(&self, node: TrustedNodeAddress) -> String;
    fn query_offset_parent(&self, node: TrustedNodeAddress) -> OffsetParentResponse;
    /// Query the scroll container for the given node. If node is `None`, the scroll container for
    /// the viewport is returned.
    fn query_scroll_container(
        &self,
        node: Option<TrustedNodeAddress>,
        flags: ScrollContainerQueryFlags,
    ) -> Option<ScrollContainerResponse>;
    fn query_resolved_style(
        &self,
        node: TrustedNodeAddress,
        pseudo: Option<PseudoElement>,
        property_id: PropertyId,
        animations: DocumentAnimationSet,
        animation_timeline_value: f64,
    ) -> String;

    fn query_accesskit_node(&self, node: TrustedNodeAddress) -> Option<accesskit::Node>;

    fn query_resolved_font_style(
        &self,
        node: TrustedNodeAddress,
        value: &str,
        animations: DocumentAnimationSet,
        animation_timeline_value: f64,
    ) -> Option<ServoArc<Font>>;
    fn query_scrolling_area(&self, node: Option<TrustedNodeAddress>) -> Rect<i32, CSSPixel>;
    /// Find the closest character offset of the point within descendants of the given
    /// node, if it has text content. This works even if the point is outside of all of
    /// the layout boxes of the node.
    fn query_text_index(
        &self,
        node: TrustedNodeAddress,
        point_in_viewport: Point2D<Au, CSSPixel>,
    ) -> Option<(OpaqueNode, Utf32CodeUnits)>;
    /// Find the text segment of the given [`SegmentGranularity`] at the given `offset` in the
    /// given node. Returns `None` when `node` is not a text node or due to any other failure.
    fn query_text_segment(
        &self,
        node: TrustedNodeAddress,
        offset: Utf32CodeUnitsOrNodeOffset,
        granularity: SegmentGranularity,
    ) -> Option<(
        (OpaqueNode, Utf32CodeUnitsOrNodeOffset),
        (OpaqueNode, Utf32CodeUnitsOrNodeOffset),
    )>;
    /// Sanderling: Find the place for a caret in the given node that is closest to a point, also
    /// if the point is outside of the node. The place is in a text node or, for a line that ends
    /// with a `<br>` and has no text, the `<br>` itself with an offset of 0.
    fn query_caret_place(
        &self,
        node: TrustedNodeAddress,
        point_in_viewport: Point2D<Au, CSSPixel>,
    ) -> Option<(OpaqueNode, Utf32CodeUnits)>;
    /// Sanderling: The areas that a part of a text node takes in the viewport, one for each line
    /// or change of font. An empty range has a single area without a width, where a caret is.
    fn query_text_areas(
        &self,
        node: TrustedNodeAddress,
        range: RangeAny<Utf32CodeUnits>,
    ) -> CSSPixelRectVec;
    /// Sanderling: Where to paint a caret that is not in a text, see [`CaretPlace`].
    fn set_caret_place(&self, place: Option<CaretPlace>);

    /// Sanderling: the ids of the `<clipPath>` elements that boxes of the last layout ask for.
    fn wanted_clip_paths(&self) -> Vec<String>;

    /// Sanderling: what these elements look like. Only to be called if something has changed.
    fn set_clip_paths(&self, clip_paths: ClipPaths);

    /// Sanderling: the ids of the `<filter>` elements that boxes of the last layout ask for.
    fn wanted_filters(&self) -> Vec<String>;

    /// Sanderling: what these elements are. Only to be called if something has changed.
    fn set_filters(&self, filters: SvgFilters);
    fn hit_test(&self, flags: HitTestFlags, point: LayoutPoint) -> HitTestResult;
    fn query_effective_overflow(&self, node: TrustedNodeAddress) -> Option<AxesOverflow>;
    /// Sanderling: the elements with a `view-transition-name`, in the order in which they are painted.
    fn query_transition_candidates(&self) -> Vec<TransitionCandidate>;
    /// Sanderling: the types that `@view-transition` gives, if it says `navigation: auto`. As of the
    /// last time the styles were brought up to date.
    fn query_transition_between_pages(&self) -> Option<Vec<Atom>>;
    /// Sanderling: what to paint into pictures from now on.
    fn set_transition_captures(&self, captures: Option<TransitionCaptures>);
    fn stylist_mut(&mut self) -> &mut Stylist;

    /// Set whether the accessibility tree should be constructed for this Layout.
    /// This should be called by the embedder when accessibility is requested by the user.
    fn set_accessibility_active(&self, enabled: bool, epoch: Epoch);

    /// Returns whether accessibility is active for this Layout.
    fn accessibility_active(&self) -> bool;

    /// Whether the accessibility tree must be updated. This is true when accessibility is
    /// activated, and at least one of the following conditions is met:
    /// - the accessibility tree has not yet been built after activating accessibility;
    /// - set_force_accessibility_update_if_active() has been called since the accessibility tree
    ///   was last updated (for example, if a scroll occurred, or the focused element changed);
    /// - there are pending actions from assistive technology.
    ///
    /// Checked in can_skip_reflow_request_entirely(), as a pending accessibility tree update
    /// should force a reflow, and during reflow to determine whether to update the
    /// accessibility tree.
    fn needs_accessibility_update(&self) -> bool;

    /// If accessibility is active, force an accessibility update on the next reflow.
    /// See [Self::needs_accessibility_update()].
    fn set_force_accessibility_update_if_active(&self);

    /// Handle an accessibility action.
    fn handle_accessibility_action(&self, action_request: ActionRequest);

    fn font_context(&self) -> &Arc<FontContext>;
}

/// The granularity of the text boundaries to find.
#[derive(Clone, Copy, Debug, Deserialize, Eq, MallocSizeOf, PartialEq, Serialize)]
pub enum SegmentGranularity {
    /// A Unicode word boundary.
    Word,
    /// A hard line break. If no hard line break is found, this is the entire
    /// containing inline formatting context's text.
    HardLineBreak,
}

/// This trait is part of `layout_api` because it depends on both `script_traits`
/// and also `LayoutFactory` from this crate. If it was in `script_traits` there would be a
/// circular dependency.
pub trait ScriptThreadFactory {
    /// Create a `ScriptThread`.
    fn create(
        state: InitialScriptState,
        layout_factory: Arc<dyn LayoutFactory>,
        image_cache_factory: Arc<dyn ImageCacheFactory>,
        background_hang_monitor_register: Box<dyn BackgroundHangMonitorRegister>,
    ) -> JoinHandle<()>;
}

/// Type of the area of CSS box for query.
/// See <https://www.w3.org/TR/css-box-3/#box-model>.
#[derive(Copy, Clone)]
pub enum BoxAreaType {
    Content,
    Padding,
    Border,
}

pub type CSSPixelRectVec = Vec<Rect<Au, CSSPixel>>;

/// Sanderling: The place of a caret in editable content where there is no text, such as in an
/// empty paragraph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CaretPlace {
    /// In front of an element, such as a `<br>` or an image.
    Before(OpaqueNode),
    /// Behind an element.
    After(OpaqueNode),
    /// At the start of an element without content.
    Inside(OpaqueNode),
}

impl CaretPlace {
    pub fn node(&self) -> OpaqueNode {
        match self {
            Self::Before(node) | Self::After(node) | Self::Inside(node) => *node,
        }
    }
}

/// Whether or not this node is being rendered or delegates rendering according
/// to the HTML standard.
#[derive(Copy, Clone)]
pub enum NodeRenderingType {
    /// <https://html.spec.whatwg.org/multipage/#being-rendered>
    Rendered,
    /// <https://html.spec.whatwg.org/multipage/#delegating-its-rendering-to-its-children>
    DelegatesRendering,
    /// If neither of the other two cases are true, this is. The node is effectively not
    /// taking part in the final layout of the page.
    NotRendered,
}

pub type PhysicalSides<U> = euclid::SideOffsets2D<U, CSSPixel>;

#[derive(Clone, Default)]
pub struct OffsetParentResponse {
    pub node_address: Option<UntrustedNodeAddress>,
    pub rect: Rect<Au, CSSPixel>,
}

bitflags! {
    #[derive(PartialEq)]
    pub struct ScrollContainerQueryFlags: u8 {
        /// Whether or not this query is for the purposes of a `scrollParent` layout query.
        const ForScrollParent = 1 << 0;
        /// Whether or not to consider the original element's scroll box for the return value.
        const Inclusive = 1 << 1;
    }
}

#[derive(Clone, Copy, Debug, MallocSizeOf)]
pub struct AxesOverflow {
    pub x: Overflow,
    pub y: Overflow,
}

impl Default for AxesOverflow {
    fn default() -> Self {
        Self {
            x: Overflow::Visible,
            y: Overflow::Visible,
        }
    }
}

impl From<&ComputedValues> for AxesOverflow {
    fn from(style: &ComputedValues) -> Self {
        Self {
            x: style.slow_clone_overflow_x(),
            y: style.slow_clone_overflow_y(),
        }
    }
}

impl AxesOverflow {
    pub fn to_scrollable(&self) -> Self {
        Self {
            x: self.x.to_scrollable(),
            y: self.y.to_scrollable(),
        }
    }

    /// Sanderling: with paint containment, nothing shows outside of the box.
    /// <https://drafts.csswg.org/css-contain-2/#containment-paint>
    pub fn with_containment(self, containment: Contain) -> Self {
        if !containment.contains(Contain::PAINT) {
            return self;
        }
        let clipped = |overflow| match overflow {
            Overflow::Visible => Overflow::Clip,
            _ => overflow,
        };
        Self {
            x: clipped(self.x),
            y: clipped(self.y),
        }
    }

    /// Whether or not the `overflow` value establishes a scroll container.
    pub fn establishes_scroll_container(&self) -> bool {
        // Checking one axis suffices, because the computed value ensures that
        // either both axes are scrollable, or none is scrollable.
        self.x.is_scrollable()
    }
}

#[derive(Clone)]
pub enum ScrollContainerResponse {
    Viewport(AxesOverflow, WritingMode),
    Element(UntrustedNodeAddress, AxesOverflow, WritingMode),
}

#[derive(Clone, Debug, PartialEq)]
pub enum QueryMsg {
    BoxArea,
    BoxAreas,
    /// Sanderling: a query that inspects layout boxes or rendered text (needs box tree
    /// construction, unlike `StyleQuery` which only needs computed styles).
    BoxTreeQuery,
    ClientRectQuery,
    CurrentCSSZoomQuery,
    EffectiveOverflow,
    ElementInnerOuterTextQuery,
    ElementsFromPoint,
    InnerWindowDimensionsQuery,
    NodesFromPointQuery,
    OffsetParentQuery,
    ScrollParentQuery,
    ResolvedFontStyleQuery,
    /// A style query, with an optional [`PropertyId`], used to limit the phases
    /// of layout run before the query.
    ResolvedStyleQuery(PropertyId),
    ScrollingAreaOrOffsetQuery,
    StyleQuery,
    TextAreasQuery,
    TextIndexOrSegmentQuery,
    PaddingQuery,
    FlushForUpdateTheRenderingQuery,
    AccessKitNodeQuery,
}

/// The goal of a reflow request.
///
/// Please do not add any other types of reflows. In general, all reflow should
/// go through the *update the rendering* step of the HTML specification. Exceptions
/// should have careful review.
#[derive(Debug, PartialEq)]
pub enum ReflowGoal {
    /// A reflow has been requesting by the *update the rendering* step of the HTML
    /// event loop. This nominally driven by the display's VSync.
    UpdateTheRendering,

    /// Script has done a layout query and this reflow ensurs that layout is up-to-date
    /// with the latest changes to the DOM.
    LayoutQuery(QueryMsg),

    /// Tells layout about a single new scrolling offset from the script. The rest will
    /// remain untouched. Layout will forward whether the element is scrolled through
    /// [ReflowResult].
    UpdateScrollNode(ExternalScrollId, LayoutVector2D),
}

#[derive(Clone, Debug, MallocSizeOf)]
pub struct IFrameSize {
    pub browsing_context_id: BrowsingContextId,
    pub pipeline_id: PipelineId,
    pub viewport_details: ViewportDetails,
}

pub type IFrameSizes = FxHashMap<BrowsingContextId, IFrameSize>;

bitflags! {
    /// Conditions which cause a [`Document`] to need to be restyled during reflow, which
    /// might cause the rest of layout to happen as well.
    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub struct RestyleReason: u16 {
        const StylesheetsChanged = 1 << 0;
        const DOMChanged = 1 << 1;
        const PendingRestyles = 1 << 2;
        const HighlightedDOMNodeChanged = 1 << 3;
        const ThemeChanged = 1 << 4;
        const ViewportChanged = 1 << 5;
        const PaintWorkletLoaded = 1 << 6;
        const TopLayerChanged = 1 << 7;
    }
}

malloc_size_of_is_0!(RestyleReason);

impl RestyleReason {
    pub fn needs_restyle(&self) -> bool {
        !self.is_empty()
    }
}

/// Information derived from a layout pass that needs to be returned to the script thread.
#[derive(Default)]
pub struct ReflowResult {
    /// The phases that were run during this reflow.
    pub reflow_phases_run: ReflowPhasesRun,
    pub reflow_statistics: ReflowStatistics,
    /// The list of images that were encountered that are in progress.
    pub pending_images: Vec<PendingImage>,
    /// The list of vector images that were encountered that still need to be rasterized.
    pub pending_rasterization_images: Vec<PendingRasterizationImage>,
    /// The list of `SVGSVGElement`s encountered in the DOM that need to be serialized.
    /// This is needed to support inline SVGs as the serialization needs to happen on
    /// the script thread.
    pub pending_svg_elements_for_serialization: Vec<UntrustedNodeAddress>,
    /// The list of iframes in this layout and their sizes, used in order
    /// to communicate them with the Constellation and also the `Window`
    /// element of their content pages. Returning None if incremental reflow
    /// finished before reaching this stage of the layout. I.e., no update
    /// required.
    pub iframe_sizes: Option<IFrameSizes>,
    /// Enumerates web fonts that were added or removed as part of restyling.
    pub changed_web_fonts: WebFontSetDifference,
    /// The LCP candidate during this layout pass, if any.
    pub lcp_candidate: Option<LCPCandidate>,
    /// Actions which have been requested by assistive technology, if any.
    pub pending_accessibility_actions: Vec<AccessibilityActionRequest>,
    /// The containers whose painted area grew during this layout pass, if any.
    pub container_timing_records: Vec<ContainerTimingRecord>,
    /// Sanderling: what layout has scrolled to keep what is shown in its place.
    pub adjusted_scrolls: Vec<ExternalScrollId>,
    /// Sanderling: what has got a `scroll-snap-type`, or another one, since the last reflow.
    pub new_snap_containers: Vec<ExternalScrollId>,
}

bitflags! {
    /// The phases of reflow that were run when processing a reflow in layout.
    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub struct ReflowPhasesRun: u8 {
        const RanLayout = 1 << 0;
        /// Sanderling: computed styles were updated, while box/fragment tree layout was deferred.
        const DeferredLayout = 1 << 1;
        const BuiltStackingContextTree = 1 << 2;
        const BuiltDisplayList = 1 << 3;
        const UpdatedScrollNodeOffset = 1 << 4;
        /// Image data for a WebRender image key has been updated, without necessarily
        /// updating style or layout. This is used when updating canvas contents and
        /// progressing to a new animated image frame.
        const UpdatedImageData = 1 << 5;
        const UpdatedAccessibilityTree = 1 << 6;
    }
}

impl ReflowPhasesRun {
    pub fn needs_frame(&self) -> bool {
        self.intersects(
            Self::BuiltDisplayList | Self::UpdatedScrollNodeOffset | Self::UpdatedImageData,
        )
    }
}

#[derive(Debug, Default)]
pub struct ReflowStatistics {
    /// A count of the number of fragments that have been completely rebuilt.
    pub rebuilt_fragment_count: u32,
    /// A count of the number of fragments that are reused, but have had their style change.
    pub restyle_fragment_count: u32,
    /// A count of the number of fragments that are reused, but may have had some descendant
    /// fragment change.
    pub only_descendants_changed_count: u32,
    /// A count of the number of accessibility nodes which were checked for changes based on their
    /// corresponding DOM nodes (whether the check resulted in changes or not).
    pub nodes_updated_from_dom: u32,
    /// A count of the number of accessibility nodes which were checked for changes based on data
    /// already in the accessibility tree (whether the check resulted in changes or not).
    pub nodes_updated_from_tree: u32,
    /// A count of the number of accessibility nodes which had their bounds recomputed from layout
    /// geometry (whether the recomputation resulted in changes or not).
    pub nodes_updated_bounds: u32,
    /// A count of the number of accessibility nodes actually serialized to the TreeUpdate.
    pub nodes_in_tree_update: u32,
}

/// Information needed for a script-initiated reflow that requires a restyle
/// and reconstruction of box and fragment trees.
#[derive(Debug)]
pub struct ReflowRequestRestyle {
    /// Whether or not (and for what reasons) restyle needs to happen.
    pub reason: RestyleReason,
    /// The dirty root from which to restyle.
    pub dirty_root: Option<TrustedNodeAddress>,
    /// Whether the document's stylesheets have changed since the last script reflow.
    pub stylesheets_changed: bool,
    /// Sanderling: whether they changed in a way that this layout was not told about. If not, only
    /// some elements need new styles.
    pub has_unknown_stylesheet_changes: bool,
    /// Restyle snapshot map.
    pub pending_restyles: Vec<(TrustedNodeAddress, PendingRestyle)>,
    /// Sanderling: nodes whose children have changed in a way that may matter for `:has()`.
    pub changed_parents: Vec<TrustedNodeAddress>,
    /// Sanderling: nodes that were moved without losing their style, with `moveBefore()`.
    pub moved_nodes: Vec<TrustedNodeAddress>,
}

/// Information needed for a script-initiated reflow that requires the accessibility tree to be
/// updated.
#[derive(Debug)]
pub struct ReflowRequestAccessibility {
    /// Damage to the accessibility tree from DOM mutations.
    pub damage: Vec<(TrustedNodeAddress, AccessibilityDamage)>,
    /// The document's focused element at the time of the reflow, if any.
    pub focused_element: Option<OpaqueNode>,
    /// Nodes which were removed from the DOM tree since the last reflow, which were rooted in
    /// [`AccessibilityData`]. Only set if [`pref::expensive_accessibility_test_assertions_enabled`]
    /// is set.
    pub rooted_nodes_for_integrity_check: Option<FxHashSet<OpaqueNode>>,
}

/// Sanderling: what a `<clipPath>` leaves of a box.
#[derive(Clone, Debug, PartialEq)]
pub struct DrawnClipPath {
    pub outline: kurbo::BezPath,
    pub is_even_odd: bool,
    /// Whether 1 stands for the width and height of the box, and not for a pixel.
    pub is_relative: bool,
}

/// By the ids of the elements, as they are written in addresses. Those that cannot be used are left out.
pub type ClipPaths = Arc<FxHashMap<String, DrawnClipPath>>;

/// Sanderling: a `<filter>` element.
#[derive(Clone, Debug, PartialEq)]
pub struct WrittenFilter {
    /// The id, as it is in `source`.
    pub id: String,
    /// The element, and what it refers to, as SVG.
    pub source: String,
}

/// By the ids of the elements, as they are written in addresses.
pub type SvgFilters = Arc<FxHashMap<String, WrittenFilter>>;

/// Sanderling: an element that can take part in a view transition, as it is now.
#[derive(Clone, Debug, MallocSizeOf)]
pub struct TransitionCandidate {
    pub node: OpaqueNode,
    pub name: Atom,
    pub classes: Vec<Atom>,
    /// How many shadow trees are around the one that the element is in and has its name from.
    /// Negative for names from shadow trees inside of it.
    pub scope: i8,
    /// Whether this is the root element, which stands for all that is not captured by itself.
    pub is_root: bool,
    /// The size of the border box.
    pub size: euclid::Size2D<f32, CSSPixel>,
    /// From the border box to the window.
    #[ignore_malloc_size_of = "Has nothing on the heap"]
    pub transform: webrender_api::units::LayoutTransform,
    /// What the element paints to, seen from its border box.
    pub area: Rect<f32, CSSPixel>,
    /// The declarations that the group takes from the element.
    pub styles: String,
}

/// Sanderling: a part of the page that is painted into a picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransitionCapture {
    pub key: ImageKey,
    /// As in [`TransitionCandidate::area`].
    pub area: Rect<f32, CSSPixel>,
}

/// Sanderling: all that is painted into pictures for a view transition.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TransitionCaptures {
    pub elements: FxHashMap<OpaqueNode, TransitionCapture>,
    /// The page without the others.
    pub root: Option<TransitionCapture>,
    /// The element of `::view-transition`, once there is one.
    pub overlay: Option<OpaqueNode>,
    /// Whether the pictures take the places of what they show. That is for the frame in which the old
    /// pictures are made. Later the pseudo-elements show them.
    pub shows_pictures: bool,
    /// Whether the page is that of the tab, so that it is white where it paints nothing.
    pub is_page_of_tab: bool,
}

/// Sanderling: what `::view-transition-old()` and `::view-transition-new()` show.
#[derive(Clone, Copy, Debug, MallocSizeOf, PartialEq)]
pub struct TransitionPicture {
    #[ignore_malloc_size_of = "Has nothing on the heap"]
    pub key: ImageKey,
    /// The natural size, which is that of the border box.
    pub size: euclid::Size2D<f32, CSSPixel>,
    /// As in [`TransitionCandidate::area`].
    pub area: Rect<f32, CSSPixel>,
}

/// Information needed for a script-initiated reflow.
#[derive(Debug)]
pub struct ReflowRequest {
    /// The document node.
    pub document: TrustedNodeAddress,
    /// The current layout [`Epoch`] managed by the script thread.
    pub epoch: Epoch,
    /// If a restyle is necessary, all of the information needed to do that restyle.
    pub restyle: Option<ReflowRequestRestyle>,
    /// The current [`ViewportDetails`] to use for this reflow.
    pub viewport_details: ViewportDetails,
    /// The goal of this reflow.
    pub reflow_goal: ReflowGoal,
    /// The current window origin
    pub origin: ImmutableOrigin,
    /// The current animation timeline value.
    pub animation_timeline_value: f64,
    /// The set of animations for this document.
    pub animations: DocumentAnimationSet,
    /// An [`AnimatingImages`] struct used to track images that are animating.
    pub animating_images: Arc<RwLock<AnimatingImages>>,
    /// The node highlighted by the devtools, if any
    pub highlighted_dom_node: Option<OpaqueNode>,
    /// Whether or not this document has system focus and is the focused frame
    /// in the frame tree.
    pub frame_focused: bool,
    /// Whether LCP computation should be halted for this reflow.
    /// From <https://www.w3.org/TR/largest-contentful-paint/#limitations>:
    /// > The LargestContentfulPaint ... algorithm halts ... inputs.
    pub halt_lcp: bool,
    /// Whether the document's browsing context is paint-timing eligible.
    /// <https://www.w3.org/TR/paint-timing/#paint-timing-eligible>
    pub paint_timing_eligible: bool,
    /// The [`PaintTimingInfo`] for this reflow.
    /// <https://www.w3.org/TR/paint-timing/#paint-timing-info>
    pub paint_timing_info: PaintTimingInfo,
    /// The current font context.
    pub document_context: WebFontDocumentContext,
    /// If an accessibility tree update is necessary, all the information needed to do the update.
    pub accessibility: Option<ReflowRequestAccessibility>,
    /// The nodes in the top layer in painting order.
    pub new_top_layer: Vec<OpaqueNode>,
}

impl ReflowRequest {
    pub fn stylesheets_changed(&self) -> bool {
        self.restyle
            .as_ref()
            .is_some_and(|restyle| restyle.stylesheets_changed)
    }
}

/// A pending restyle.
#[derive(Debug, Default, MallocSizeOf)]
pub struct PendingRestyle {
    /// If this element had a state or attribute change since the last restyle, track
    /// the original condition of the element.
    pub snapshot: Option<Snapshot>,

    /// Any explicit restyles hints that have been accumulated for this element.
    pub hint: RestyleHint,

    /// Any explicit restyles damage that have been accumulated for this element.
    pub damage: RestyleDamage,
}

/// The type of fragment that a scroll root is created for.
///
/// This can only ever grow to maximum 4 entries. That's because we cram the value of this enum
/// into the lower 2 bits of the `OpaqueNodeId`, which otherwise contains a 32-bit-aligned
/// or 64-bit-aligned heap address depending on the machine.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, MallocSizeOf, PartialEq, Serialize)]
pub enum FragmentType {
    /// A StackingContext for the fragment body itself.
    FragmentBody,
    /// A StackingContext created to contain ::before pseudo-element content.
    BeforePseudoContent,
    /// A StackingContext created to contain ::after pseudo-element content.
    AfterPseudoContent,
}

impl From<Option<PseudoElement>> for FragmentType {
    fn from(value: Option<PseudoElement>) -> Self {
        match value {
            Some(PseudoElement::After) => FragmentType::AfterPseudoContent,
            Some(PseudoElement::Before) => FragmentType::BeforePseudoContent,
            _ => FragmentType::FragmentBody,
        }
    }
}

pub fn combine_id_with_fragment_type(id: usize, fragment_type: FragmentType) -> u64 {
    debug_assert_eq!(id & (fragment_type as usize), 0);
    (id as u64) | (fragment_type as u64)
}

pub fn node_id_from_scroll_id(id: usize) -> usize {
    id & !3
}

#[derive(Clone, Debug, MallocSizeOf)]
pub struct ImageAnimationState {
    #[conditional_malloc_size_of]
    pub image: Arc<RasterImage>,
    pub active_frame: usize,
    frame_start_time: f64,

    /// The number of loops that have fully completed in this [`ImageAnimationState`].
    /// If this is greater than or equal to the maximum number of loops in the
    /// [`RasterImage`], then the animation has ended. If it is `None`, then the image
    /// will loop infinitely.
    pub completed_loops: Option<u32>,
}

impl ImageAnimationState {
    pub fn new(image: Arc<RasterImage>, last_update_time: f64) -> Self {
        let completd_loops = match &image.loop_count {
            None => unreachable!("Loop count of an animated Image should never be None"),
            Some(repeat) if Repeat::Infinite == *repeat => None,
            _ => Some(0),
        };

        Self {
            image,
            active_frame: 0,
            frame_start_time: last_update_time,
            completed_loops: completd_loops,
        }
    }

    pub fn image_key(&self) -> Option<ImageKey> {
        self.image.id
    }

    pub fn duration_to_next_frame(&self, now: f64) -> Option<Duration> {
        if self.is_finished() {
            return None;
        }
        let frame_delay = self
            .image
            .frames
            .get(self.active_frame)
            .expect("Image frame should always be valid")
            .delay
            .unwrap_or_default();

        let time_since_frame_start = (now - self.frame_start_time).max(0.0) * 1000.0;
        let time_since_frame_start = Duration::from_secs_f64(time_since_frame_start);
        Some(frame_delay - time_since_frame_start.min(frame_delay))
    }

    /// check whether image active frame need to be updated given current time,
    /// return true if there are image that need to be updated.
    /// false otherwise.
    pub fn update_frame_for_animation_timeline_value(&mut self, now: f64) -> bool {
        if self.image.frames.len() <= 1 || self.is_finished() {
            return false;
        }
        let time_interval_since_last_update = now - self.frame_start_time;
        let mut remain_time_interval = time_interval_since_last_update -
            self.image
                .frames
                .get(self.active_frame)
                .unwrap()
                .delay()
                .unwrap()
                .as_secs_f64();
        let mut next_active_frame_id = self.active_frame;

        let frame_count = self.image.frames.len();
        while remain_time_interval > 0.0 {
            next_active_frame_id = (next_active_frame_id + 1) % frame_count;

            // If the next active frame is 0, this means the animation is about to loop.
            if next_active_frame_id == 0 {
                self.advance_completed_loops();

                // If we have just finished the animation, advance to the final frame if
                // necessary and stop walking through frames.
                if self.is_finished() {
                    if self.active_frame == frame_count - 1 {
                        return false;
                    }
                    self.active_frame = frame_count - 1;
                    self.frame_start_time = now;
                    return true;
                }
            }

            remain_time_interval -= self
                .image
                .frames
                .get(next_active_frame_id)
                .unwrap()
                .delay()
                .unwrap()
                .as_secs_f64();
        }
        if self.active_frame == next_active_frame_id {
            return false;
        }
        self.active_frame = next_active_frame_id;
        self.frame_start_time = now;
        true
    }

    /// Whether or not this animation has finished looping and has reached its final frame.
    fn is_finished(&self) -> bool {
        let Some(Repeat::Finite(maximum_loops)) = self.image.loop_count.as_ref() else {
            return false;
        };
        self.completed_loops
            .is_some_and(|completed_loops| completed_loops >= maximum_loops.get())
    }

    /// If this animation has a finite number of loops, advance the count of completed loops.
    fn advance_completed_loops(&mut self) {
        if let Some(completed_loops) = self.completed_loops.as_mut() {
            *completed_loops += 1;
        }
    }
}

/// The result of a hit test query.
#[derive(Debug, Default)]
pub struct HitTestResult {
    pub items: Vec<HitTestResultItem>,
    pub dom_position_for_selection: Option<(OpaqueNode, Utf32CodeUnitsOrNodeOffset)>,
}

/// Describe an item that matched a hit-test query.
#[derive(Debug)]
pub struct HitTestResultItem {
    /// An [`OpaqueNode`] that contains a pointer to the node hit by
    /// this hit test result.
    pub node: OpaqueNode,
    /// The [`Point2D`] of the original query point relative to the
    /// node fragment rectangle.
    pub point_in_target: Point2D<f32, CSSPixel>,
    /// The [`Cursor`] that's defined on the item that is hit by this
    /// hit test result.
    pub cursor: Cursor,
}

#[derive(Debug, Default, MallocSizeOf)]
pub struct AnimatingImages {
    /// A map from the [`OpaqueNode`] to the state of an animating image. This is used
    /// to update frames in script and to track newly animating nodes.
    pub node_to_state_map: FxHashMap<OpaqueNode, ImageAnimationState>,
    /// Whether or not this map has changed during a layout. This is used by script to
    /// trigger future animation updates.
    pub dirty: bool,
}

impl AnimatingImages {
    pub fn maybe_insert_or_update(
        &mut self,
        node: OpaqueNode,
        image: Arc<RasterImage>,
        current_timeline_value: f64,
    ) {
        let entry = self.node_to_state_map.entry(node).or_insert_with(|| {
            self.dirty = true;
            ImageAnimationState::new(image.clone(), current_timeline_value)
        });

        // If the entry exists, but it is for a different image id, replace it as the image
        // has changed during this layout.
        if entry.image.id != image.id {
            self.dirty = true;
            *entry = ImageAnimationState::new(image.clone(), current_timeline_value);
        }
    }

    pub fn remove(&mut self, node: OpaqueNode) {
        if self.node_to_state_map.remove(&node).is_some() {
            self.dirty = true;
        }
    }

    /// Clear the dirty bit on this [`AnimatingImages`] and return the previous value.
    pub fn clear_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    pub fn is_empty(&self) -> bool {
        self.node_to_state_map.is_empty()
    }
}

struct ThreadStateRestorer;

impl ThreadStateRestorer {
    fn new() -> Self {
        #[cfg(debug_assertions)]
        {
            thread_state::exit(ThreadState::SCRIPT);
            thread_state::enter(ThreadState::LAYOUT);
        }
        Self
    }
}

impl Drop for ThreadStateRestorer {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        {
            thread_state::exit(ThreadState::LAYOUT);
            thread_state::enter(ThreadState::SCRIPT);
        }
    }
}

/// Set up the thread-local state to reflect that layout code is about to run,
/// then call the provided function.
/// This must be used when running code that will interact with the DOM tree
/// through types like `ServoLayoutNode`, `ServoLayoutElement`, and `LayoutDom`,
/// which have rules about how they must be used from layout worker threads.
pub fn with_layout_state<R>(f: impl FnOnce() -> R) -> R {
    let _guard = ThreadStateRestorer::new();
    f()
}

/// Helps format textareas according to their effective size as dictated by the
/// spec. This is used to determine the intrinsic sizes of the textarea, but only
/// when it has `field-sizing: fixed`.
/// <https://html.spec.whatwg.org/multipage/#the-textarea-element-2>
/// <https://drafts.csswg.org/css-forms-1/#field-sizing>
#[derive(Debug, MallocSizeOf)]
pub struct TextAreaSize {
    /// The number of rows in this `<textarea>`, which is used to determine
    /// its intrinsic block size.
    /// <https://html.spec.whatwg.org/multipage/#textarea-effective-height>
    /// Sanderling: `None` for an `<input>` with text, which is as high as its contents.
    pub rows: Option<u32>,
    /// The number of columns in this `<textarea>`, which is used to determine
    /// its intrinsic inline size. For an `<input>`, that is its `size`.
    /// <https://html.spec.whatwg.org/multipage/#textarea-effective-width>
    pub columns: u32,
}

#[cfg(test)]
mod test {
    use std::num::NonZeroU32;
    use std::sync::Arc;
    use std::time::Duration;

    use pixels::{CorsStatus, ImageFrame, ImageMetadata, PixelFormat, RasterImage, Repeat};

    use crate::ImageAnimationState;

    #[test]
    fn test_animated_image_update() {
        let image_frames: Vec<ImageFrame> = std::iter::repeat_with(|| ImageFrame {
            delay: Some(Duration::from_millis(100)),
            byte_range: 0..1,
            width: 100,
            height: 100,
        })
        .take(10)
        .collect();
        let image = RasterImage {
            metadata: ImageMetadata {
                width: 100,
                height: 100,
            },
            format: PixelFormat::BGRA8,
            id: None,
            bytes: Arc::new(vec![1]),
            frames: image_frames,
            cors_status: CorsStatus::Unsafe,
            load_time: None,
            loop_count: Some(Repeat::Infinite),
            is_opaque: false,
        };
        let mut image_animation_state = ImageAnimationState::new(Arc::new(image), 0.0);

        assert_eq!(image_animation_state.active_frame, 0);
        assert_eq!(image_animation_state.frame_start_time, 0.0);
        assert_eq!(
            image_animation_state.update_frame_for_animation_timeline_value(0.101),
            true
        );
        assert_eq!(image_animation_state.active_frame, 1);
        assert_eq!(image_animation_state.frame_start_time, 0.101);
        assert_eq!(
            image_animation_state.update_frame_for_animation_timeline_value(0.116),
            false
        );
        assert_eq!(image_animation_state.active_frame, 1);
        assert_eq!(image_animation_state.frame_start_time, 0.101);
    }

    #[test]
    fn test_finite_image_repeat() {
        let image_frames: Vec<ImageFrame> = std::iter::repeat_with(|| ImageFrame {
            delay: Some(Duration::from_millis(100)),
            byte_range: 0..1,
            width: 100,
            height: 100,
        })
        .take(2)
        .collect();
        let image = RasterImage {
            metadata: ImageMetadata {
                width: 100,
                height: 100,
            },
            format: PixelFormat::BGRA8,
            id: None,
            bytes: Arc::new(vec![1]),
            frames: image_frames,
            cors_status: CorsStatus::Unsafe,
            load_time: None,
            loop_count: Some(Repeat::Finite(NonZeroU32::new(1).unwrap())),
            is_opaque: false,
        };
        let mut image_animation_state = ImageAnimationState::new(Arc::new(image), 0.0);

        assert_eq!(image_animation_state.active_frame, 0);
        assert_eq!(image_animation_state.frame_start_time, 0.0);
        assert_eq!(
            image_animation_state.update_frame_for_animation_timeline_value(0.101),
            true
        );
        assert_eq!(image_animation_state.active_frame, 1);
        assert_eq!(image_animation_state.frame_start_time, 0.101);
        assert_eq!(
            image_animation_state.update_frame_for_animation_timeline_value(0.202),
            false
        );
        assert_eq!(
            image_animation_state.update_frame_for_animation_timeline_value(0.303),
            false
        );

        assert_eq!(image_animation_state.active_frame, 1);
    }
}
