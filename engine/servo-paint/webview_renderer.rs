/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::collections::hash_map::Entry;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use embedder_traits::{
    AnimationState, IS_AUTOMATED, InputEvent, InputEventAndId, InputEventId, InputEventResult,
    MouseButtonAction, PaintHitTestResult, Scroll, TouchEvent, TouchEventType, ViewportDetails, WebViewPoint,
    WheelEvent, WheelMode, blocking_wheel, opacities, transforms,
};
use euclid::{Box2D, Rect, Scale, Size2D, Vector2D};
use log::{debug, warn};
use malloc_size_of::MallocSizeOf;
use paint_api::display_list::ScrollType;
use paint_api::viewport_description::{
    DEFAULT_PAGE_ZOOM, MAX_PAGE_ZOOM, MIN_PAGE_ZOOM, ViewportDescription,
};
use paint_api::{PipelineExitSource, SendableFrameTree, VisibleArea, WebViewTrait};
use rustc_hash::FxHashMap;
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_base::id::{PipelineId, WebViewId};
use servo_constellation_traits::{
    EmbedderToConstellationMessage, ScrollStateUpdate, WindowSizeType,
};
use servo_geometry::{DeviceIndependentPixel, FastLayoutTransform, au_rect_to_f32_rect};
use style_traits::CSSPixel;
use webrender::Transaction;
use webrender_api::units::{
    Au, DevicePixel, DevicePoint, DeviceRect, DeviceVector2D, LayoutSize, LayoutTransform,
    LayoutVector2D, RectExt,
};
use webrender_api::{DocumentId, ExternalScrollId, PropertyBindingKey, ScrollLocation};

use crate::apart::Api;
use crate::glide::{Glide, GlideObserver, Target};
use crate::held_frames::{Frames, HeldFrames, find_replaced};
use crate::paint::RepaintReason;
use crate::painter::{PaintMetricState, Painter};
use crate::pinch_zoom::PinchZoom;
use crate::pipeline_details::PipelineDetails;
use crate::refresh_driver::BaseRefreshDriver;
use crate::scroll_bars::BarMouse;
use crate::slow_steps;
use crate::touch::{
    PanPolicyInput, PendingTouchInputEvent, TouchHandler, TouchIdMoveTracking, TouchMoveAllowed,
    TouchSequenceState,
};

#[derive(Clone, Copy)]
pub(crate) struct ScrollEvent {
    /// Scroll by this offset, or to Start or End
    pub scroll: Scroll,
    /// Scroll the scroll node that is found at this point.
    pub point: DevicePoint,
    /// The kind of input that originated this scroll. `Touch` respects `touch-action`
    /// restrictions; `InputEvents` (mouse wheel, keyboard) does not.
    pub scroll_type: ScrollType,
}

#[derive(Clone, Copy)]
pub(crate) enum ScrollZoomEvent {
    /// A pinch zoom event that magnifies the view by the given factor from the given
    /// center point.
    PinchZoom(f32, DevicePoint),
    /// A scroll event that scrolls the scroll node at the given location by the
    /// given amount.
    Scroll(ScrollEvent),
}

#[derive(Clone, Debug)]
pub(crate) struct ScrollResult {
    pub hit_test_result: PaintHitTestResult,
    /// The [`ExternalScrollId`] of the node that was actually scrolled.
    ///
    /// Note that this is an inclusive ancestor of `external_scroll_id` in
    /// [`Self::hit_test_result`].
    pub external_scroll_id: ExternalScrollId,
    pub offset: LayoutVector2D,
}

#[derive(Debug, PartialEq)]
pub(crate) enum PinchZoomResult {
    DidPinchZoom,
    DidNotPinchZoom,
}

/// A renderer for a libservo `WebView`. This is essentially the [`ServoRenderer`]'s interface to a
/// libservo `WebView`, but the code here cannot depend on libservo in order to prevent circular
/// dependencies, which is why we store a `dyn WebViewTrait` here instead of the `WebView` itself.
pub(crate) struct WebViewRenderer {
    /// The [`WebViewId`] of the `WebView` associated with this [`WebViewDetails`].
    pub id: WebViewId,
    /// The renderer's view of the embedding layer `WebView` as a trait implementation,
    /// so that the renderer doesn't need to depend on the embedding layer. This avoids
    /// a dependency cycle.
    pub webview: Box<dyn WebViewTrait>,
    /// The root [`PipelineId`] of the currently displayed page in this WebView.
    pub root_pipeline_id: Option<PipelineId>,
    /// Changed for Sanderling: the previous page, which shows until the new one has something to show.
    held_page: Option<HeldPage>,
    /// Changed for Sanderling: the same for frames in a page.
    held_frames: HeldFrames,
    /// Sanderling: what the mouse has pressed, and where, until it has let go of all buttons.
    pub(crate) pressed_page: Option<(PaintHitTestResult, DevicePoint)>,
    /// The rectangle of the [`WebView`] in device pixels, which is the viewport.
    pub rect: DeviceRect,
    /// Tracks details about each active pipeline that `Paint` knows about.
    pub pipelines: FxHashMap<PipelineId, PipelineDetails>,
    /// Pending scroll/zoom events.
    pending_scroll_zoom_events: Vec<ScrollZoomEvent>,
    /// A map of pending wheel events. These are events that have been sent to script,
    /// but are waiting for processing. When they are handled by script, they may trigger
    /// scroll events depending on whether `preventDefault()` was called on the event.
    pending_wheel_events: FxHashMap<InputEventId, WheelEvent>,
    /// Changed for Sanderling: scrolling that is going on.
    pub glide: Glide,
    /// Changed for Sanderling: what the mouse does with scroll bars.
    pub bar_mouse: BarMouse,
    /// Touch input state machine
    touch_handler: TouchHandler,
    /// "Desktop-style" zoom that resizes the viewport to fit the window.
    pub page_zoom: Scale<f32, CSSPixel, DeviceIndependentPixel>,
    /// "Mobile-style" zoom that does not reflow the page. When there is no [`PinchZoom`] a
    /// zoom factor of 1.0 is implied and the [`PinchZoom::transform`] will be the identity.
    pinch_zoom: PinchZoom,
    /// The HiDPI scale factor for the `WebView` associated with this renderer. This is controlled
    /// by the embedding layer.
    hidpi_scale_factor: Scale<f32, DeviceIndependentPixel, DevicePixel>,
    /// Whether or not this [`WebViewRenderer`] is hidden.
    hidden: bool,
    /// Whether or not this [`WebViewRenderer`] isn't throttled and has a pipeline with
    /// active animations or animation frame callbacks.
    animating: bool,
    /// A [`ViewportDescription`] for this [`WebViewRenderer`], which contains the limitations
    /// and initial values for zoom derived from the `viewport` meta tag in web content.
    viewport_description: ViewportDescription,
    /// The dimensions of the screen on which this WebView is rendering.
    screen_size: Size2D<f32, DevicePixel>,
    /// Sanderling: whether the page is laid out for printing.
    is_paper: bool,
    /// The [`PropertyBindingKey`] that this [`WebViewRenderer`] uses for pinch zoom.
    pinch_zoom_property_binding_key: PropertyBindingKey<LayoutTransform>,

    //
    // Data that is shared with the parent renderer.
    //
    /// The channel on which messages can be sent to the constellation.
    embedder_to_constellation_sender: Sender<EmbedderToConstellationMessage>,
    /// The [`BaseRefreshDriver`] which manages the painting of `WebView`s during animations.
    refresh_driver: Rc<BaseRefreshDriver>,
    /// The active webrender document.
    webrender_document: DocumentId,
}

/// How long a page stays when the next one has nothing to show. The same as in Chrome.
pub(crate) const HOLDING_LIMIT: Duration = Duration::from_millis(500);

/// The same for a page that was prepared before the click. It is on its way already, and nothing
/// says that a blank one would be better.
pub(crate) const PREPARED_HOLDING_LIMIT: Duration = Duration::from_secs(3);

/// How long a page that has something to show waits for the rest of what can be seen of it, so that
/// it comes in one piece. From then on, [`HOLDING_LIMIT`] does not count any more.
pub(crate) const COMPLETION_LIMIT: Duration = Duration::from_millis(100);

/// The same if only pictures are missing. They have their place already, so nothing jumps when they
/// come. Those from the cache are there by then.
pub(crate) const PICTURES_LIMIT: Duration = Duration::from_millis(50);

pub(crate) struct HeldPage {
    /// `None` if there was no page before, as in a new tab.
    pipeline_id: Option<PipelineId>,
    /// Whether it has more to see than a plain colour.
    has_content: bool,
    since: Instant,
    /// How long it stays if the new page has nothing to show.
    limit: Duration,
    /// Whether to let go of it in any case.
    is_over: bool,
    /// Whether the new page says that it has finished, as a screenshot asks for it. Even if there
    /// is nothing on it, that is what has to show then.
    is_new_finished: bool,
    /// Whether the new page is a kept one whose last display list is of no use. It has to send
    /// another one first.
    waits_for_list: bool,
}

/// The result of a hit test for the viewport of a page.
fn root_hit_test_result(pipeline_id: PipelineId) -> PaintHitTestResult {
    PaintHitTestResult {
        pipeline_id,
        // It's difficult to get a good value for this as it needs to be piped
        // all the way through script and back here.
        point_in_viewport: Default::default(),
        external_scroll_id: ExternalScrollId(0, pipeline_id.into()),
        scroll_bar: 0,
    }
}

impl WebViewRenderer {
    pub(crate) fn new(
        renderer_webview: Box<dyn WebViewTrait>,
        viewport_details: ViewportDetails,
        embedder_to_constellation_sender: Sender<EmbedderToConstellationMessage>,
        refresh_driver: Rc<BaseRefreshDriver>,
        webrender_document: DocumentId,
        pinch_zoom_property_binding_key: PropertyBindingKey<LayoutTransform>,
    ) -> Self {
        let hidpi_scale_factor = viewport_details.hidpi_scale_factor;
        let size = viewport_details.size * viewport_details.hidpi_scale_factor;
        let rect = DeviceRect::from_origin_and_size(DevicePoint::origin(), size);
        let webview_id = renderer_webview.id();
        Self {
            id: webview_id,
            webview: renderer_webview,
            root_pipeline_id: None,
            held_page: None,
            held_frames: Default::default(),
            pressed_page: None,
            rect,
            pipelines: Default::default(),
            touch_handler: TouchHandler::new(webview_id),
            pending_scroll_zoom_events: Default::default(),
            pending_wheel_events: Default::default(),
            glide: Default::default(),
            bar_mouse: Default::default(),
            page_zoom: DEFAULT_PAGE_ZOOM,
            pinch_zoom: PinchZoom::new(rect),
            hidpi_scale_factor: Scale::new(hidpi_scale_factor.0),
            hidden: false,
            animating: false,
            viewport_description: Default::default(),
            screen_size: viewport_details.device_size,
            is_paper: viewport_details.is_paper,
            embedder_to_constellation_sender,
            refresh_driver,
            webrender_document,
            pinch_zoom_property_binding_key,
        }
    }

    /// Sanderling: goes on with another painter, see `moving`.
    pub(crate) fn enter(
        &mut self,
        refresh_driver: Rc<BaseRefreshDriver>,
        webrender_document: DocumentId,
        pinch_zoom_property_binding_key: PropertyBindingKey<LayoutTransform>,
    ) {
        self.refresh_driver = refresh_driver;
        self.webrender_document = webrender_document;
        self.pinch_zoom_property_binding_key = pinch_zoom_property_binding_key;
        // Whoever moved the page has stopped scrolling.
        self.glide.stop();
        self.glide.is_observing = false;
        self.bar_mouse = Default::default();
        self.pressed_page = None;
        self.pending_scroll_zoom_events.clear();
    }

    fn hit_test(&self, webrender_api: &Api, point: DevicePoint) -> Vec<PaintHitTestResult> {
        let document = self.webrender_document;
        // The process that draws could be taken over. It must not name the pages of other tabs.
        let retain_own = |mut hits: Vec<PaintHitTestResult>| {
            hits.retain(|hit| self.pipelines.contains_key(&hit.pipeline_id));
            hits
        };
        let hits =
            Painter::hit_test_at_point_with_api_and_document(webrender_api, document, point);
        let hits = retain_own(hits);
        if !hits.is_empty() || self.pipelines.is_empty() {
            return hits;
        }
        retain_own(Painter::hit_test_when_ready(webrender_api, document, point))
    }

    pub(crate) fn animation_callbacks_running(&self) -> bool {
        self.pipelines
            .values()
            .any(PipelineDetails::animation_callbacks_running)
    }

    /// Whether this [`WebViewRenderer`] is animating. Note that hidden `WebView`s
    /// are never considered to be animating.
    pub(crate) fn animating(&self) -> bool {
        self.animating && !self.hidden()
    }

    pub(crate) fn hidden(&self) -> bool {
        self.hidden
    }

    /// Set whether this [`WebViewRenderer`] is in the hidden state or not. Return `true` if the
    /// value changed or `false` otherwise.
    pub(crate) fn set_hidden(&mut self, new_value: bool) -> bool {
        let old_value = std::mem::replace(&mut self.hidden, new_value);
        if new_value == old_value {
            return false;
        }

        let _ = self.embedder_to_constellation_sender.send(
            EmbedderToConstellationMessage::SetWebViewHidden(self.id, new_value),
        );
        self.update_animation_state();
        true
    }

    /// Returns the [`PipelineDetails`] for the given [`PipelineId`], creating it if needed.
    pub(crate) fn ensure_pipeline_details(
        &mut self,
        pipeline_id: PipelineId,
    ) -> &mut PipelineDetails {
        self.pipelines
            .entry(pipeline_id)
            .or_insert_with(PipelineDetails::new)
    }

    /// Record that `source` has reported `pipeline_id` as exited. Returns `true`
    /// once every source has done so and the pipeline details have been discarded,
    /// so that the caller can also drop the pipeline's scene state in WebRender, with
    /// [`Self::forget_unshown_pages`].
    pub(crate) fn pipeline_exited(
        &mut self,
        pipeline_id: PipelineId,
        source: PipelineExitSource,
    ) -> bool {
        let pipeline = self.pipelines.entry(pipeline_id);
        let Entry::Occupied(mut pipeline) = pipeline else {
            return false;
        };

        pipeline.get_mut().exited.insert(source);

        // Do not remove pipeline details until both the Constellation and Script have
        // finished processing the pipeline shutdown. This prevents any followup messges
        // from re-adding the pipeline details and creating a zombie.
        if !pipeline.get().exited.is_all() {
            return false;
        }

        // Flush the LCP candidates when exiting pipeline.
        pipeline.get_mut().lcp_candidates.clear();

        let (_, details) = pipeline.remove_entry();
        self.held_frames.note_exit(pipeline_id, &details.iframes);
        blocking_wheel::remove(pipeline_id);
        opacities::remove(pipeline_id);
        transforms::remove(pipeline_id);
        true
    }

    pub(crate) fn set_frame_tree(&mut self, frame_tree: &SendableFrameTree) {
        let pipeline_id = frame_tree.pipeline.id;
        self.hold_page_before(pipeline_id);
        let old_pipeline_id = self.root_pipeline_id.replace(pipeline_id);

        if old_pipeline_id != self.root_pipeline_id {
            debug!(
                "Updating webview ({:?}) from pipeline {:?} to {:?}",
                3, old_pipeline_id, self.root_pipeline_id
            );
        }

        self.set_frame_tree_on_pipeline_details(frame_tree, None);
        if let Some(details) = self.pipelines.get_mut(&pipeline_id) {
            details.was_opened = true;
        }
    }

    /// Whether there was something to see on this page.
    fn has_content(&self, pipeline_id: PipelineId) -> bool {
        self.pipelines.get(&pipeline_id).is_some_and(|details| {
            details.first_contentful_paint_metric != PaintMetricState::Waiting
        })
    }

    fn hold_page_before(&mut self, new: PipelineId) {
        let is_same = self.root_pipeline_id == Some(new);
        if is_same && (self.held_page.as_ref()).is_some_and(|held_page| held_page.waits_for_list) {
            return;
        }
        let was_opened = (self.pipelines.get(&new)).is_some_and(|details| details.was_opened);
        if was_opened && self.has_content(new) {
            let has_old_list = (self.pipelines.get(&new))
                .is_some_and(|details| details.shows_view_transition);
            if has_old_list && !is_same {
                let held_page = self.held_page.take().unwrap_or_else(|| self.page_to_hold());
                self.held_page = Some(HeldPage {
                    since: Instant::now(),
                    is_over: false,
                    waits_for_list: true,
                    ..held_page
                });
                return;
            }
            // This goes back to a page that is still there. Whoever lets go of the held one does
            // it with the next update.
            if let Some(held_page) = &mut self.held_page {
                held_page.is_over = true;
            }
            return;
        }
        if self.held_page.is_none() && !is_same {
            self.held_page = Some(self.page_to_hold());
        }
    }

    /// Shows the page of another `WebView` until this one has something to see, as if it had been the
    /// page before.
    pub(crate) fn hold_page_of(&mut self, before: HeldPage) {
        let has_content = self.root_pipeline_id.is_some_and(|new| self.has_content(new));
        if before.pipeline_id.is_some() && !has_content {
            self.held_page = Some(HeldPage {
                limit: PREPARED_HOLDING_LIMIT,
                ..before
            });
        }
    }

    /// The page that shows now.
    pub(crate) fn page_to_hold(&self) -> HeldPage {
        let shown = self.root_pipeline_id;
        HeldPage {
            pipeline_id: shown.filter(|old| {
                (self.pipelines.get(old)).is_some_and(|details| details.has_display_list)
            }),
            has_content: shown.is_some_and(|old| self.has_content(old)),
            since: Instant::now(),
            limit: HOLDING_LIMIT,
            is_over: false,
            is_new_finished: false,
            waits_for_list: false,
        }
    }

    /// Call this when the page of the tab has a new display list.
    pub(crate) fn note_new_list(&mut self) {
        if let Some(held_page) = &mut self.held_page {
            held_page.waits_for_list = false;
        }
    }

    /// Call this when the `WebView` closes.
    pub(crate) fn close(&mut self, transaction: &mut Transaction) {
        if let Some(held_page) = &mut self.held_page {
            held_page.is_over = true;
        }
        self.let_go_of_held_page(transaction);
        for pipeline_id in self.held_frames.take_exited() {
            transaction.remove_pipeline(pipeline_id.into());
        }
    }

    /// Call this when a page says whether what can be seen of it is complete.
    pub(crate) fn note_visible_area(&mut self, pipeline_id: PipelineId, visible_area: VisibleArea) {
        if let Some(details) = self.pipelines.get_mut(&pipeline_id) {
            details.visible_area = visible_area;
        }
    }

    /// Whoever scrolls or types wants to see what happens. Shows as much of the new page as there
    /// is.
    fn stop_holding_page_for(&mut self, event: &InputEvent) {
        let is_action = matches!(
            event,
            InputEvent::MouseButton(..) |
                InputEvent::Wheel(..) |
                InputEvent::Keyboard(..) |
                InputEvent::Touch(..)
        );
        let has_content = self
            .root_pipeline_id
            .is_some_and(|new| self.has_content(new));
        if is_action &&
            has_content &&
            let Some(held_page) = &mut self.held_page
        {
            held_page.is_over = true;
        }
    }

    pub(crate) fn stop_holding_page(&mut self) {
        if let Some(held_page) = &mut self.held_page {
            held_page.is_over = true;
        }
    }

    /// Call this when the new page says that it has finished.
    pub(crate) fn note_finished_page(&mut self) {
        if let Some(held_page) = &mut self.held_page {
            held_page.is_new_finished = true;
        }
    }

    pub(crate) fn is_holding_page(&self) -> bool {
        self.held_page.is_some()
    }

    /// The page to draw.
    pub(crate) fn shown_pipeline_id(&self) -> Option<PipelineId> {
        match &self.held_page {
            Some(held_page) => held_page.pipeline_id,
            None => self.root_pipeline_id,
        }
    }

    /// Makes WebRender forget the pages that have closed, except those that still show: the held
    /// page, and frames in the last display list of a page. Returns whether there were any.
    pub(crate) fn forget_unshown_pages(&mut self, transaction: &mut Transaction) -> bool {
        if !self.held_frames.is_waiting_to_forget() {
            return false;
        }
        let shown = self
            .pipelines
            .values()
            .flat_map(|details| details.iframes.keys())
            .map(|frame| (*frame).into())
            .chain(
                self.held_page
                    .iter()
                    .filter_map(|held_page| held_page.pipeline_id),
            )
            .collect();
        let unshown = self.held_frames.take_unshown(&shown);
        for pipeline_id in &unshown {
            transaction.remove_pipeline((*pipeline_id).into());
        }
        !unshown.is_empty()
    }

    /// Call this when a page has a new display list. Returns the frames that show in place of new
    /// ones that have no display list yet: the old and the new one, and their size.
    pub(crate) fn hold_replaced_frames(
        &mut self,
        pipeline_id: PipelineId,
        old_frames: &Frames,
    ) -> Vec<(PipelineId, PipelineId, LayoutSize)> {
        self.held_frames.let_go_for(pipeline_id);
        let Some(details) = self.pipelines.get(&pipeline_id) else {
            return Vec::new();
        };
        let has_display_list = |id: PipelineId| {
            self.pipelines
                .get(&id)
                .is_some_and(|details| details.has_display_list)
        };
        let replaced: Vec<_> = find_replaced(old_frames, &details.iframes)
            .into_iter()
            .filter(|(old, new)| {
                !has_display_list(*new) &&
                    (has_display_list(*old) || self.held_frames.has_exited(*old))
            })
            .map(|(old, new)| (old, new, details.iframes[&new.into()].1.size()))
            .collect();
        for (old, new, _) in &replaced {
            self.held_frames.hold(*old, *new);
        }
        replaced
    }

    /// Returns the frames that have nothing to show after [`HOLDING_LIMIT`]. They have to be blank.
    pub(crate) fn let_go_of_held_frames(&mut self) -> Vec<PipelineId> {
        self.held_frames.let_go_of_old()
    }

    /// Lets go of the held page if the new one has something to show, or if that takes too long.
    /// Then the root display list has to be sent again. The transaction makes WebRender forget the
    /// page if it has closed.
    pub(crate) fn let_go_of_held_page(&mut self, transaction: &mut Transaction) -> bool {
        let new = self
            .root_pipeline_id
            .and_then(|new| self.pipelines.get(&new));
        let visible_area = new
            .filter(|new| new.has_display_list)
            .map(|new| new.visible_area)
            .unwrap_or_default();
        let is_complete = visible_area == VisibleArea::Complete;
        let limit = match visible_area {
            VisibleArea::Unfinished => COMPLETION_LIMIT,
            _ => PICTURES_LIMIT,
        };
        let has_content_since = new.and_then(|new| new.has_content_since);
        let has_display_list = new.is_some_and(|new| new.has_display_list);
        // A program goes by what the new page says, and its clicks must not reach the old one.
        let is_automated = IS_AUTOMATED.load(Ordering::Relaxed);
        let held_page = self.held_page.take_if(|held_page| {
            if held_page.waits_for_list {
                return held_page.is_over || held_page.since.elapsed() >= held_page.limit;
            }
            // With nothing to see before, there is no reason to wait for something to see. Until the
            // page shows, the wheel and the mouse do not reach it.
            is_complete && (has_content_since.is_some() || !held_page.has_content) ||
                held_page.is_over ||
                (held_page.is_new_finished || is_automated) && has_display_list ||
                match has_content_since {
                    Some(since) => since.elapsed() >= limit,
                    None => held_page.since.elapsed() >= held_page.limit,
                }
        });
        if held_page.is_none() {
            return false;
        }
        slow_steps::tell("the page before goes");
        self.forget_unshown_pages(transaction);
        true
    }

    pub(crate) fn send_scroll_positions_to_layout_for_pipeline(
        &self,
        pipeline_id: PipelineId,
        scrolled_node: ExternalScrollId,
    ) {
        let Some(details) = self.pipelines.get(&pipeline_id) else {
            return;
        };

        let offsets = details.scroll_tree.scroll_positions();

        // This might be true if we have not received a display list from the layout
        // associated with this pipeline yet. In that case, the layout is not ready to
        // receive scroll offsets anyway, so just save time and prevent other issues by
        // not sending them.
        if offsets.is_empty() {
            return;
        }

        let _ = self.embedder_to_constellation_sender.send(
            EmbedderToConstellationMessage::SetScrollStates(
                pipeline_id,
                ScrollStateUpdate {
                    scrolled_node,
                    offsets,
                },
            ),
        );
    }

    pub(crate) fn set_frame_tree_on_pipeline_details(
        &mut self,
        frame_tree: &SendableFrameTree,
        parent_pipeline_id: Option<PipelineId>,
    ) {
        let pipeline_id = frame_tree.pipeline.id;
        let pipeline_details = self.ensure_pipeline_details(pipeline_id);
        pipeline_details.pipeline = Some(frame_tree.pipeline.clone());
        pipeline_details.parent_pipeline_id = parent_pipeline_id;
        pipeline_details.children = frame_tree
            .children
            .iter()
            .map(|frame_tree| frame_tree.pipeline.id)
            .collect();

        for kid in &frame_tree.children {
            self.set_frame_tree_on_pipeline_details(kid, Some(pipeline_id));
        }
    }

    /// Sets or unsets the animations-running flag for the given pipeline. Returns
    /// true if the pipeline has started animating.
    pub(crate) fn change_pipeline_running_animations_state(
        &mut self,
        pipeline_id: PipelineId,
        animation_state: AnimationState,
    ) -> bool {
        let pipeline_details = self.ensure_pipeline_details(pipeline_id);
        let was_animating = pipeline_details.animating();
        match animation_state {
            AnimationState::AnimationsPresent => {
                pipeline_details.animations_running = true;
            },
            AnimationState::AnimationCallbacksPresent => {
                pipeline_details.animation_callbacks_running = true;
            },
            AnimationState::NoAnimationsPresent => {
                pipeline_details.animations_running = false;
            },
            AnimationState::AnimationCallbacksAbsent => {
                pipeline_details.animation_callbacks_running = false;
            },
        }
        let started_animating = !was_animating && pipeline_details.animating();

        self.update_animation_state();

        // It's important that an animation tick is triggered even if the
        // WebViewRenderer's overall animation state hasn't changed. It's possible that
        // the WebView was animating, but not producing new display lists. In that case,
        // no repaint will happen and thus no repaint will trigger the next animation tick.
        started_animating
    }

    /// Sets or unsets the throttled flag for the given pipeline. Returns
    /// true if the pipeline has started animating.
    pub(crate) fn set_throttled(&mut self, pipeline_id: PipelineId, throttled: bool) -> bool {
        let pipeline_details = self.ensure_pipeline_details(pipeline_id);
        let was_animating = pipeline_details.animating();
        pipeline_details.throttled = throttled;
        let started_animating = !was_animating && pipeline_details.animating();

        // Throttling a pipeline can cause it to be taken into the "not-animating" state.
        self.update_animation_state();

        // It's important that an animation tick is triggered even if the
        // WebViewRenderer's overall animation state hasn't changed. It's possible that
        // the WebView was animating, but not producing new display lists. In that case,
        // no repaint will happen and thus no repaint will trigger the next animation tick.
        started_animating
    }

    fn update_animation_state(&mut self) {
        self.animating = self.pipelines.values().any(PipelineDetails::animating);
        self.webview.set_animating(self.animating());
    }

    pub(crate) fn for_each_connected_pipeline(&self, callback: &mut impl FnMut(&PipelineDetails)) {
        if let Some(root_pipeline_id) = self.root_pipeline_id {
            self.for_each_connected_pipeline_internal(root_pipeline_id, callback);
        }
    }

    fn for_each_connected_pipeline_internal(
        &self,
        pipeline_id: PipelineId,
        callback: &mut impl FnMut(&PipelineDetails),
    ) {
        let Some(pipeline) = self.pipelines.get(&pipeline_id) else {
            return;
        };
        callback(pipeline);
        for child_pipeline_id in &pipeline.children {
            self.for_each_connected_pipeline_internal(*child_pipeline_id, callback);
        }
    }

    /// Update touch-based animations (currently just fling) during a `RefreshDriver`-based
    /// frame tick. Returns `true` if we should continue observing frames (the fling is ongoing)
    /// or `false` if we should stop observing frames (the fling has finished).
    pub(crate) fn update_touch_handling_at_new_frame_start(&mut self) -> bool {
        let Some(fling_action) = self.touch_handler.notify_new_frame_start() else {
            return false;
        };

        self.on_scroll_window_event(
            Scroll::Delta((-fling_action.delta).into()),
            fling_action.cursor,
            // Fling is a continuation of a touch pan, so it must respect
            // `touch-action` like the originating touch gesture.
            ScrollType::Touch,
        );
        true
    }

    /// Whether this page is the one in the tab, or in a frame of it. Pages that are kept for going back,
    /// and those that a frame has left, are not.
    fn is_shown(&self, mut pipeline_id: PipelineId) -> bool {
        while Some(pipeline_id) != self.root_pipeline_id {
            let Some((parent, _)) = self.parent_pipeline(pipeline_id) else {
                return false;
            };
            pipeline_id = parent;
        }
        true
    }

    /// Sanderling: from the press of a button until all are released, the mouse is for the page or the
    /// frame where that was, wherever it goes, also outside of the window. Otherwise, whoever drags
    /// something across the edge and lets go there would still hold it, as far as the page knows.
    fn hit_for_mouse(
        &mut self,
        event: &InputEvent,
        point: DevicePoint,
        hit: Option<PaintHitTestResult>,
    ) -> Option<PaintHitTestResult> {
        let is_press = match event {
            InputEvent::MouseMove(event) if !event.is_compatibility_event_for_touch => false,
            InputEvent::MouseButton(event) if !event.is_compatibility_event_for_touch => {
                event.action == MouseButtonAction::Down
            },
            _ => return hit,
        };
        let scale = self.device_pixels_per_page_pixel();
        // What came instead of that page must not tell it where the mouse is.
        if self
            .pressed_page
            .as_ref()
            .is_some_and(|(pressed, _)| !self.is_shown(pressed.pipeline_id))
        {
            self.pressed_page = None;
        }
        let hit = match &self.pressed_page {
            Some((pressed, from))
                if hit
                    .as_ref()
                    .is_none_or(|hit| hit.pipeline_id != pressed.pipeline_id) =>
            {
                let mut pressed = pressed.clone();
                pressed.point_in_viewport += (point - *from) / scale;
                Some(pressed)
            },
            _ => hit,
        };
        if self.bar_mouse.held_by_page == 0 {
            self.pressed_page = None;
        } else if is_press && self.pressed_page.is_none() {
            self.pressed_page = hit.clone().map(|hit| (hit, point));
        }
        hit
    }

    fn dispatch_input_event_with_hit_testing(
        &mut self,
        render_api: &Api,
        event: InputEventAndId,
    ) -> bool {
        let event_point = event
            .event
            .point()
            .map(|point| point.as_device_point(self.device_pixels_per_page_pixel()));
        // Sanderling: pages do not hear of what happens on a scroll bar.
        if let Some(point) = event_point &&
            self.takes_for_scroll_bar(&event.event, point, |renderer| {
                renderer.hit_test(render_api, point).into_iter().next()
            })
        {
            return false;
        }
        let is_touch_down = matches!(
            &event.event,
            InputEvent::Touch(TouchEvent {
                event_type: TouchEventType::Down,
                ..
            })
        );
        let hit_test_result = match event_point {
            Some(point) => {
                let hit_test_result = match event.event {
                    InputEvent::Touch(_) => self.touch_handler.get_hit_test_result_cache_value(),
                    _ => None,
                }
                .or_else(|| self.hit_test(render_api, point).into_iter().nth(0));
                let hit_test_result = self.hit_for_mouse(&event.event, point, hit_test_result);
                if hit_test_result.is_none() {
                    warn!("Empty hit test result for input event, ignoring.");
                    return false;
                }
                hit_test_result
            },
            None => None,
        };

        // For touch-down, capture the hit node's `touch-action` and scrollable
        // axes from the scroll tree so the pan axis-lock policy can be decided
        // at pan-start.
        if is_touch_down && let Some(hit) = &hit_test_result {
            let policy_input = self
                .pipelines
                .get(&hit.pipeline_id)
                .and_then(|pipeline_details| {
                    pipeline_details
                        .scroll_tree
                        .touch_action_and_scrollable_axes_for(hit.external_scroll_id)
                })
                .map(
                    |(touch_action, scrollable_x, scrollable_y)| PanPolicyInput {
                        touch_action,
                        scrollable_x,
                        scrollable_y,
                    },
                );
            if let Some(input) = policy_input {
                self.touch_handler.set_pan_policy_input(input);
            }
        }

        // Changed for Sanderling: Servo waits for script before it scrolls. That is only necessary for
        // pages which may prevent it.
        if let InputEvent::Wheel(wheel_event) = event.event &&
            let Some(hit) = &hit_test_result
        {
            if blocking_wheel::contains(hit.pipeline_id) {
                self.pending_wheel_events.insert(event.id, wheel_event);
            } else {
                self.scroll_with_wheel(wheel_event);
            }
        }

        if let Err(error) = self.embedder_to_constellation_sender.send(
            EmbedderToConstellationMessage::ForwardInputEvent(self.id, event, hit_test_result),
        ) {
            warn!("Sending event to constellation failed ({error:?}).");
            false
        } else {
            true
        }
    }

    pub(crate) fn notify_input_event(
        &mut self,
        render_api: &Api,
        repaint_reason: &Cell<RepaintReason>,
        event_and_id: InputEventAndId,
    ) -> bool {
        self.stop_holding_page_for(&event_and_id.event);
        if let InputEvent::Touch(touch_event) = event_and_id.event {
            return self.on_touch_event(render_api, repaint_reason, touch_event, event_and_id.id);
        }

        self.dispatch_input_event_with_hit_testing(render_api, event_and_id)
    }

    fn send_touch_event(
        &mut self,
        render_api: &Api,
        event: TouchEvent,
        id: InputEventId,
    ) -> bool {
        let cancelable = event.is_cancelable();
        let event_type = event.event_type;

        let input_event_and_id = InputEventAndId {
            event: InputEvent::Touch(event),
            id,
            time: CrossProcessInstant::now(),
        };

        let result = self.dispatch_input_event_with_hit_testing(render_api, input_event_and_id);

        // We only post-process events that are actually cancelable. Uncancelable ones
        // are processed immediately and can be ignored once they have been sent to the
        // Constellation.
        if cancelable && result {
            self.touch_handler
                .add_pending_touch_input_event(id, event.touch_id, event_type);
        }

        result
    }

    pub(crate) fn on_touch_event(
        &mut self,
        render_api: &Api,
        repaint_reason: &Cell<RepaintReason>,
        event: TouchEvent,
        id: InputEventId,
    ) -> bool {
        let result = match event.event_type {
            TouchEventType::Down => self.on_touch_down(render_api, event, id),
            TouchEventType::Move => self.on_touch_move(render_api, event, id),
            TouchEventType::Up => self.on_touch_up(render_api, event, id),
            TouchEventType::Cancel => self.on_touch_cancel(render_api, event, id),
        };

        self.touch_handler
            .add_touch_move_refresh_observer_if_necessary(
                self.refresh_driver.clone(),
                repaint_reason,
            );
        result
    }

    fn on_touch_down(
        &mut self,
        render_api: &Api,
        event: TouchEvent,
        id: InputEventId,
    ) -> bool {
        let point = event
            .point
            .as_device_point(self.device_pixels_per_page_pixel());
        self.touch_handler.on_touch_down(event.touch_id, point);
        self.send_touch_event(render_api, event, id)
    }

    fn on_touch_move(
        &mut self,
        render_api: &Api,
        mut event: TouchEvent,
        id: InputEventId,
    ) -> bool {
        let point = event
            .point
            .as_device_point(self.device_pixels_per_page_pixel());
        let action = self.touch_handler.on_touch_move(
            event.touch_id,
            point,
            self.device_pixels_per_page_pixel_not_including_pinch_zoom()
                .get(),
        );
        if let Some(action) = action {
            // if first move processed and allowed, we directly process the move event,
            // without waiting for the script handler.
            if self
                .touch_handler
                .move_allowed(self.touch_handler.current_sequence_id)
            {
                // https://w3c.github.io/touch-events/#cancelability
                event.disable_cancelable();
                self.pending_scroll_zoom_events.push(action);
            }
        }
        let mut reached_constellation = false;
        // When the event is touchmove, if the script thread is processing the touch
        // move event, we skip sending the event to the script thread.
        // This prevents the script thread from stacking up for a large amount of time.
        if !self.touch_handler.is_handling_touch_move_for_touch_id(
            self.touch_handler.current_sequence_id,
            event.touch_id,
        ) {
            reached_constellation = self.send_touch_event(render_api, event, id);
            if reached_constellation && event.is_cancelable() {
                self.touch_handler.set_handling_touch_move_for_touch_id(
                    self.touch_handler.current_sequence_id,
                    event.touch_id,
                    TouchIdMoveTracking::Track,
                );
            }
        }
        reached_constellation
    }

    fn on_touch_up(
        &mut self,
        render_api: &Api,
        mut event: TouchEvent,
        id: InputEventId,
    ) -> bool {
        let point = event
            .point
            .as_device_point(self.device_pixels_per_page_pixel());
        // Sanderling: the end of a scroll comes too late to prevent anything, and is no click either.
        if self.touch_handler.is_moving_page() {
            event.disable_cancelable();
        }
        // Tag taps so script can generate the compatibility mouse events.
        if self.touch_handler.on_touch_up(event.touch_id, point) {
            event.can_synthesize_mouse_events = true;
        }
        self.send_touch_event(render_api, event, id)
    }

    fn on_touch_cancel(
        &mut self,
        render_api: &Api,
        event: TouchEvent,
        id: InputEventId,
    ) -> bool {
        let point = event
            .point
            .as_device_point(self.device_pixels_per_page_pixel());
        self.touch_handler.on_touch_cancel(event.touch_id, point);
        self.send_touch_event(render_api, event, id)
    }

    fn on_touch_event_processed(
        &mut self,
        pending_touch_input_event: PendingTouchInputEvent,
        result: InputEventResult,
    ) {
        let PendingTouchInputEvent {
            sequence_id,
            event_type,
            touch_id,
        } = pending_touch_input_event;

        if let TouchEventType::Down = event_type {
            self.touch_handler.restrict_gestures(sequence_id, result);
        }

        // A touch is left to the compositor only if neither script nor a user agent widget
        // process it.
        if result.intersects(InputEventResult::DefaultPrevented | InputEventResult::Consumed) {
            debug!(
                "Touch event {:?} in sequence {:?} prevented or consumed",
                event_type, sequence_id
            );
            match event_type {
                TouchEventType::Down => {
                    // prevents both click and move
                    self.touch_handler.prevent_click(sequence_id);
                    self.touch_handler.prevent_move(sequence_id);
                    self.touch_handler
                        .remove_pending_touch_move_actions(sequence_id);
                },
                TouchEventType::Move => {
                    // script thread processed the touch move event, mark this false.
                    if let Some(info) = self.touch_handler.get_touch_sequence_mut(sequence_id) {
                        info.prevent_move = TouchMoveAllowed::Prevented;
                        if let TouchSequenceState::PendingFling { .. } = info.state {
                            info.state = TouchSequenceState::Finished;
                        }
                        self.touch_handler.set_handling_touch_move_for_touch_id(
                            self.touch_handler.current_sequence_id,
                            touch_id,
                            TouchIdMoveTracking::Remove,
                        );
                        self.touch_handler
                            .remove_pending_touch_move_actions(sequence_id);
                    }
                },
                TouchEventType::Up => {
                    // Note: We don't have to consider PendingFling here, since we handle that
                    // in the DefaultAllowed case of the touch_move event.
                    // Note: Removing can and should fail, if we still have an active Fling,
                    let Some(info) = &mut self.touch_handler.get_touch_sequence_mut(sequence_id)
                    else {
                        // The sequence ID could already be removed, e.g. if Fling finished,
                        // before the touch_up event was handled (since fling can start
                        // immediately if move was previously allowed, and clicks are anyway not
                        // happening from fling).
                        return;
                    };
                    match info.state {
                        TouchSequenceState::PendingClick => {
                            info.state = TouchSequenceState::Finished;
                            self.touch_handler.remove_touch_sequence(sequence_id);
                        },
                        TouchSequenceState::Flinging { .. } => {
                            // We can't remove the touch sequence yet
                        },
                        TouchSequenceState::Finished => {
                            self.touch_handler.remove_touch_sequence(sequence_id);
                        },
                        TouchSequenceState::Touching |
                        TouchSequenceState::Panning { .. } |
                        TouchSequenceState::Pinching |
                        TouchSequenceState::MultiTouch |
                        TouchSequenceState::PendingFling { .. } => {
                            // It's possible to transition from Pinch to pan, Which means that
                            // a touch_up event for a pinch might have arrived here, but we
                            // already transitioned to pan or even PendingFling.
                            // We don't need to do anything in these cases though.
                        },
                    }
                },
                TouchEventType::Cancel => {
                    // We could still have pending event handlers, so we remove the pending
                    // actions, and try to remove the touch sequence.
                    self.touch_handler
                        .remove_pending_touch_move_actions(sequence_id);
                    self.touch_handler.try_remove_touch_sequence(sequence_id);
                },
            }
        } else {
            debug!(
                "Touch event {:?} in sequence {:?} allowed",
                event_type, sequence_id
            );
            match event_type {
                TouchEventType::Down => {},
                TouchEventType::Move => {
                    self.pending_scroll_zoom_events.extend(
                        self.touch_handler
                            .take_pending_touch_move_actions(sequence_id),
                    );
                    self.touch_handler.set_handling_touch_move_for_touch_id(
                        self.touch_handler.current_sequence_id,
                        touch_id,
                        TouchIdMoveTracking::Remove,
                    );
                    if let Some(info) = self.touch_handler.get_touch_sequence_mut(sequence_id) &&
                        info.prevent_move == TouchMoveAllowed::Pending
                    {
                        info.prevent_move = TouchMoveAllowed::Allowed;
                        if let TouchSequenceState::PendingFling { velocity, point } = info.state {
                            info.state = TouchSequenceState::Flinging { velocity, point }
                        }
                    }
                },
                TouchEventType::Up => {
                    let Some(info) = self.touch_handler.get_touch_sequence_mut(sequence_id) else {
                        // The sequence was already removed because there is no default action.
                        return;
                    };
                    match info.state {
                        TouchSequenceState::PendingClick => {
                            info.state = TouchSequenceState::Finished;
                            self.touch_handler.remove_touch_sequence(sequence_id);
                        },
                        TouchSequenceState::Flinging { .. } => {
                            // We can't remove the touch sequence yet
                        },
                        TouchSequenceState::Finished => {
                            self.touch_handler.remove_touch_sequence(sequence_id);
                        },
                        TouchSequenceState::Panning { .. } |
                        TouchSequenceState::Pinching |
                        TouchSequenceState::PendingFling { .. } => {
                            // It's possible to transition from Pinch to pan, Which means that
                            // a touch_up event for a pinch might have arrived here, but we
                            // already transitioned to pan or even PendingFling.
                            // We don't need to do anything in these cases though.
                        },
                        TouchSequenceState::MultiTouch | TouchSequenceState::Touching => {
                            // We transitioned to touching from multi-touch or pinching.
                        },
                    }
                },
                TouchEventType::Cancel => {
                    self.touch_handler
                        .remove_pending_touch_move_actions(sequence_id);
                    self.touch_handler.try_remove_touch_sequence(sequence_id);
                },
            }
        }
    }

    pub(crate) fn notify_scroll_event(&mut self, scroll: Scroll, point: WebViewPoint) {
        let point = point.as_device_point(self.device_pixels_per_page_pixel());
        self.on_scroll_window_event(scroll, point, ScrollType::InputEvents);
    }

    fn on_scroll_window_event(
        &mut self,
        scroll: Scroll,
        cursor: DevicePoint,
        scroll_type: ScrollType,
    ) {
        self.pending_scroll_zoom_events
            .push(ScrollZoomEvent::Scroll(ScrollEvent {
                scroll,
                point: cursor,
                scroll_type,
            }));
    }

    /// Process pending scroll events for this [`WebViewRenderer`]. Returns a tuple containing:
    ///
    ///  - A boolean that is true if a zoom occurred.
    ///  - A [`ScrollResult`] for each scroll that occurred.
    ///
    /// It is up to the caller to ensure that these events update the rendering appropriately.
    pub(crate) fn process_pending_scroll_and_pinch_zoom_events(
        &mut self,
        render_api: &Api,
    ) -> (PinchZoomResult, Vec<ScrollResult>) {
        let mut scroll_results = Vec::from_iter(self.scroll_with_bar());
        scroll_results.extend(self.continue_glide(render_api));
        if self.pending_scroll_zoom_events.is_empty() {
            return (PinchZoomResult::DidNotPinchZoom, scroll_results);
        }

        // Batch up all scroll events and changes to pinch zoom into a single change, or
        // else we'll do way too much painting.
        let mut combined_scroll_event: Option<ScrollEvent> = None;
        let mut new_pinch_zoom = self.pinch_zoom;
        let device_pixels_per_page_pixel = self.device_pixels_per_page_pixel();

        for scroll_event in self.pending_scroll_zoom_events.drain(..) {
            match scroll_event {
                ScrollZoomEvent::PinchZoom(magnification, center) => {
                    let new_factor = self
                        .viewport_description
                        .clamp_zoom(self.pinch_zoom.zoom_factor().0 * magnification);
                    new_pinch_zoom.set_zoom(new_factor, center);
                },
                ScrollZoomEvent::Scroll(scroll_event_info) => {
                    let combined_event = match combined_scroll_event.as_mut() {
                        None => {
                            combined_scroll_event = Some(scroll_event_info);
                            continue;
                        },
                        Some(combined_event) => combined_event,
                    };

                    match (combined_event.scroll, scroll_event_info.scroll) {
                        (Scroll::Delta(old_delta), Scroll::Delta(new_delta)) => {
                            let old_delta =
                                old_delta.as_device_vector(device_pixels_per_page_pixel);
                            let new_delta =
                                new_delta.as_device_vector(device_pixels_per_page_pixel);
                            combined_event.scroll = Scroll::Delta((old_delta + new_delta).into());
                        },
                        (Scroll::Start, _) | (Scroll::End, _) => {
                            // Once we see Start or End, we shouldn't process any more events.
                            break;
                        },
                        (_, Scroll::Start) | (_, Scroll::End) => {
                            // If this is an event which is scrolling to the start or end of the page,
                            // disregard other pending events and exit the loop.
                            *combined_event = scroll_event_info;
                            break;
                        },
                    }
                },
            }
        }

        // When zoomed in via pinch zoom, first try to move the center of the zoom and use the rest
        // of the delta for scrolling. This allows moving the zoomed into viewport around in the
        // unzoomed viewport before actually scrolling the underlying layers.
        if let Some(combined_scroll_event) = combined_scroll_event.as_mut() {
            new_pinch_zoom.pan(
                &mut combined_scroll_event.scroll,
                self.device_pixels_per_page_pixel(),
            )
        }

        let scroll_result = combined_scroll_event.and_then(|combined_event| {
            self.scroll_node_at_device_point(
                render_api,
                combined_event.point.to_f32(),
                combined_event.scroll,
                combined_event.scroll_type,
            )
        });
        if let Some(ref scroll_result) = scroll_result {
            self.send_scroll_positions_to_layout_for_pipeline(
                scroll_result.hit_test_result.pipeline_id,
                scroll_result.external_scroll_id,
            );
        } else {
            self.touch_handler.stop_fling_if_needed();
        }

        // Additionally notify pinch zoom update to the script.
        let pinch_zoom_result = self.set_pinch_zoom(new_pinch_zoom);
        if pinch_zoom_result == PinchZoomResult::DidPinchZoom {
            self.send_pinch_zoom_infos_to_script();
            // Pinch zoom changes the viewport transform without touching the pipeline, so no reflow
            // will occur. Notify the embedding layer so it can refresh the accessibility root node,
            // whose transform scales by the pinch zoom.
            self.webview.notify_viewport_updated();
        }

        scroll_results.extend(scroll_result);
        (pinch_zoom_result, scroll_results)
    }

    /// Perform a hit test at the given [`DevicePoint`] and apply the [`Scroll`]
    /// scrolling to the applicable scroll node under that point. If a scroll was
    /// performed, returns the hit test result contains [`PipelineId`] of the node
    /// scrolled, the id, and the final scroll delta.
    fn scroll_node_at_device_point(
        &mut self,
        render_api: &Api,
        cursor: DevicePoint,
        scroll: Scroll,
        scroll_type: ScrollType,
    ) -> Option<ScrollResult> {
        let scroll_location = match scroll {
            Scroll::Delta(delta) => {
                let device_pixels_per_page = self.device_pixels_per_page_pixel();
                let calculate_delta =
                    delta.as_device_vector(device_pixels_per_page) / device_pixels_per_page;
                ScrollLocation::Delta(calculate_delta.cast_unit())
            },
            Scroll::Start => ScrollLocation::Start,
            Scroll::End => ScrollLocation::End,
        };

        let hit_test_results: Vec<_> = self
            .touch_handler
            .get_hit_test_result_cache_value()
            .map(|result| vec![result])
            .unwrap_or_else(|| self.hit_test(render_api, cursor));

        // Iterate through all hit test results, processing only the first node of each pipeline.
        // This is needed to propagate the scroll events from a pipeline representing an iframe to
        // its ancestor pipelines.
        let mut previous_pipeline_id = None;
        for hit_test_result in hit_test_results {
            // Sanderling: a frame that lies behind what the mouse is over does not scroll.
            if previous_pipeline_id.is_some_and(|inner| {
                !self.is_same_or_ancestor(hit_test_result.pipeline_id, inner)
            }) {
                continue;
            }
            let pipeline_details = self.pipelines.get_mut(&hit_test_result.pipeline_id)?;
            if previous_pipeline_id.replace(hit_test_result.pipeline_id) !=
                Some(hit_test_result.pipeline_id)
            {
                let scroll_result = pipeline_details.scroll_tree.scroll_node_or_ancestor(
                    hit_test_result.external_scroll_id,
                    scroll_location,
                    scroll_type,
                );
                if let Some((external_scroll_id, offset)) = scroll_result {
                    // We would like to cache the hit test for the node that that actually scrolls
                    // while panning, which we don't know until right now (as some nodes
                    // might be at the end of their scroll area). In particular, directionality of
                    // scroll matters. That's why this is done here and not as soon as the touch
                    // starts.
                    self.touch_handler.set_hit_test_result_cache_value(
                        hit_test_result.clone(),
                        self.device_pixels_per_page_pixel(),
                    );
                    return Some(ScrollResult {
                        hit_test_result,
                        external_scroll_id,
                        offset,
                    });
                }
            }
        }
        None
    }

    /// Scroll the viewport (root pipeline, root scroll node) of this WebView, but first
    /// attempting to pan the pinch zoom viewport. This is called when processing
    /// key-based scrolling from script.
    pub(crate) fn scroll_viewport_by_delta(
        &mut self,
        delta: LayoutVector2D,
    ) -> (PinchZoomResult, Vec<ScrollResult>) {
        let device_pixels_per_page_pixel = self.device_pixels_per_page_pixel();
        let delta_in_device_pixels = delta.cast_unit() * device_pixels_per_page_pixel;
        if !self.is_pinch_zoomed() &&
            let Some(root_pipeline_id) = self.root_pipeline_id
        {
            let hit_test_result = root_hit_test_result(root_pipeline_id);
            let target = Target {
                external_scroll_id: hit_test_result.external_scroll_id,
                hit_test_result,
            };
            // This is not a point where the mouse can be.
            let point = DevicePoint::new(-1.0, -1.0);
            self.glide.add(delta_in_device_pixels, point, Some(target));
            return (PinchZoomResult::DidNotPinchZoom, vec![]);
        }
        let remaining = self.pinch_zoom.pan_with_device_scroll(
            Scroll::Delta(delta_in_device_pixels.into()),
            device_pixels_per_page_pixel,
        );

        let pinch_zoom_result = match remaining == delta_in_device_pixels {
            true => PinchZoomResult::DidNotPinchZoom,
            false => PinchZoomResult::DidPinchZoom,
        };
        if remaining == Vector2D::zero() {
            return (pinch_zoom_result, vec![]);
        }

        let Some(root_pipeline_id) = self.root_pipeline_id else {
            return (pinch_zoom_result, vec![]);
        };
        let Some(root_pipeline) = self.pipelines.get_mut(&root_pipeline_id) else {
            return (pinch_zoom_result, vec![]);
        };

        let remaining = remaining / device_pixels_per_page_pixel;
        let Some((external_scroll_id, offset)) = root_pipeline.scroll_tree.scroll_node_or_ancestor(
            ExternalScrollId(0, root_pipeline_id.into()),
            ScrollLocation::Delta(remaining.cast_unit()),
            // These are initiated only by keyboard events currently.
            ScrollType::InputEvents,
        ) else {
            return (pinch_zoom_result, vec![]);
        };

        let hit_test_result = root_hit_test_result(root_pipeline_id);

        self.send_scroll_positions_to_layout_for_pipeline(root_pipeline_id, external_scroll_id);

        if pinch_zoom_result == PinchZoomResult::DidPinchZoom {
            self.send_pinch_zoom_infos_to_script();
        }

        let scroll_result = ScrollResult {
            hit_test_result,
            external_scroll_id,
            offset,
        };
        (pinch_zoom_result, vec![scroll_result])
    }

    /// Send [`PinchZoom`] update to the script's root pipeline.
    fn send_pinch_zoom_infos_to_script(&self) {
        // Pinch-zoom is applicable only to the root pipeline.
        let Some(pipeline_id) = self.root_pipeline_id else {
            return;
        };

        let pinch_zoom_infos = self.pinch_zoom.get_pinch_zoom_infos_for_script(
            self.device_pixels_per_page_pixel_not_including_pinch_zoom(),
        );

        let _ = self.embedder_to_constellation_sender.send(
            EmbedderToConstellationMessage::UpdatePinchZoomInfos(pipeline_id, pinch_zoom_infos),
        );
    }

    pub(crate) fn pinch_zoom(&self) -> PinchZoom {
        self.pinch_zoom
    }

    fn set_pinch_zoom(&mut self, requested_pinch_zoom: PinchZoom) -> PinchZoomResult {
        if requested_pinch_zoom == self.pinch_zoom {
            return PinchZoomResult::DidNotPinchZoom;
        }

        self.pinch_zoom = requested_pinch_zoom;
        PinchZoomResult::DidPinchZoom
    }

    pub(crate) fn pinch_zoom_property_binding_key(&self) -> PropertyBindingKey<LayoutTransform> {
        self.pinch_zoom_property_binding_key
    }

    /// Set the page zoom for this renderer, returning `true` if the value actually changed.
    pub(crate) fn set_page_zoom(
        &mut self,
        new_page_zoom: Scale<f32, CSSPixel, DeviceIndependentPixel>,
    ) -> bool {
        let new_page_zoom = new_page_zoom.clamp(MIN_PAGE_ZOOM, MAX_PAGE_ZOOM);
        let old_zoom = std::mem::replace(&mut self.page_zoom, new_page_zoom);
        if old_zoom == self.page_zoom {
            return false;
        }
        self.send_window_size_message();
        true
    }

    /// The scale to use when displaying this [`WebViewRenderer`] in WebRender
    /// including both viewport scale (page zoom and hidpi scale) as well as any
    /// pinch zoom applied. This is based on the latest display list received,
    /// as page zoom changes are applied asynchronously and the rendered view
    /// should reflect the latest display list.
    pub(crate) fn device_pixels_per_page_pixel(&self) -> Scale<f32, CSSPixel, DevicePixel> {
        let viewport_scale = self
            .root_pipeline_id
            .and_then(|pipeline_id| self.pipelines.get(&pipeline_id))
            .and_then(|pipeline| pipeline.viewport_scale)
            .unwrap_or_else(|| self.page_zoom * self.hidpi_scale_factor);
        viewport_scale * self.pinch_zoom.zoom_factor()
    }

    /// The current viewport scale (hidpi scale and page zoom and not pinch
    /// zoom) based on the current setting of the WebView. Note that this may
    /// not be the rendered viewport zoom as that is based on the latest display
    /// list and zoom changes are applied asynchronously.
    pub(crate) fn device_pixels_per_page_pixel_not_including_pinch_zoom(
        &self,
    ) -> Scale<f32, CSSPixel, DevicePixel> {
        self.page_zoom * self.hidpi_scale_factor
    }

    /// Adjust the pinch zoom of the [`WebView`] by the given zoom delta.
    pub(crate) fn adjust_pinch_zoom(&mut self, magnification: f32, center: DevicePoint) {
        if magnification == 1.0 {
            return;
        }

        self.pending_scroll_zoom_events
            .push(ScrollZoomEvent::PinchZoom(magnification, center));
    }

    fn send_window_size_message(&self) {
        // The device pixel ratio used by the style system should include the scale from page pixels
        // to device pixels, but not including any pinch zoom.
        let device_pixel_ratio = self.device_pixels_per_page_pixel_not_including_pinch_zoom();
        // From <https://www.w3.org/TR/css-viewport-1/#actual-viewport>:
        // This is the viewport you get after processing the viewport <meta> tag.
        let layout_viewport = self.rect.size().to_f32() /
            (device_pixel_ratio * Scale::new(self.viewport_description.initial_scale.get()));
        let _ = self.embedder_to_constellation_sender.send(
            EmbedderToConstellationMessage::ChangeViewportDetails(
                self.id,
                ViewportDetails {
                    hidpi_scale_factor: device_pixel_ratio,
                    size: layout_viewport,
                    device_size: self.screen_size,
                    is_paper: self.is_paper,
                },
                WindowSizeType::Resize,
            ),
        );
    }

    /// Set the `hidpi_scale_factor` for this renderer, returning `true` if the value actually changed.
    pub(crate) fn set_hidpi_scale_factor(
        &mut self,
        new_scale: Scale<f32, DeviceIndependentPixel, DevicePixel>,
    ) -> bool {
        let old_scale_factor = std::mem::replace(&mut self.hidpi_scale_factor, new_scale);
        if self.hidpi_scale_factor == old_scale_factor {
            return false;
        }

        self.send_window_size_message();
        true
    }

    /// Set the `screen_size` for this renderer, returning `true` if the value actually changed.
    pub(crate) fn set_screen_size(&mut self, new_size: Size2D<f32, DevicePixel>) -> bool {
        if self.screen_size == new_size {
            return false;
        }
        self.screen_size = new_size;

        self.send_window_size_message();
        true
    }

    /// Set the `rect` for this renderer, returning `true` if the value actually changed.
    pub(crate) fn set_rect(&mut self, new_rect: DeviceRect) -> bool {
        let old_rect = std::mem::replace(&mut self.rect, new_rect);
        if old_rect.size() != self.rect.size() {
            self.send_window_size_message();
            self.pinch_zoom.resize_unscaled_viewport(new_rect);
            self.send_pinch_zoom_infos_to_script();
        }
        old_rect != self.rect
    }

    pub fn set_viewport_description(&mut self, viewport_description: ViewportDescription) {
        self.viewport_description = viewport_description;
        self.send_window_size_message();
        self.adjust_pinch_zoom(
            self.viewport_description.initial_scale.get(),
            DevicePoint::origin(),
        );
    }

    pub(crate) fn scroll_trees_memory_usage(
        &self,
        ops: &mut malloc_size_of::MallocSizeOfOps,
    ) -> usize {
        self.pipelines
            .values()
            .map(|pipeline| pipeline.scroll_tree.size_of(ops))
            .sum::<usize>()
    }

    pub(crate) fn notify_input_event_handled(
        &mut self,
        repaint_reason: &Cell<RepaintReason>,
        id: InputEventId,
        result: InputEventResult,
    ) {
        if let Some(pending_touch_input_event) =
            self.touch_handler.take_pending_touch_input_event(id)
        {
            self.on_touch_event_processed(pending_touch_input_event, result);
            self.touch_handler
                .add_touch_move_refresh_observer_if_necessary(
                    self.refresh_driver.clone(),
                    repaint_reason,
                );
        }

        if let Some(wheel_event) = self.pending_wheel_events.remove(&id) &&
            !result.contains(InputEventResult::DefaultPrevented)
        {
            self.scroll_with_wheel(wheel_event);
        }
    }

    fn scroll_with_wheel(&mut self, wheel_event: WheelEvent) {
        // A scroll delta for a wheel event is the inverse of the wheel delta.
        let scroll_delta =
            DeviceVector2D::new(-wheel_event.delta.x as f32, -wheel_event.delta.y as f32);
        // Touchpads send many small steps, which are smooth already.
        if wheel_event.delta.mode == WheelMode::DeltaPixel || self.is_pinch_zoomed() {
            self.glide.stop();
            self.notify_scroll_event(Scroll::Delta(scroll_delta.into()), wheel_event.point);
        } else {
            let point = wheel_event
                .point
                .as_device_point(self.device_pixels_per_page_pixel());
            self.glide.add(scroll_delta, point, None);
        }
    }

    /// Panning has to come before scrolling then, which a [`Glide`] does not do.
    fn is_pinch_zoomed(&self) -> bool {
        self.pinch_zoom.zoom_factor().0 != 1.0
    }

    /// Scrolls by the next step of the [`Glide`].
    fn continue_glide(&mut self, render_api: &Api) -> Option<ScrollResult> {
        let step = self.glide.step(Instant::now())?;
        let result = match self.glide.target.clone() {
            Some(target) => self.scroll_target(target, step),
            None => self.scroll_node_at_device_point(
                render_api,
                self.glide.point,
                Scroll::Delta(step.into()),
                ScrollType::InputEvents,
            ),
        };
        match &result {
            Some(result) => {
                self.glide.target = Some(Target {
                    hit_test_result: result.hit_test_result.clone(),
                    external_scroll_id: result.external_scroll_id,
                });
                self.send_scroll_positions_to_layout_for_pipeline(
                    result.hit_test_result.pipeline_id,
                    result.external_scroll_id,
                );
            },
            // It has reached the end.
            None => self.glide.stop(),
        }
        result
    }

    fn scroll_target(&mut self, target: Target, delta: DeviceVector2D) -> Option<ScrollResult> {
        let delta = delta / self.device_pixels_per_page_pixel();
        let Target {
            hit_test_result,
            external_scroll_id,
        } = target;
        let scroll_tree = &mut self
            .pipelines
            .get_mut(&hit_test_result.pipeline_id)?
            .scroll_tree;
        let offset = scroll_tree.scroll_offset(external_scroll_id)? + delta.cast_unit();
        let offset = scroll_tree.set_scroll_offset_for_node_with_external_scroll_id(
            external_scroll_id,
            offset,
            ScrollType::InputEvents,
        )?;
        Some(ScrollResult {
            hit_test_result,
            external_scroll_id,
            offset,
        })
    }

    /// Makes sure that a [`Glide`] goes on with the next frame. Call this after painting, because
    /// before that it would delay the paint.
    pub(crate) fn observe_frames_for_glide(&mut self) {
        if self.glide.is_moving() && !self.glide.is_observing {
            self.glide.is_observing = true;
            self.glide.request_step();
            self.refresh_driver.add_observer(Rc::new(GlideObserver {
                webview_id: self.id,
            }));
        }
    }

    /// Get the transform from page to device pixels of this [`WebViewRenderer`]
    /// incorporating the device pixel ratio, page zoom, and pinch zoom.
    pub(crate) fn root_transform(&self) -> LayoutTransform {
        let pinch_zoom_transform = self.pinch_zoom.transform().to_untyped();
        let device_pixels_per_page_pixel_not_including_pinch_zoom = self
            .device_pixels_per_page_pixel_not_including_pinch_zoom()
            .get();

        LayoutTransform::scale(
            device_pixels_per_page_pixel_not_including_pinch_zoom,
            device_pixels_per_page_pixel_not_including_pinch_zoom,
            1.0,
        )
        .then(&LayoutTransform::from_untyped(
            &pinch_zoom_transform.to_3d(),
        ))
    }

    /// Sanderling: whether a page is `inner` itself or one that `inner` is a frame of.
    fn is_same_or_ancestor(&self, pipeline_id: PipelineId, inner: PipelineId) -> bool {
        let parent = |id: &PipelineId| self.pipelines.get(id)?.parent_pipeline_id;
        std::iter::successors(Some(inner), parent).any(|id| id == pipeline_id)
    }

    /// If the pipeline is in the current frame tree, find its parent [`PipelineId`] and
    /// [`PipelineDetails`]. If it is not in the current frame tree return `None`.
    pub(crate) fn parent_pipeline(
        &self,
        pipeline_id: PipelineId,
    ) -> Option<(PipelineId, &PipelineDetails)> {
        let parent_id = self.pipelines.get(&pipeline_id)?.parent_pipeline_id?;
        let parent = self.pipelines.get(&parent_id)?;
        parent
            .children
            .contains(&pipeline_id)
            .then_some((parent_id, parent))
    }

    /// Map a rectangle in pipeline viewport coordinates in the pipeline specified by the given
    /// [`PipelineId`] into device coordinates relative to the WebView origin.
    pub(crate) fn map_rect_to_device_pixel(
        &self,
        mut pipeline_id: PipelineId,
        rect: Rect<Au, CSSPixel>,
    ) -> DeviceRect {
        let mut transform = FastLayoutTransform::identity();
        while Some(pipeline_id) != self.root_pipeline_id {
            let Some((parent_pipeline_id, parent_details)) = self.parent_pipeline(pipeline_id)
            else {
                break;
            };
            let Some((iframe_spatial_node, iframe_rect)) =
                parent_details.iframes.get(&(pipeline_id.into()))
            else {
                break;
            };

            let pipeline_transform = &parent_details
                .scroll_tree
                .cumulative_node_to_root_transform(*iframe_spatial_node);
            transform = transform
                .then_translate(iframe_rect.top_left().to_vector())
                .then(pipeline_transform);

            pipeline_id = parent_pipeline_id;
        }

        let transform = transform.to_transform().then(&self.root_transform());
        let rect = transform
            .outer_transformed_rect(&au_rect_to_f32_rect(rect.cast_unit()))
            .unwrap_or_default()
            .to_box2d()
            .cast_unit();
        let webview_max_point = DevicePoint::zero() + self.rect.size().to_vector();
        Box2D::new(
            rect.min.clamp(DevicePoint::zero(), webview_max_point),
            rect.max.clamp(DevicePoint::zero(), webview_max_point),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnknownWebView(pub WebViewId);
