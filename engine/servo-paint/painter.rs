/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, LazyCell};
use std::collections::hash_map::Entry;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use dpi::PhysicalSize;
use embedder_traits::{
    EventLoopWaker, InputEvent, InputEventAndId, InputEventId, InputEventResult,
    PaintHitTestResult, ScreenshotCaptureError, Scroll, ViewportDetails, WebViewPoint, WebViewRect,
    opacities,
};
use euclid::{Point2D, Rect, Scale, Size2D};
use gleam::gl::RENDERER;
use image::RgbaImage;
use log::{debug, error, info, warn};
use media::WindowGLContext;
use paint_api::display_list::{
    PaintDisplayListInfo, PaintTimingInfo, PaintTimingReport, ScrollType,
};
use paint_api::rendering_context::RenderingContext;
use paint_api::viewport_description::ViewportDescription;
use paint_api::{
    ImageUpdate, PaintProxy, PipelineExitSource, SendableFrameTree, SerializableDisplayListPayload,
    SerializableImageData, SharedImages, VisibleArea, WebRenderExternalImageHandlers,
    WebRenderExternalImageIdManager, WebRenderImageHandlerType, WebViewTrait,
};
use profile_traits::time::{ProfilerCategory, ProfilerChan};
use profile_traits::time_profile;
use rustc_hash::{FxHashMap, FxHashSet};
use servo_base::Epoch;
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_base::id::{PainterId, PipelineId, WebViewId};
use servo_base::threadboost::{BoostAffinity, ThreadPriority};
use servo_config::{opts, pref};
use servo_constellation_traits::{EmbedderToConstellationMessage, PaintMetricEvent};
use servo_geometry::DeviceIndependentPixel;
use smallvec::SmallVec;
use style_traits::CSSPixel;
use webrender::{
    AddFont, MemoryReport, ONE_TIME_USAGE_HINT, RenderApiSender,
    RenderBackendHooks, ResourceUpdate, SceneBuilderHooks, ShaderPrecacheFlags, Transaction,
    UploadMethod,
};
use webrender_api::units::{
    DevicePixel, DevicePoint, LayoutPoint, LayoutRect, LayoutSize, LayoutVector2D, WorldPoint,
};
use webrender_api::{
    self, BuiltDisplayList, BuiltDisplayListDescriptor, Checkpoint, ColorF, DirtyRect,
    DisplayListPayload, DocumentId, DynamicProperties, Epoch as WebRenderEpoch,
    ExternalImageId, ExternalScrollId, FontInstanceFlags, FontInstanceKey,
    FontInstanceOptions, FontInstancePlatformOptions, FontKey, FontVariation, ImageData,
    ImageDescriptor, ImageKey, NativeFontHandle, NotificationHandler, NotificationRequest,
    PipelineId as WebRenderPipelineId, PropertyBinding, PropertyBindingKey, PropertyValue,
    ReferenceFrameKind, RenderReasons, SampledScrollOffset, SnapshotImageKey, SpaceAndClipInfo, SpatialId,
    TransformStyle,
};
use wr_malloc_size_of::MallocSizeOfOps;

use crate::Paint;
use crate::apart::{Api, Link, Orders};
use crate::paint::{RepaintReason, WebRenderDebugOption};
use crate::refresh_driver::{
    AnimationRefreshDriverObserver, BaseRefreshDriver, TimerRefreshDriver,
};
use crate::render_notifier::RenderNotifier;
use crate::screenshot::ScreenshotTaker;
use crate::slow_steps;
use crate::web_content_animation::WebContentAnimator;
#[cfg(feature = "webgl")]
use crate::webrender_external_images::{SharedImporter, WebGLExternalImages};
use crate::webview_renderer::{
    COMPLETION_LIMIT, HOLDING_LIMIT, PICTURES_LIMIT, PinchZoomResult, ScrollResult, UnknownWebView,
    WebViewRenderer,
};

/// A [`Painter`] is responsible for all of the painting to a particular [`RenderingContext`].
/// This holds all of the WebRender specific data structures and state necessary for painting
/// and handling events that happen to `WebView`s that use a particular [`RenderingContext`].
/// Notable is that a [`Painter`] might be responsible for painting more than a single
/// [`WebView`] as long as they share the same [`RenderingContext`].
///
/// Each [`Painter`] also has its own [`RefreshDriver`] as well, which may be shared with
/// other [`Painter`]s. It's up to the embedder to decide which [`RefreshDriver`]s are associated
/// Sanderling: smaller images of page processes are copied. See `pixels::ImageBytes`.
const SMALLEST_SHARED_IMAGE: usize = 64 * 1024;

/// Whether `length` bytes hold every pixel that WebRender would read.
fn has_all_pixels(descriptor: &ImageDescriptor, length: usize) -> bool {
    let size = descriptor.size;
    let bytes_per_row = size.width as i64 * descriptor.format.bytes_per_pixel() as i64;
    let stride = descriptor.stride.map_or(bytes_per_row, i64::from);
    if size.width < 0 || size.height < 0 || descriptor.offset < 0 || stride < bytes_per_row {
        return false;
    }
    if size.is_empty() {
        return true;
    }
    let rows = stride.checked_mul(size.height as i64 - 1);
    rows.and_then(|rows| rows.checked_add(bytes_per_row + descriptor.offset as i64))
        .is_some_and(|needed| needed <= length as i64)
}

struct ReleaseSharedImage {
    id: ExternalImageId,
    shared_images: SharedImages,
    id_manager: WebRenderExternalImageIdManager,
    orders: Option<Orders>,
}

impl NotificationHandler for ReleaseSharedImage {
    fn notify(&self, _: Checkpoint) {
        self.shared_images.remove(&self.id);
        self.id_manager.clone().remove(&self.id);
        if let Some(orders) = &self.orders {
            orders.forget_image(self.id);
        }
    }
}

/// Added for Sanderling: notes that WebRender has built a frame.
struct FrameBuilt(Arc<AtomicBool>);

impl NotificationHandler for FrameBuilt {
    fn notify(&self, _: Checkpoint) {
        self.0.store(true, Ordering::Release);
    }
}

/// with a particular [`RenderingContext`].
pub(crate) struct Painter {
    /// The [`RenderingContext`] instance that webrender targets, which is the viewport.
    pub(crate) rendering_context: Rc<dyn RenderingContext>,

    /// Sanderling: [`RenderingContext::left`] as WebRender knows it.
    left: i32,

    /// The ID of this painter.
    pub(crate) painter_id: PainterId,

    /// Sanderling: other painters with which pages here have started. This one has the fonts of
    /// those too, see `moving`.
    pub(crate) fonts_of: FxHashSet<PainterId>,

    /// Our [`WebViewRenderer`]s, one for every `WebView`.
    pub(crate) webview_renderers: FxHashMap<WebViewId, WebViewRenderer>,

    /// Tracks whether or not the view needs to be repainted.
    pub(crate) needs_repaint: Cell<RepaintReason>,

    /// The number of frames pending to receive from WebRender.
    pub(crate) pending_frames: Cell<usize>,

    /// Sanderling: how many frames WebRender was asked for.
    asked_frames: Cell<u64>,

    /// Sanderling: why another frame is due that was not asked for, as enough were pending.
    late_frame: Cell<Option<RenderReasons>>,

    /// Sanderling: when WebRender last had a frame ready or was asked for one while it had none
    /// to make.
    last_frame_progress: Cell<Instant>,

    /// The [`BaseRefreshDriver`] which manages the painting of `WebView`s during animations.
    pub(crate) refresh_driver: Rc<BaseRefreshDriver>,

    /// Changed for Sanderling: for waking up when a page has been held for too long.
    timer_refresh_driver: Rc<TimerRefreshDriver>,
    event_loop_waker: Box<dyn EventLoopWaker>,

    /// A [`RefreshDriverObserver`] for WebView content animations.
    pub(crate) animation_refresh_driver_observer: Rc<AnimationRefreshDriverObserver>,

    /// The WebRender [`RenderApi`] interface used to communicate with WebRender.
    pub(crate) webrender_api: Api,

    /// The active webrender document.
    pub(crate) webrender_document: DocumentId,

    /// The webrender renderer.
    pub(crate) webrender_renderer: Option<webrender::Renderer>,

    /// Sanderling: for WebRender here, if no other process can draw.
    handlers_for_later: Option<Box<WebRenderExternalImageHandlers>>,

    /// Sanderling: how often the process that draws has ended on its own.
    drawing_crashes: u32,

    /// Added for Sanderling: what OpenGL has of WebGL's pictures.
    #[cfg(feature = "webgl")]
    webgl_importer: SharedImporter,

    /// Whether the renderer still has to delete the textures of [`Self::release_memory`].
    is_releasing_memory: Cell<bool>,

    /// Whether WebRender has built the frame that [`Self::release_memory`] asks for. Until then the
    /// renderer must not hear of the release, or it has nothing to show.
    is_frame_after_release_built: Arc<AtomicBool>,
    /// Added for Sanderling: whether the user will see pages here. See [`Self::warm_up`].
    pub(crate) wants_warm_up: bool,
    /// For an opt-in offscreen context, stop deferring permanently on first capture.
    defer_composite: bool,

    /// The GL bindings for webrender
    webrender_gl: Rc<dyn gleam::gl::Gl>,

    /// The last position in the rendered view that the mouse moved over. This becomes `None`
    /// when the mouse leaves the rendered view.
    pub(crate) last_mouse_move_position: Option<DevicePoint>,

    /// Sanderling: when a timer wakes us to scroll on for a mouse held beside a thumb.
    next_bar_step: Option<Instant>,

    /// A [`ScreenshotTaker`] responsible for handling all screenshot requests.
    pub(crate) screenshot_taker: ScreenshotTaker,

    /// A [`FrameRequestDelayer`] which is used to wait for canvas image updates to
    /// arrive before requesting a new frame, as these happen asynchronously with
    /// `ScriptThread` display list construction.
    pub(crate) frame_delayer: FrameDelayer,

    /// Sanderling: animations should get their next frame as soon as it is time, without waiting
    /// for something to be painted.
    wants_early_tick: Cell<bool>,

    /// Sanderling: whether something new has been painted since animations last got a frame.
    has_painted_in_frame: Cell<bool>,

    /// The channel on which messages can be sent to the constellation.
    embedder_to_constellation_sender: Sender<EmbedderToConstellationMessage>,

    /// A cache that stores data for all animating images uploaded to WebRender. This is used
    /// for animated images, which only need to update their offset in the data. Changed for
    /// Sanderling: with the size of the data.
    pub(crate) animation_image_cache: FxHashMap<ImageKey, (ImageData, usize)>,

    /// Sanderling: images whose memory belongs to a page process as well.
    pub(crate) shared_images: SharedImages,

    /// Sanderling: which of [`Self::shared_images`] each image uses now.
    pub(crate) shared_image_ids: FxHashMap<ImageKey, ExternalImageId>,

    pub(crate) external_image_id_manager: WebRenderExternalImageIdManager,

    /// A [`WebContentAnimator`] used to manage web content-derived animations. Currently this only
    /// manages blinking caret animations.
    pub(crate) web_content_animator: WebContentAnimator,

    /// A counter used to generate new property binding keys for [`WebView`]s.
    property_binding_key_counter: Cell<u64>,
}

impl Drop for Painter {
    fn drop(&mut self) {
        if let Err(error) = self.rendering_context.make_current() {
            error!("Failed to make the rendering context current: {error:?}");
        }

        self.webrender_api.stop();

        if let Some(renderer) = self.webrender_renderer.take() {
            renderer.deinit();
        }

        // Added for Sanderling: a pop-up's context shares its objects with the window's, so what
        // this painter made of the pictures of canvases would stay until the window closes.
        #[cfg(feature = "webgl")]
        if let Some(importer) = &mut *self.webgl_importer.borrow_mut() {
            importer.clear();
        }
    }
}

impl Painter {
    pub(crate) fn new(rendering_context: Rc<dyn RenderingContext>, paint: &Paint) -> Self {
        let webrender_gl = rendering_context.gleam_gl_api();

        // Make sure the gl context is made current.
        if let Err(err) = rendering_context.make_current() {
            warn!("Failed to make the rendering context current: {:?}", err);
        }
        debug_assert_eq!(webrender_gl.get_error(), gleam::gl::NO_ERROR,);

        let id_manager = paint.webrender_external_image_id_manager();
        let shared_images = SharedImages::default();
        let mut external_image_handlers = Box::new(WebRenderExternalImageHandlers::new(
            id_manager,
            shared_images.clone(),
        ));

        // Set WebRender external image handler for WebGL textures.
        #[cfg(feature = "webgl")]
        let webgl_importer = SharedImporter::default();
        #[cfg(feature = "webgl")]
        {
            let context = rendering_context.clone();
            let make_importer = move || {
                sanderling_picture::Importer::new(context.glow_gl_api(), &|name| {
                    context.get_proc_address(name)
                })
            };
            let image_handler = Box::new(WebGLExternalImages::new(
                Box::new(make_importer),
                paint.webgl_paint.fronts.clone(),
                webgl_importer.clone(),
            ));
            external_image_handlers.set_handler(image_handler, WebRenderImageHandlerType::WebGl);
        }

        WindowGLContext::initialize_image_handler(&mut external_image_handlers);

        let embedder_to_constellation_sender = paint.embedder_to_constellation_sender.clone();
        let timer_refresh_driver = LazyCell::default();
        let refresh_driver = Rc::new(BaseRefreshDriver::new(
            paint.event_loop_waker.clone_box(),
            rendering_context.refresh_driver(),
            &timer_refresh_driver,
        ));
        let animation_refresh_driver_observer = Rc::new(AnimationRefreshDriverObserver::new(
            embedder_to_constellation_sender.clone(),
        ));

        rendering_context.prepare_for_rendering();
        let painter_id = PainterId::next();
        let size = rendering_context.size2d().to_i32();
        let apart = paint.start_drawing.and_then(|start| {
            let fronts = paint.webgl_paint.fronts.clone();
            Link::new(start, painter_id, paint.paint_proxy.clone(), size.cast_unit(), fronts)
        });
        let mut handlers_for_later = None;
        let (webrender_api, webrender_document, webrender_renderer) = match apart {
            Some((link, document)) => {
                handlers_for_later = Some(external_image_handlers);
                (Api::Apart(link), document, None)
            },
            None => {
                let (api, document, renderer) = start_here(
                    painter_id,
                    paint.paint_proxy.clone(),
                    webrender_gl.clone(),
                    size,
                    external_image_handlers,
                );
                (api, document, Some(renderer))
            },
        };

        let gl_renderer = webrender_gl.get_string(gleam::gl::RENDERER);
        let gl_version = webrender_gl.get_string(gleam::gl::VERSION);
        info!("Running on {gl_renderer} with OpenGL version {gl_version}");

        let mut painter = Painter {
            painter_id,
            embedder_to_constellation_sender,
            fonts_of: Default::default(),
            webview_renderers: Default::default(),
            defer_composite: rendering_context.defer_composite() && webrender_renderer.is_some(),
            rendering_context,
            left: 0,
            needs_repaint: Cell::default(),
            #[cfg(feature = "webgl")]
            webgl_importer,
            is_releasing_memory: Cell::default(),
            is_frame_after_release_built: Default::default(),
            wants_warm_up: false,
            pending_frames: Default::default(),
            asked_frames: Default::default(),
            late_frame: Default::default(),
            last_frame_progress: Cell::new(Instant::now()),
            screenshot_taker: Default::default(),
            refresh_driver,
            timer_refresh_driver: (*timer_refresh_driver).clone(),
            event_loop_waker: paint.event_loop_waker.clone_box(),
            animation_refresh_driver_observer,
            webrender_renderer,
            handlers_for_later,
            drawing_crashes: 0,
            webrender_api,
            webrender_document,
            webrender_gl,
            last_mouse_move_position: None,
            next_bar_step: None,
            frame_delayer: Default::default(),
            wants_early_tick: Default::default(),
            has_painted_in_frame: Default::default(),
            animation_image_cache: FxHashMap::default(),
            shared_images,
            shared_image_ids: FxHashMap::default(),
            external_image_id_manager: paint.webrender_external_image_id_manager(),
            web_content_animator: WebContentAnimator::new(
                paint.event_loop_waker.clone_box(),
                (*timer_refresh_driver).clone(),
            ),
            property_binding_key_counter: Default::default(),
        };
        if !painter.defer_composite {
            painter.rendering_context.ensure_full_surface();
            painter.assert_gl_framebuffer_complete();
            painter.clear_background();
        }
        painter.update_document_view();
        painter
    }

    pub(crate) fn generate_property_binding_key<T>(&self) -> PropertyBindingKey<T> {
        let value = self.property_binding_key_counter.get();
        self.property_binding_key_counter
            .update(|counter| counter + 1);
        PropertyBindingKey::<T>::new(value)
    }

    pub(crate) fn perform_updates(&mut self) {
        // First, because what scrolls takes its next step below.
        self.tick_early();

        let mut transaction = Transaction::new();
        let mut is_new_page = false;
        for webview_renderer in self.webview_renderers.values_mut() {
            is_new_page |= webview_renderer.let_go_of_held_page(&mut transaction);
        }
        if is_new_page {
            // Before the transaction, which can remove what still shows.
            self.send_root_pipeline_display_list();
            self.send_transaction(transaction);
            self.screenshot_taker
                .prepare_screenshot_requests_for_render(self);
        }
        self.let_go_of_held_frames();

        let mut need_zoom = false;
        let scroll_offset_updates: Vec<_> = self
            .webview_renderers
            .values_mut()
            .flat_map(|webview_renderer| {
                let (zoom, scroll_results) = webview_renderer
                    .process_pending_scroll_and_pinch_zoom_events(&self.webrender_api);
                need_zoom = need_zoom || (zoom == PinchZoomResult::DidPinchZoom);
                scroll_results
            })
            .collect();

        let mut dynamic_properties_updated =
            self.web_content_animator.update(&self.webview_renderers) || need_zoom;
        // Sanderling: bars look different below the mouse.
        for webview_renderer in self.webview_renderers.values_mut() {
            dynamic_properties_updated |=
                std::mem::take(&mut webview_renderer.bar_mouse.needs_frame) &&
                    !webview_renderer.hidden();
        }
        self.maybe_send_scroll_and_dynamic_property_updates_transaction(
            dynamic_properties_updated,
            scroll_offset_updates,
        );
        self.keep_glides_going();
        self.wake_for_scroll_bars();
    }

    /// Sanderling: while the mouse is held beside the thumb of a scroll bar, it scrolls on.
    fn wake_for_scroll_bars(&mut self) {
        let now = Instant::now();
        let next = self
            .webview_renderers
            .values()
            .filter_map(WebViewRenderer::next_bar_step)
            .filter(|next| *next > now)
            .min();
        if next.is_some() && next != self.next_bar_step {
            let event_loop_waker = self.event_loop_waker.clone_box();
            self.timer_refresh_driver.queue_timer(
                next.map_or(Duration::ZERO, |next| next - now),
                Box::new(move || event_loop_waker.wake()),
            );
        }
        self.next_bar_step = next;
    }

    /// Frames that took the place of others and still have nothing to show are blank from now on.
    fn let_go_of_held_frames(&mut self) {
        let mut transaction = Transaction::new();
        let mut is_any_blank = false;
        for webview_renderer in self.webview_renderers.values_mut() {
            for pipeline_id in webview_renderer.let_go_of_held_frames() {
                is_any_blank = true;
                transaction
                    .set_display_list(WebRenderEpoch(0), (pipeline_id.into(), Default::default()));
            }
            if is_any_blank {
                webview_renderer.forget_unshown_pages(&mut transaction);
            }
        }
        if is_any_blank {
            self.update_transaction_with_all_scroll_offsets(&mut transaction);
            self.generate_frame(&mut transaction, RenderReasons::SCENE);
            self.send_transaction(transaction);
        }
    }

    /// Makes WebRender show one frame in place of another.
    fn show_held_frame(
        transaction: &mut Transaction,
        old: PipelineId,
        new: PipelineId,
        size: LayoutSize,
    ) {
        let new = new.into();
        let area = LayoutRect::from_size(size);
        let mut builder = webrender_api::DisplayListBuilder::new(new);
        builder.begin();
        let clip = SpaceAndClipInfo::root_scroll(new);
        builder.push_iframe(area, area, &clip, old.into(), true);
        transaction.set_display_list(WebRenderEpoch(0), builder.end());
    }

    /// A glide takes its next step when a frame is painted. A step that changes nothing that can be
    /// seen, such as a very small one, causes no paint, so ask for one, or it would never go on.
    fn keep_glides_going(&self) {
        let is_gliding = self
            .webview_renderers
            .values()
            .any(|webview_renderer| webview_renderer.glide.is_moving());
        if is_gliding && !self.has_pending_frames() && self.needs_repaint.get().is_empty() {
            self.set_needs_repaint(RepaintReason::FrameStart);
        }
    }

    #[track_caller]
    fn assert_no_gl_error(&self) {
        debug_assert_eq!(self.webrender_gl.get_error(), gleam::gl::NO_ERROR);
    }

    #[track_caller]
    fn assert_gl_framebuffer_complete(&self) {
        debug_assert_eq!(
            (
                self.webrender_gl.get_error(),
                self.webrender_gl
                    .check_frame_buffer_status(gleam::gl::FRAMEBUFFER)
            ),
            (gleam::gl::NO_ERROR, gleam::gl::FRAMEBUFFER_COMPLETE)
        );
    }

    pub(crate) fn webview_renderer(&self, webview_id: WebViewId) -> Option<&WebViewRenderer> {
        self.webview_renderers.get(&webview_id)
    }

    pub(crate) fn webview_renderer_mut(
        &mut self,
        webview_id: WebViewId,
    ) -> Option<&mut WebViewRenderer> {
        self.webview_renderers.get_mut(&webview_id)
    }

    /// Sanderling: what the last frame shows of a page.
    fn drawn_epoch(&self, pipeline_id: PipelineId) -> Option<WebRenderEpoch> {
        let (document, pipeline_id) = (self.webrender_document, pipeline_id.into());
        match (&self.webrender_api, &self.webrender_renderer) {
            (Api::Apart(link), _) => link.current_epoch(document, pipeline_id),
            (_, Some(renderer)) => renderer.current_epoch(document, pipeline_id),
            _ => None,
        }
    }

    /// Added for Sanderling: whether the last frame shows this page as it was at `epoch`, or later.
    pub(crate) fn has_drawn(&self, pipeline_id: PipelineId, epoch: Epoch) -> bool {
        self.drawn_epoch(pipeline_id)
            .is_some_and(|current| WebRenderEpoch::from(epoch) <= current)
    }

    /// Whether or not the renderer is waiting on a frame, either because it has been sent
    /// to WebRender and is not ready yet or because the [`FrameDelayer`] is delaying a frame
    /// waiting for asynchronous (canvas) image updates to complete.
    pub(crate) fn has_pending_frames(&self) -> bool {
        self.pending_frames.get() != 0 ||
            self.late_frame.get().is_some() ||
            self.frame_delayer.pending_frame
    }

    pub(crate) fn set_needs_repaint(&self, reason: RepaintReason) {
        let mut needs_repaint = self.needs_repaint.get();
        needs_repaint.insert(reason);
        self.needs_repaint.set(needs_repaint);
    }

    pub(crate) fn needs_repaint(&self) -> bool {
        let repaint_reason = self.needs_repaint.get();
        if repaint_reason.is_empty() {
            return false;
        }

        // Changed for Sanderling: what is new shows without waiting for the next frame, once in every
        // frame. Animations get their next frame as soon as it starts, so waiting for a moment in
        // between could go on for ever.
        let is_only_for_frame_start = repaint_reason == RepaintReason::FrameStart;
        !self.refresh_driver.wait_to_paint() ||
            !is_only_for_frame_start && !self.has_painted_in_frame.get()
    }

    /// Returns true if any animation callbacks (ie `requestAnimationFrame`) are waiting for a response.
    pub(crate) fn animation_callbacks_running(&self) -> bool {
        self.webview_renderers
            .values()
            .any(WebViewRenderer::animation_callbacks_running)
    }

    pub(crate) fn animating_webviews(&self) -> Vec<WebViewId> {
        self.webview_renderers
            .values()
            .filter_map(|webview_renderer| {
                if webview_renderer.animating() {
                    Some(webview_renderer.id)
                } else {
                    None
                }
            })
            .collect()
    }

    pub(crate) fn send_to_constellation(&self, message: EmbedderToConstellationMessage) {
        if let Err(error) = self.embedder_to_constellation_sender.send(message) {
            warn!("Could not send message to constellation ({error:?})");
        }
    }

    #[servo_tracing::instrument(skip_all)]
    pub(crate) fn render(&mut self, time_profiler_channel: &ProfilerChan) {
        let started = Instant::now();
        let refresh_driver = self.refresh_driver.clone();
        let notified_refresh_driver_observers = refresh_driver.notify_will_paint(self);
        if notified_refresh_driver_observers || !self.needs_repaint.get().is_empty() {
            self.has_painted_in_frame.set(true);
        }

        if let Err(error) = self.rendering_context.make_current() {
            error!("Failed to make the rendering context current: {error:?}");
        }
        self.assert_no_gl_error();

        self.rendering_context.prepare_for_rendering();

        time_profile!(
            ProfilerCategory::Painting,
            None,
            time_profiler_channel.clone(),
            || {
                // Changed for Sanderling: until there is a frame that was built after memory was
                // released, paint the old one again, whose textures are still there.
                let is_frame_missing = self.is_frame_after_release_missing();
                if let Some(renderer) = self.webrender_renderer.as_mut() &&
                    !is_frame_missing
                {
                    renderer.update();
                }

                // Keep renderer.update() above for scene changes and required
                // intermediate targets. Only the final framebuffer is optional.
                if self.defer_composite && self.screenshot_taker.has_requests() {
                    self.rendering_context.ensure_full_surface();
                    self.defer_composite = false;
                    if let Some(renderer) = self.webrender_renderer.as_mut() {
                        renderer.force_redraw();
                    }
                }
                if !self.defer_composite {
                    // Paint the scene.
                    // TODO(gw): Take notice of any errors the renderer returns!
                    self.clear_background();
                    if let Some(renderer) = self.webrender_renderer.as_mut() {
                        // Changed for Sanderling: up to the right edge of the page.
                        let mut size = self.rendering_context.size2d().to_i32();
                        size.width += self.left;
                        renderer.render(size, 0 /* buffer_age */).ok();
                    }
                    if let Api::Apart(link) = &mut self.webrender_api {
                        link.show(&*self.rendering_context, &self.webgl_importer);
                    }
                }
            }
        );

        slow_steps::tell_if_slow("drawing", started);
        self.clean_webgl_pictures();
        #[cfg(feature = "webgl")]
        if !self.defer_composite && self.needs_repaint.get().contains(RepaintReason::NewWebRenderFrame)
        {
            webgl::SHOWN.count();
        }

        // We've painted the default target, which means that from the embedder's perspective,
        // the scene no longer needs to be repainted.
        self.needs_repaint.set(RepaintReason::empty());

        // Changed for Sanderling: this asked for another paint once the next frame starts, only to
        // tell the observers. That painted the same picture again, and as a paint can wait for the
        // screen, pages could draw for every second refresh only.
        self.wants_early_tick
            .set(!notified_refresh_driver_observers);
        for webview_renderer in self.webview_renderers.values_mut() {
            webview_renderer.observe_frames_for_glide();
        }

        if self.wants_warm_up && !self.is_warm() {
            // It has waited for this.
            self.event_loop_waker.wake();
        }

        self.screenshot_taker.maybe_take_screenshots(self);
        self.send_pending_paint_metrics_messages_after_composite();
    }

    /// Changed for Sanderling: lets go of the pictures and tiles that WebRender keeps ready in
    /// textures. It never does so by itself while nothing new is drawn. What the visible page needs
    /// is uploaded again for the next frame, which this asks for.
    pub(crate) fn release_memory(&mut self) {
        self.webrender_api.release_memory();
        // WebRender takes the frame that it has for good, although its tiles are gone. Only a new
        // scene makes it build another.
        let is_built = Arc::new(AtomicBool::new(false));
        self.is_frame_after_release_built = is_built.clone();
        self.is_releasing_memory.set(true);
        let mut transaction = Transaction::new();
        self.send_root_pipeline_display_list_in_transaction(&mut transaction);
        transaction.notify(NotificationRequest::new(
            Checkpoint::FrameBuilt,
            Box::new(FrameBuilt(is_built)),
        ));
        self.generate_frame(&mut transaction, RenderReasons::SCENE);
        self.send_transaction(transaction);
    }

    /// Sanderling: the process that draws has ended on its own. Starts another one, or draws here if
    /// it was never able to.
    pub(crate) fn draw_again(
        &mut self,
        start: Option<crate::apart::Start>,
        paint_proxy: PaintProxy,
        fronts: webgl::webgl_thread::WebGLFronts,
    ) {
        let Api::Apart(link) = &mut self.webrender_api else {
            return;
        };
        self.drawing_crashes += 1;
        if self.drawing_crashes > MOST_CRASHES {
            return error!("The process that draws pages keeps ending");
        }
        let ledger = std::mem::take(&mut link.ledger);
        let size = self.rendering_context.size2d().to_i32().cast_unit();
        let _ = self.rendering_context.make_current();
        if let Some(start) = start {
            warn!("The process that draws pages has ended. Starting another one");
            let Some((link, _)) = Link::new(start, self.painter_id, paint_proxy, size, fronts)
            else {
                return;
            };
            for id in ledger.shared_images() {
                if let Some(pixels) = self.shared_images.get(&id) {
                    link.add_image(id, &pixels);
                }
            }
            // Waits for the end of the old one.
            self.webrender_api = Api::Apart(link);
        } else {
            let Some(handlers) = self.handlers_for_later.take() else {
                return;
            };
            let gl = self.webrender_gl.clone();
            let (api, _, renderer) = start_here(self.painter_id, paint_proxy, gl, size, handlers);
            self.webrender_api = api;
            self.webrender_renderer = Some(renderer);
        }
        // Nothing comes of those that it had.
        self.pending_frames.set(0);
        self.late_frame.set(None);
        self.is_releasing_memory.set(false);
        self.update_document_view();
        let mut transaction = Transaction::new();
        ledger.hand_over(&mut transaction);
        self.send_root_pipeline_display_list_in_transaction(&mut transaction);
        self.generate_frame(&mut transaction, RenderReasons::SCENE);
        self.send_transaction(transaction);
        for webview_id in self.webview_renderers.keys() {
            self.send_to_constellation(EmbedderToConstellationMessage::PaintAgain(*webview_id));
        }
    }

    /// Added for Sanderling: gives back the textures that WebRender only needs while it draws
    /// something new. What is on the screen stays, so this is good for a page that has come to rest.
    /// The first frame that needs them makes new ones.
    pub(crate) fn release_render_targets(&mut self) {
        self.webrender_api.release_targets();
        let mut transaction = Transaction::new();
        self.generate_frame(&mut transaction, RenderReasons::empty());
        self.send_transaction(transaction);
    }

    fn is_frame_after_release_missing(&self) -> bool {
        self.is_releasing_memory.get() && !self.is_frame_after_release_built.load(Ordering::Acquire)
    }

    /// The textures go when the renderer hears of it. Without a visible page there is no painting
    /// that would tell it.
    pub(crate) fn finish_releasing_memory(&mut self) {
        if self.is_frame_after_release_missing() || !self.is_releasing_memory.take() {
            return;
        }
        if let Err(error) = self.rendering_context.make_current() {
            error!("Failed to make the rendering context current: {error:?}");
            return;
        }
        if let Some(renderer) = self.webrender_renderer.as_mut() {
            renderer.update();
        }
        self.clean_webgl_pictures();
    }

    fn is_warm(&self) -> bool {
        (self.webrender_renderer.as_ref()).is_none_or(|renderer| renderer.is_warm())
    }

    /// Added for Sanderling: prepares one of the shaders that nearly every page needs, so that the
    /// first page does not have to wait for them. Returns whether there are others left.
    pub(crate) fn warm_up(&mut self) -> bool {
        // What there is to paint comes first.
        if !self.wants_warm_up || self.is_warm() || !self.needs_repaint.get().is_empty() {
            return false;
        }
        if let Err(error) = self.rendering_context.make_current() {
            error!("Failed to make the rendering context current: {error:?}");
            return false;
        }
        self.rendering_context.prepare_for_rendering();
        (self.webrender_renderer.as_mut()).is_some_and(|renderer| renderer.warm_up())
    }

    /// Added for Sanderling: lets go of the pictures of canvases that are gone.
    fn clean_webgl_pictures(&self) {
        #[cfg(feature = "webgl")]
        if let Some(importer) = &mut *self.webgl_importer.borrow_mut() {
            importer.clean();
        }
    }

    fn clear_background(&self) {
        self.assert_gl_framebuffer_complete();

        // Always clear the entire RenderingContext, regardless of how many WebViews there are
        // or where they are positioned. This is so WebView actually clears even before the
        // first WebView is ready.
        let color = servo_config::pref!(shell_background_color_rgba);
        self.webrender_gl.clear_color(
            color[0] as f32,
            color[1] as f32,
            color[2] as f32,
            color[3] as f32,
        );
        self.webrender_gl.clear(gleam::gl::COLOR_BUFFER_BIT);
    }

    /// Send all pending paint metrics messages after a composite operation, which may advance
    /// the epoch for pipelines in the WebRender scene.
    ///
    /// If there are pending paint metrics, we check if any of the painted epochs is one
    /// of the ones that the paint metrics recorder is expecting. In that case, we get the
    /// current time, inform the constellation about it and remove the pending metric from
    /// the list.
    fn send_pending_paint_metrics_messages_after_composite(&mut self) {
        // From: <https://www.w3.org/TR/paint-timing/#mark-paint-timing>
        // Step 12.2. Set paintTimingInfo’s implementation-defined presentation
        // time to the current high resolution time given document’s relevant
        // global object.
        //
        // Note: As per Servo, this is next in line after `Painter::render`,
        // when the frame is presented to the screen. So we append current time
        // to [`PaintTimingInfo`] and send it to constellation.
        let paint_time = CrossProcessInstant::now();
        let mut paint_metric_events = Vec::new();
        // WebRender tells the epoch of a display list before it has made a frame with it.
        let ready_frames = (self.asked_frames.get()).saturating_sub(self.pending_frames.get() as u64);

        let document = self.webrender_document;
        let (api, renderer) = (&self.webrender_api, &self.webrender_renderer);
        for webview_renderer in self.webview_renderers.values_mut() {
            for (pipeline_id, pipeline) in webview_renderer.pipelines.iter_mut() {
                let current_epoch = match (api, renderer) {
                    (Api::Apart(link), _) => link.current_epoch(document, pipeline_id.into()),
                    (_, Some(renderer)) => renderer.current_epoch(document, pipeline_id.into()),
                    _ => None,
                };
                let Some(current_epoch) = current_epoch else {
                    continue;
                };

                match pipeline.first_paint_metric {
                    // We need to check whether the current epoch is later, because
                    // CrossProcessPaintMessage::SendInitialTransaction sends an
                    // empty display list to WebRender which can happen before we receive
                    // the first "real" display list.
                    PaintMetricState::Seen(epoch, first_reflow, paint_timing_info)
                        if epoch <= current_epoch =>
                    {
                        assert!(epoch <= current_epoch);
                        #[cfg(feature = "tracing")]
                        tracing::info!(
                            name: "FirstPaint",
                            servo_profiling = true,
                            epoch = ?epoch,
                            paint_time = ?paint_time,
                            pipeline_id = ?pipeline_id,
                        );

                        paint_metric_events.push((
                            *pipeline_id,
                            PaintMetricEvent::FirstPaint(
                                paint_timing_info.with_presentation_time(paint_time),
                                first_reflow,
                            ),
                        ));

                        pipeline.first_paint_metric = PaintMetricState::Sent;
                    },
                    _ => {},
                }

                match pipeline.first_contentful_paint_metric {
                    PaintMetricState::Seen(epoch, first_reflow, paint_timing_info)
                        if epoch <= current_epoch =>
                    {
                        #[cfg(feature = "tracing")]
                        tracing::info!(
                            name: "FirstContentfulPaint",
                            servo_profiling = true,
                            epoch = ?epoch,
                            paint_time = ?paint_time,
                            pipeline_id = ?pipeline_id,
                        );
                        paint_metric_events.push((
                            *pipeline_id,
                            PaintMetricEvent::FirstContentfulPaint(
                                paint_timing_info.with_presentation_time(paint_time),
                                first_reflow,
                            ),
                        ));
                        pipeline.first_contentful_paint_metric = PaintMetricState::Sent;
                    },
                    _ => {},
                }

                let pending_lcp_candidates = &mut pipeline.lcp_candidates;
                while let Some((epoch, (id, area), paint_timing_info)) =
                    pending_lcp_candidates.pop_front()
                {
                    if epoch > current_epoch {
                        pending_lcp_candidates.push_front((epoch, (id, area), paint_timing_info));
                        break;
                    }
                    #[cfg(feature = "tracing")]
                    tracing::info!(
                        name: "LargestContentfulPaint",
                        servo_profiling = true,
                        paint_time = ?paint_time,
                        area = ?area,
                        pipeline_id = ?pipeline_id,
                    );
                    paint_metric_events.push((
                        *pipeline_id,
                        PaintMetricEvent::LargestContentfulPaint(
                            paint_timing_info.with_presentation_time(paint_time),
                            id,
                        ),
                    ));
                }

                if pipeline
                    .old_transition_pictures
                    .take_if(|(epoch, frame)| *epoch <= current_epoch && *frame <= ready_frames)
                    .is_some()
                {
                    paint_metric_events
                        .push((*pipeline_id, PaintMetricEvent::OldTransitionPictures));
                }

                let pending_container_timing = &mut pipeline.container_timing_candidates;
                while let Some((epoch, ids)) = pending_container_timing.pop_front() {
                    if epoch > current_epoch {
                        pending_container_timing.push_front((epoch, ids));
                        break;
                    }
                    #[cfg(feature = "tracing")]
                    tracing::info!(
                        name: "ContainerTiming",
                        servo_profiling = true,
                        paint_time = ?paint_time,
                        count = ids.len(),
                        pipeline_id = ?pipeline_id,
                    );
                    paint_metric_events.push((
                        *pipeline_id,
                        PaintMetricEvent::ContainerTiming(paint_time, ids),
                    ));
                }
            }
        }

        for (pipeline_id, event) in paint_metric_events {
            self.send_to_constellation(EmbedderToConstellationMessage::PaintMetric(
                pipeline_id,
                event,
            ));
        }
    }

    /// Queue a new frame in the transaction and increase the pending frames count.
    /// Changed for Sanderling: WebRender makes every frame it is asked for, one after the other. A
    /// page that scrolls with scripts can ask faster than that. The frames then came seconds late,
    /// and whoever waited for WebRender stood still. So this asks for the next frame only when the
    /// one before the last is ready. It shows everything that has changed until then.
    pub(crate) fn generate_frame(&self, transaction: &mut Transaction, reason: RenderReasons) {
        const MOST_PENDING: usize = 2;
        /// Should WebRender ever leave out an answer, the page must not stop for good.
        const LONGEST_WAIT: Duration = Duration::from_secs(1);

        let reason = reason | self.late_frame.take().unwrap_or(RenderReasons::empty());
        let pending = self.pending_frames.get();
        if pending == 0 {
            self.last_frame_progress.set(Instant::now());
        }
        if pending >= MOST_PENDING && self.last_frame_progress.get().elapsed() < LONGEST_WAIT {
            self.late_frame.set(Some(reason));
            return;
        }
        transaction.generate_frame(0, true /* present */, false /* tracked */, reason);
        self.pending_frames.set(self.pending_frames.get() + 1);
        self.asked_frames.set(self.asked_frames.get() + 1);
    }

    pub(crate) fn hit_test_at_point_with_api_and_document(
        webrender_api: &Api,
        webrender_document: DocumentId,
        point: DevicePoint,
    ) -> Vec<PaintHitTestResult> {
        // DevicePoint and WorldPoint are the same for us.
        let world_point = WorldPoint::from_untyped(point.to_untyped());
        let results = webrender_api.hit_test(webrender_document, world_point);
        Self::pages_that_were_hit(results)
    }

    /// Sanderling: the same for a process that draws and may still have to prepare its first page.
    pub(crate) fn hit_test_when_ready(
        webrender_api: &Api,
        webrender_document: DocumentId,
        point: DevicePoint,
    ) -> Vec<PaintHitTestResult> {
        let world_point = WorldPoint::from_untyped(point.to_untyped());
        webrender_api
            .hit_test_when_ready(webrender_document, world_point)
            .map_or_else(Vec::new, Self::pages_that_were_hit)
    }

    fn pages_that_were_hit(results: webrender_api::HitTestResult) -> Vec<PaintHitTestResult> {
        results
            .items
            .iter()
            .map(|item| {
                let pipeline_id = item.pipeline.into();
                let external_scroll_id = ExternalScrollId(item.tag.0, item.pipeline);
                PaintHitTestResult {
                    pipeline_id,
                    point_in_viewport: Point2D::from_untyped(item.point_in_viewport.to_untyped()),
                    external_scroll_id,
                    scroll_bar: item.tag.1,
                }
            })
            .collect()
    }

    pub(crate) fn send_transaction(&mut self, transaction: Transaction) {
        let _ = self.rendering_context.make_current();
        self.webrender_api
            .send_transaction(self.webrender_document, transaction);
    }

    /// Adds a reset operation that resets all dynamic properties in this WebRender instance,
    /// and then adds all available dynamic properties (with their current values) to the
    /// transaction. This resets the state of all dynamic WebRender properties.
    fn add_dynamic_properties_to_transaction(&self, transaction: &mut Transaction) {
        transaction.reset_dynamic_properties();
        let mut colors = self.web_content_animator.values(&self.webview_renderers);
        let mut transforms: Vec<_> = self
            .webview_renderers
            .values()
            .filter_map(|webview_renderer| {
                if webview_renderer.hidden() {
                    return None;
                }
                Some(PropertyValue {
                    key: webview_renderer.pinch_zoom_property_binding_key(),
                    value: webview_renderer.root_transform(),
                })
            })
            .collect();
        // Sanderling: elements that move, see `embedder_traits::transforms`.
        transforms.extend(
            embedder_traits::transforms::all()
                .into_iter()
                .map(|(key, value)| PropertyBindingKey::new(key).with(value)),
        );
        for webview_renderer in self.webview_renderers.values() {
            if !webview_renderer.hidden() {
                webview_renderer.scroll_bar_values(&mut transforms, &mut colors);
            }
        }
        transaction.append_dynamic_properties(DynamicProperties {
            transforms,
            // Sanderling: elements that fade, see `opacities`.
            floats: opacities::all()
                .into_iter()
                .map(|(key, value)| PropertyBindingKey::new(key).with(value))
                .collect(),
            colors,
        });
    }

    /// Set the root pipeline for our WebRender scene to a display list that consists of an iframe
    /// for each visible top-level browsing context, applying a transformation on the root for
    /// pinch zoom, page zoom, and HiDPI scaling.
    pub(crate) fn send_root_pipeline_display_list_in_transaction(&self, transaction: &mut Transaction) {
        // Every display list needs a pipeline, but we'd like to choose one that is unlikely
        // to conflict with our content pipelines, which start at (1, 1). (0, 0) is WebRender's
        // dummy pipeline, so we choose (0, 1).
        let root_pipeline = WebRenderPipelineId(0, 1);
        transaction.set_root_pipeline(root_pipeline);

        let mut builder = webrender_api::DisplayListBuilder::new(root_pipeline);
        builder.begin();

        let root_reference_frame = SpatialId::root_reference_frame(root_pipeline);

        let viewport_size = self.rendering_context.size2d().to_f32().to_untyped();
        let viewport_rect = LayoutRect::from_origin_and_size(
            LayoutPoint::zero(),
            LayoutSize::from_untyped(viewport_size),
        );

        let root_clip_id = builder.define_clip_rect(root_reference_frame, viewport_rect);
        let clip_chain_id = builder.define_clip_chain(None, [root_clip_id]);
        for webview_renderer in self.webview_renderers.values() {
            if webview_renderer.hidden() {
                continue;
            }
            let Some(pipeline_id) = webview_renderer.shown_pipeline_id() else {
                continue;
            };

            let transform = webview_renderer.root_transform();
            let property_binding = PropertyBinding::Binding(
                webview_renderer.pinch_zoom_property_binding_key(),
                transform,
            );

            let webview_reference_frame = builder.push_reference_frame(
                LayoutPoint::zero(),
                root_reference_frame,
                TransformStyle::Flat,
                property_binding,
                ReferenceFrameKind::Transform {
                    is_2d_scale_translation: true,
                    should_snap: true,
                    paired_with_perspective: false,
                },
            );

            let scaled_webview_rect = webview_renderer.rect /
                webview_renderer.device_pixels_per_page_pixel_not_including_pinch_zoom();
            builder.push_iframe(
                LayoutRect::from_untyped(&scaled_webview_rect.to_untyped()),
                LayoutRect::from_untyped(&scaled_webview_rect.to_untyped()),
                &SpaceAndClipInfo {
                    spatial_id: webview_reference_frame,
                    clip_chain_id,
                },
                pipeline_id.into(),
                true,
            );
        }

        let built_display_list = builder.end();

        // NB: We are always passing 0 as the epoch here, but this doesn't seem to
        // be an issue. WebRender will still update the scene and generate a new
        // frame even though the epoch hasn't changed.
        transaction.set_display_list(WebRenderEpoch(0), built_display_list);
        self.update_transaction_with_all_scroll_offsets(transaction);
        self.add_dynamic_properties_to_transaction(transaction);
    }

    /// Set the root pipeline for our WebRender scene to a display list that consists of an iframe
    /// for each visible top-level browsing context, applying a transformation on the root for
    /// pinch zoom, page zoom, and HiDPI scaling.
    fn send_root_pipeline_display_list(&mut self) {
        let mut transaction = Transaction::new();
        self.send_root_pipeline_display_list_in_transaction(&mut transaction);
        self.generate_frame(&mut transaction, RenderReasons::SCENE);
        self.send_transaction(transaction);
    }

    /// Update the given transaction with the scroll offsets of all active scroll nodes in
    /// the WebRender scene. This is necessary because WebRender does not preserve scroll
    /// offsets between scroll tree modifications. If a display list could potentially
    /// modify a scroll tree branch, WebRender needs to have scroll offsets for that
    /// branch.
    ///
    /// TODO(mrobinson): Could we only send offsets for the branch being modified
    /// and not the entire scene?
    fn update_transaction_with_all_scroll_offsets(&self, transaction: &mut Transaction) {
        for webview_renderer in self.webview_renderers.values() {
            for details in webview_renderer.pipelines.values() {
                for node in details.scroll_tree.nodes.iter() {
                    let (Some(offset), Some(external_id)) = (node.offset(), node.external_id())
                    else {
                        continue;
                    };
                    // Skip scroll offsets that are zero, as they are the default.
                    if offset == LayoutVector2D::zero() {
                        continue;
                    }
                    transaction.set_scroll_offsets(
                        external_id,
                        vec![SampledScrollOffset {
                            offset,
                            generation: 0,
                        }],
                    );
                }
            }
        }
    }

    fn maybe_send_scroll_and_dynamic_property_updates_transaction(
        &mut self,
        dynamic_properties_updated: bool,
        scroll_offset_updates: Vec<ScrollResult>,
    ) {
        if scroll_offset_updates.is_empty() && !dynamic_properties_updated {
            return;
        }

        let mut transaction = Transaction::new();
        // Sanderling: always, as scrolling can show something that faded out of sight.
        self.add_dynamic_properties_to_transaction(&mut transaction);

        for update in scroll_offset_updates {
            transaction.set_scroll_offsets(
                update.external_scroll_id,
                vec![SampledScrollOffset {
                    offset: update.offset,
                    generation: 0,
                }],
            );
        }

        self.generate_frame(
            &mut transaction,
            RenderReasons::ANIMATED_PROPERTY | RenderReasons::APZ,
        );
        self.send_transaction(transaction);
    }

    pub(crate) fn toggle_webrender_debug(&mut self, option: WebRenderDebugOption) {
        let Some(renderer) = self.webrender_renderer.as_mut() else {
            return;
        };
        let mut flags = renderer.get_debug_flags();
        let flag = match option {
            WebRenderDebugOption::Profiler => {
                webrender::DebugFlags::PROFILER_DBG |
                    webrender::DebugFlags::GPU_TIME_QUERIES |
                    webrender::DebugFlags::GPU_SAMPLE_QUERIES
            },
            WebRenderDebugOption::TextureCacheDebug => webrender::DebugFlags::TEXTURE_CACHE_DBG,
            WebRenderDebugOption::RenderTargetDebug => webrender::DebugFlags::RENDER_TARGET_DBG,
        };
        flags.toggle(flag);
        renderer.set_debug_flags(flags);

        let mut txn = Transaction::new();
        self.generate_frame(&mut txn, RenderReasons::TESTING);
        self.send_transaction(txn);
    }

    pub(crate) fn decrement_pending_frames(&self) {
        self.pending_frames.set(self.pending_frames.get() - 1);
        self.last_frame_progress.set(Instant::now());
    }

    /// Sanderling: asks for the frame that [`Self::generate_frame`] left out.
    pub(crate) fn generate_late_frame(&mut self) {
        let Some(reason) = self.late_frame.get() else {
            return;
        };
        let mut transaction = Transaction::new();
        self.add_dynamic_properties_to_transaction(&mut transaction);
        self.generate_frame(&mut transaction, reason);
        self.send_transaction(transaction);
    }

    pub(crate) fn report_memory(&self) -> MemoryReport {
        let mut report = self
            .webrender_api
            .report_memory(|| MallocSizeOfOps::new(servo_allocator::usable_size, None));
        // Sanderling: what it keeps in the graphics driver.
        if let Some(renderer) = &self.webrender_renderer {
            report += renderer.report_memory(std::ptr::null_mut());
        }
        report
    }

    pub(crate) fn change_running_animations_state(
        &mut self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        animation_state: embedder_traits::AnimationState,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return;
        };
        if !webview_renderer.change_pipeline_running_animations_state(pipeline_id, animation_state)
        {
            return;
        }
        if !self
            .animation_refresh_driver_observer
            .notify_animation_state_changed(webview_renderer)
        {
            return;
        }

        self.refresh_driver
            .add_observer(self.animation_refresh_driver_observer.clone());
    }

    pub(crate) fn set_frame_tree_for_webview(&mut self, frame_tree: &SendableFrameTree) {
        debug!("{}: Setting frame tree for webview", frame_tree.pipeline.id);

        let webview_id = frame_tree.pipeline.webview_id;
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            warn!(
                "Attempted to set frame tree on unknown WebView (perhaps closed?): {webview_id:?}"
            );
            return;
        };

        webview_renderer.set_frame_tree(frame_tree);
        if webview_renderer.is_holding_page() {
            // Makes sure that `perform_updates` runs when it is time to let go.
            let event_loop_waker = self.event_loop_waker.clone_box();
            self.timer_refresh_driver
                .queue_timer(HOLDING_LIMIT, Box::new(move || event_loop_waker.wake()));
        }
        self.send_root_pipeline_display_list();
    }

    pub(crate) fn set_throttled(
        &mut self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        throttled: bool,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return;
        };
        if !webview_renderer.set_throttled(pipeline_id, throttled) {
            return;
        }

        if self
            .animation_refresh_driver_observer
            .notify_animation_state_changed(webview_renderer)
        {
            self.refresh_driver
                .add_observer(self.animation_refresh_driver_observer.clone());
        }
    }

    pub(crate) fn notify_pipeline_exited(
        &mut self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        pipeline_exit_source: PipelineExitSource,
    ) {
        debug!("Paint got pipeline exited: {webview_id:?} {pipeline_id:?}",);
        let mut transaction = Transaction::new();
        let has_unshown =
            self.webview_renderers
                .get_mut(&webview_id)
                .is_some_and(|webview_renderer| {
                    webview_renderer.pipeline_exited(pipeline_id, pipeline_exit_source) &&
                        webview_renderer.forget_unshown_pages(&mut transaction)
                });

        // Once every part of Servo has finished with this `Pipeline`, drop its
        // retained scene state (built display list, spatial/clip data) from
        // WebRender as well. Without this, `Scene.pipelines` accumulates one
        // entry per navigation for the lifetime of the process.
        // Sanderling: pages that still show are kept until they do not.
        if has_unshown {
            self.send_transaction(transaction);
        }
    }

    pub(crate) fn send_initial_pipeline_transaction(
        &mut self,
        webview_id: WebViewId,
        pipeline_id: WebRenderPipelineId,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return warn!("Could not find WebView for incoming display list");
        };

        let starting_epoch = Epoch(0);
        let details = webview_renderer.ensure_pipeline_details(pipeline_id.into());
        details.display_list_epoch = Some(starting_epoch);
        details.last_list_epoch = Some(starting_epoch);

        let mut txn = Transaction::new();
        txn.set_display_list(starting_epoch.into(), (pipeline_id, Default::default()));
        // Sanderling: every display list makes WebRender build the scene again, which forgets the
        // scroll offsets. Without them, each new frame of a page, such as an ad, showed the top of
        // the page for a moment.
        self.update_transaction_with_all_scroll_offsets(&mut txn);

        self.generate_frame(&mut txn, RenderReasons::SCENE);
        self.send_transaction(txn);
    }

    pub(crate) fn scroll_node_by_delta(
        &mut self,
        webview_id: WebViewId,
        pipeline_id: WebRenderPipelineId,
        offset: LayoutVector2D,
        external_scroll_id: webrender_api::ExternalScrollId,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return;
        };

        let pipeline_id = pipeline_id.into();
        let Some(pipeline_details) = webview_renderer.pipelines.get_mut(&pipeline_id) else {
            return;
        };

        let Some(offset) = pipeline_details
            .scroll_tree
            .set_scroll_offset_for_node_with_external_scroll_id(
                external_scroll_id,
                offset,
                ScrollType::Script,
            )
            // Sanderling: the display list has said so already, and now there has to be a frame.
            .or_else(|| {
                let now = pipeline_details.scroll_tree.scroll_offset(external_scroll_id);
                now.filter(|now| *now == offset)
            })
        else {
            // The renderer should be fully up-to-date with script at this point and script
            // should never try to scroll to an invalid location.
            warn!("Could not scroll node with id: {external_scroll_id:?}");
            return;
        };

        let mut transaction = Transaction::new();
        transaction.set_scroll_offsets(
            external_scroll_id,
            vec![SampledScrollOffset {
                offset,
                generation: 0,
            }],
        );

        // Sanderling: the thumbs of scroll bars move along.
        self.add_dynamic_properties_to_transaction(&mut transaction);
        self.generate_frame(&mut transaction, RenderReasons::APZ);
        self.send_transaction(transaction);
    }

    pub(crate) fn scroll_viewport_by_delta(
        &mut self,
        webview_id: WebViewId,
        delta: LayoutVector2D,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return;
        };
        let (pinch_zoom_result, scroll_results) = webview_renderer.scroll_viewport_by_delta(delta);
        let did_pinch_zoom = pinch_zoom_result == PinchZoomResult::DidPinchZoom;
        self.maybe_send_scroll_and_dynamic_property_updates_transaction(
            did_pinch_zoom,
            scroll_results,
        );
    }

    pub(crate) fn update_epoch(
        &mut self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        epoch: Epoch,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return warn!("Could not find WebView for Epoch update.");
        };
        webview_renderer
            .ensure_pipeline_details(pipeline_id)
            .display_list_epoch = Some(Epoch(epoch.0));
        // Sanderling: with pages in their own processes, this can come after the word that the
        // page is ready for a screenshot, and no new display list has to follow.
        self.screenshot_taker
            .prepare_screenshot_requests_for_render(self);
    }

    #[servo_tracing::instrument(skip_all)]
    pub(crate) fn handle_new_display_list(
        &mut self,
        webview_id: WebViewId,
        display_list_descriptor: BuiltDisplayListDescriptor,
        display_list_info: Box<PaintDisplayListInfo>,
        display_list_data: SerializableDisplayListPayload,
    ) {
        let display_list_info = *display_list_info;
        let items_data = display_list_data.items_data;
        let spatial_tree = display_list_data.spatial_tree;

        let built_display_list = BuiltDisplayList::from_data(
            DisplayListPayload {
                items_data,
                spatial_tree,
            },
            display_list_descriptor,
        );
        let _span = profile_traits::trace_span!("PaintMessage::SendDisplayList").entered();
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return warn!("Could not find WebView for incoming display list");
        };

        let old_scale = webview_renderer.device_pixels_per_page_pixel();
        let pipeline_id = display_list_info.pipeline_id;
        let details = webview_renderer.ensure_pipeline_details(pipeline_id.into());

        if !details.has_display_list {
            slow_steps::tell("first display list of a page");
        }
        details.has_display_list = true;
        let old_frames = std::mem::take(&mut details.iframes);
        details.install_new_scroll_tree_and_iframes(
            display_list_info.scroll_tree,
            display_list_info.iframes,
            display_list_info.early_scroll,
        );
        details.scroll_bars = display_list_info.scroll_bars;
        details.viewport_scale = Some(display_list_info.viewport_details.hidpi_scale_factor);

        let epoch = display_list_info.epoch.into();
        let first_reflow = display_list_info.first_reflow;
        if details.first_paint_metric == PaintMetricState::Waiting &&
            display_list_info
                .paint_timing_report
                .contains(PaintTimingReport::FirstPaint)
        {
            details.first_paint_metric =
                PaintMetricState::Seen(epoch, first_reflow, display_list_info.paint_timing_info);
        }

        if details.first_contentful_paint_metric == PaintMetricState::Waiting &&
            display_list_info
                .paint_timing_report
                .contains(PaintTimingReport::FirstContentfulPaint)
        {
            details.first_contentful_paint_metric =
                PaintMetricState::Seen(epoch, first_reflow, display_list_info.paint_timing_info);
            details.has_content_since = Some(Instant::now());
            slow_steps::tell("a page has content");
            // That was about an empty page. The next report comes right after this.
            details.visible_area = VisibleArea::default();
            // Makes sure that `perform_updates` runs when the page has waited long enough.
            for limit in [PICTURES_LIMIT, COMPLETION_LIMIT] {
                let event_loop_waker = self.event_loop_waker.clone_box();
                self.timer_refresh_driver
                    .queue_timer(limit, Box::new(move || event_loop_waker.wake()));
            }
        }

        if let Some(lcp_candidate) = display_list_info.lcp_candidate {
            details.lcp_candidates.push_back((
                epoch,
                lcp_candidate,
                display_list_info.paint_timing_info,
            ));
        }

        details.shows_view_transition = display_list_info.has_old_transition_pictures;
        if display_list_info.has_old_transition_pictures {
            // The next frame is the first one with them.
            let frame = self.asked_frames.get() + 1;
            details.old_transition_pictures.get_or_insert((epoch, frame));
        }

        let container_timing_candidates = display_list_info.container_timing_candidates;
        if !container_timing_candidates.is_empty() {
            details
                .container_timing_candidates
                .push_back((epoch, container_timing_candidates));
        }

        details.animations.handle_new_display_list(
            display_list_info.caret_property_binding,
            &self.web_content_animator,
        );

        let mut transaction = Transaction::new();
        let is_root_pipeline = Some(pipeline_id.into()) == webview_renderer.root_pipeline_id;
        if is_root_pipeline {
            webview_renderer.note_new_list();
        }
        if is_root_pipeline && display_list_info.has_old_transition_pictures {
            // Only what shows gets painted.
            webview_renderer.stop_holding_page();
        }
        let is_new_page = webview_renderer.let_go_of_held_page(&mut transaction);
        if is_new_page ||
            is_root_pipeline && old_scale != webview_renderer.device_pixels_per_page_pixel()
        {
            self.send_root_pipeline_display_list_in_transaction(&mut transaction);
        }

        transaction.set_display_list(epoch, (pipeline_id, built_display_list));

        // Sanderling: see `held_frames`.
        if let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) {
            let held_frames =
                webview_renderer.hold_replaced_frames(pipeline_id.into(), &old_frames);
            for (old, new, size) in &held_frames {
                Self::show_held_frame(&mut transaction, *old, *new, *size);
            }
            webview_renderer.forget_unshown_pages(&mut transaction);
            if !held_frames.is_empty() {
                // Makes sure that `perform_updates` runs when it is time to let go.
                let event_loop_waker = self.event_loop_waker.clone_box();
                self.timer_refresh_driver
                    .queue_timer(HOLDING_LIMIT, Box::new(move || event_loop_waker.wake()));
            }
        }

        self.update_transaction_with_all_scroll_offsets(&mut transaction);
        // Sanderling: otherwise WebRender takes the values from before.
        self.add_dynamic_properties_to_transaction(&mut transaction);
        self.send_transaction(transaction);
    }

    /// Sanderling: shows a new page in place of the one before as soon as it is complete.
    pub(crate) fn handle_visible_area_report(
        &mut self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        visible_area: VisibleArea,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return;
        };
        webview_renderer.note_visible_area(pipeline_id, visible_area);
        self.show_new_page_if_ready(webview_id);
    }

    fn show_new_page_if_ready(&mut self, webview_id: WebViewId) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return;
        };
        let mut transaction = Transaction::new();
        if webview_renderer.let_go_of_held_page(&mut transaction) {
            // Before the transaction, which can remove what still shows.
            self.send_root_pipeline_display_list();
            self.send_transaction(transaction);
            self.screenshot_taker
                .prepare_screenshot_requests_for_render(self);
        }
    }

    pub(crate) fn generate_frame_for_script(&mut self) {
        self.frame_delayer.set_pending_frame(true);

        if !self.frame_delayer.needs_new_frame() {
            return;
        }

        let mut transaction = Transaction::new();
        // Sanderling: a new opacity can be the reason for this frame.
        self.add_dynamic_properties_to_transaction(&mut transaction);
        self.generate_frame(&mut transaction, RenderReasons::SCENE);
        self.send_transaction(transaction);

        self.frame_delayer.frame_was_generated();
        let waiting_pipelines = self.frame_delayer.take_waiting_pipelines();
        self.let_pages_go_on(waiting_pipelines);

        self.screenshot_taker
            .prepare_screenshot_requests_for_render(self)
    }

    /// Changed for Sanderling: returns `None` for data that no working page process sends, and
    /// uses larger images from other processes without a copy.
    fn image_data(
        &mut self,
        txn: &mut Transaction,
        key: ImageKey,
        descriptor: &ImageDescriptor,
        data: SerializableImageData,
    ) -> Option<ImageData> {
        let data = match data {
            SerializableImageData::Raw(pixels) => {
                if !has_all_pixels(descriptor, pixels.len()) {
                    warn!("Image is smaller than it claims to be");
                    return None;
                }
                if !pixels.is_between_processes() || pixels.len() < SMALLEST_SHARED_IMAGE {
                    self.release_shared_image(txn, key);
                    return Some(ImageData::Raw(pixels.into_arc_vec()));
                }
                pixels
            },
            SerializableImageData::External(image) => {
                if matches!(
                    self.external_image_id_manager.get(&image.id),
                    None | Some(WebRenderImageHandlerType::Shared)
                ) {
                    warn!("Page used an external image that it does not have");
                    return None;
                }
                self.release_shared_image(txn, key);
                return Some(ImageData::External(image));
            },
        };

        self.release_shared_image(txn, key);
        Some(self.share_image(key, Arc::new(data)))
    }

    /// Sanderling: stop using the memory of an image once WebRender has finished the frames that
    /// were built before `txn`.
    pub(crate) fn release_shared_image(&mut self, txn: &mut Transaction, key: ImageKey) {
        let Some(id) = self.shared_image_ids.remove(&key) else {
            return;
        };
        txn.notify(NotificationRequest::new(
            Checkpoint::FrameTexturesUpdated,
            Box::new(ReleaseSharedImage {
                id,
                shared_images: self.shared_images.clone(),
                id_manager: self.external_image_id_manager.clone(),
                orders: self.webrender_api.link().map(Link::orders),
            }),
        ));
    }

    pub(crate) fn update_images(&mut self, updates: SmallVec<[ImageUpdate; 1]>) {
        let mut txn = Transaction::new();
        let mut redraw = false;
        for update in updates {
            match update {
                ImageUpdate::AddImage(key, description, data, is_animated_image) => {
                    let length = match &data {
                        SerializableImageData::Raw(pixels) => pixels.len(),
                        SerializableImageData::External(_) => 0,
                    };
                    let Some(data) = self.image_data(&mut txn, key, &description, data) else {
                        continue;
                    };
                    if is_animated_image {
                        self.animation_image_cache
                            .insert(key, (data.clone(), length));
                    }
                    txn.add_image(key, description, data, None);
                },
                ImageUpdate::AddSnapshot(key) => txn.add_snapshot_image(SnapshotImageKey(key)),
                ImageUpdate::DeleteSnapshot(key) => {
                    txn.delete_snapshot_image(SnapshotImageKey(key))
                },
                ImageUpdate::DeleteImage(key) => {
                    txn.delete_image(key);
                    self.release_shared_image(&mut txn, key);
                    self.frame_delayer.delete_image(key);
                    self.animation_image_cache.remove(&key);
                },
                ImageUpdate::UpdateImage(key, desc, data, epoch) => {
                    if let Some(epoch) = epoch {
                        let is_webgl = matches!(data, SerializableImageData::External(_));
                        self.frame_delayer.update_image(key, epoch, is_webgl);
                    }
                    if let Some(data) = self.image_data(&mut txn, key, &desc, data) {
                        txn.update_image(key, desc, data, &DirtyRect::All)
                    }
                },
                ImageUpdate::UpdateImageForAnimation(image_key, desc) => {
                    let Some((image, length)) = self.animation_image_cache.get(&image_key) else {
                        error!("Could not find image key in image cache.");
                        continue;
                    };
                    if !has_all_pixels(&desc, *length) {
                        warn!("Image has no such frame");
                        continue;
                    }
                    txn.update_image(image_key, desc, image.clone(), &DirtyRect::All);
                },
                ImageUpdate::Redraw => redraw = true,
            }
        }

        if self.frame_delayer.needs_new_frame() {
            self.frame_delayer.frame_was_generated();
            self.generate_frame(&mut txn, RenderReasons::SCENE);
            let waiting_pipelines = self.frame_delayer.take_waiting_pipelines();
            self.let_pages_go_on(waiting_pipelines);

            self.screenshot_taker
                .prepare_screenshot_requests_for_render(&*self);
        } else if redraw {
            self.generate_frame(&mut txn, RenderReasons::ASYNC_IMAGE);
        }

        self.send_transaction(txn);
    }

    pub(crate) fn delay_new_frames_for_canvas(
        &mut self,
        pipeline_id: PipelineId,
        canvas_epoch: Epoch,
        mut image_keys: Vec<ImageKey>,
    ) {
        // Sanderling: the page may have sent this before it heard that its WebGL is gone.
        image_keys.retain(|key| !self.external_image_id_manager.is_gone_webgl_key(key));
        let can_go_on = self
            .frame_delayer
            .add_delay(pipeline_id, canvas_epoch, image_keys);
        if can_go_on {
            self.let_pages_go_on(vec![pipeline_id]);
        }
    }

    /// Tells pages that they need not wait for the pictures of their canvases any longer.
    fn let_pages_go_on(&mut self, pipelines: Vec<PipelineId>) {
        self.send_to_constellation(
            EmbedderToConstellationMessage::NoLongerWaitingOnAsynchronousImageUpdates(pipelines),
        );
        // Without this they would hear of the next frame only when something is painted, which has
        // to wait for the picture.
        if self.frame_delayer.is_waiting() {
            self.wants_early_tick.set(true);
            self.tick_early();
        }
    }

    /// Starts the next frame of animations although nothing is painted, if it is time.
    fn tick_early(&mut self) {
        if !self.wants_early_tick.get() || self.refresh_driver.wait_to_paint() {
            return;
        }
        self.wants_early_tick.set(false);
        let refresh_driver = self.refresh_driver.clone();
        refresh_driver.notify_will_paint(self);
        self.has_painted_in_frame.set(false);
    }

    pub(crate) fn add_font(
        &mut self,
        font_key: FontKey,
        data: Arc<Vec<u8>>,
        index: u32,
    ) {
        let mut transaction = Transaction::new();
        transaction.update_resources(vec![ResourceUpdate::AddFont(AddFont::Raw(
            font_key, data, index,
        ))]);
        self.send_transaction(transaction);
    }

    pub(crate) fn add_system_font(&mut self, font_key: FontKey, native_handle: NativeFontHandle) {
        let mut transaction = Transaction::new();
        transaction.add_native_font(font_key, native_handle);
        self.send_transaction(transaction);
    }

    pub(crate) fn add_font_instance(
        &mut self,
        instance_key: FontInstanceKey,
        font_key: FontKey,
        size: f32,
        flags: FontInstanceFlags,
        platform_options: FontInstancePlatformOptions,
        variations: Vec<FontVariation>,
    ) {
        let variations = if pref!(layout_css_font_variations_enabled) {
            variations
        } else {
            vec![]
        };

        let mut transaction = Transaction::new();

        let font_instance_options = FontInstanceOptions {
            flags,
            ..Default::default()
        };
        transaction.add_font_instance(
            instance_key,
            font_key,
            size,
            Some(font_instance_options),
            Some(platform_options),
            variations,
        );

        self.send_transaction(transaction);
    }

    pub(crate) fn remove_fonts(&mut self, keys: Vec<FontKey>, instance_keys: Vec<FontInstanceKey>) {
        let mut transaction = Transaction::new();

        for instance in instance_keys.into_iter() {
            transaction.delete_font_instance(instance);
        }
        for key in keys.into_iter() {
            transaction.delete_font(key);
        }

        self.send_transaction(transaction);
    }

    pub(crate) fn set_viewport_description(
        &mut self,
        webview_id: WebViewId,
        viewport_description: ViewportDescription,
    ) {
        if let Some(webview) = self.webview_renderers.get_mut(&webview_id) {
            webview.set_viewport_description(viewport_description);
        }
    }

    pub(crate) fn handle_screenshot_readiness_reply(
        &mut self,
        webview_id: WebViewId,
        expected_epochs: FxHashMap<PipelineId, Epoch>,
    ) {
        // Sanderling: a picture of the page before would be wrong.
        if let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) {
            webview_renderer.note_finished_page();
        }
        self.show_new_page_if_ready(webview_id);
        self.screenshot_taker
            .handle_screenshot_readiness_reply(webview_id, expected_epochs, self);
    }

    pub(crate) fn add_webview(
        &mut self,
        webview: Box<dyn WebViewTrait>,
        viewport_details: ViewportDetails,
    ) {
        let property_binding_key = self.generate_property_binding_key();
        self.webview_renderers
            .entry(webview.id())
            .or_insert(WebViewRenderer::new(
                webview,
                viewport_details,
                self.embedder_to_constellation_sender.clone(),
                self.refresh_driver.clone(),
                self.webrender_document,
                property_binding_key,
            ));
    }

    pub(crate) fn remove_webview(&mut self, webview_id: WebViewId) {
        let Some(mut webview_renderer) = self.webview_renderers.remove(&webview_id) else {
            warn!("Tried removing unknown WebView: {webview_id:?}");
            return;
        };

        let mut transaction = Transaction::new();
        webview_renderer.close(&mut transaction);
        for pipeline_id in webview_renderer.pipelines.keys() {
            transaction.remove_pipeline(pipeline_id.into());
        }
        self.send_transaction(transaction);

        self.send_root_pipeline_display_list();
    }

    pub(crate) fn is_empty(&mut self) -> bool {
        self.webview_renderers.is_empty()
    }

    /// Added for Sanderling: hides one `WebView` and shows another in its place, whose page may have
    /// nothing to see yet. Until then, that of the first stays in sight.
    pub(crate) fn replace_webview(
        &mut self,
        before: WebViewId,
        now: WebViewId,
    ) -> Result<(), UnknownWebView> {
        let held_page = self
            .webview_renderers
            .get(&before)
            .map(|before| before.page_to_hold());
        if let (Some(held_page), Some(now)) = (held_page, self.webview_renderer_mut(now)) {
            now.hold_page_of(held_page);
        }
        slow_steps::tell("another page is shown in its tab");
        self.set_webview_hidden(now, false)?;
        self.set_webview_hidden(before, true)
    }

    pub(crate) fn set_webview_hidden(
        &mut self,
        webview_id: WebViewId,
        hidden: bool,
    ) -> Result<(), UnknownWebView> {
        debug!("Setting WebView visiblity for {webview_id:?} to hidden={hidden}");
        let Some(webview_renderer) = self.webview_renderer_mut(webview_id) else {
            return Err(UnknownWebView(webview_id));
        };
        if !webview_renderer.set_hidden(hidden) {
            return Ok(());
        }
        self.send_root_pipeline_display_list();
        Ok(())
    }

    pub(crate) fn set_hidpi_scale_factor(
        &mut self,
        webview_id: WebViewId,
        new_scale_factor: Scale<f32, DeviceIndependentPixel, DevicePixel>,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return;
        };
        if !webview_renderer.set_hidpi_scale_factor(new_scale_factor) {
            return;
        }
        webview_renderer.webview.notify_viewport_updated();

        self.send_root_pipeline_display_list();
        self.set_needs_repaint(RepaintReason::Resize);
    }

    pub(crate) fn set_screen_size(
        &mut self,
        webview_id: WebViewId,
        new_size: Size2D<f32, DevicePixel>,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            return;
        };
        webview_renderer.set_screen_size(new_size);
    }

    pub(crate) fn resize_rendering_context(&mut self, new_size: PhysicalSize<u32>) {
        // Changed for Sanderling: the page can also move without another size.
        if self.rendering_context.size() == new_size {
            if self.rendering_context.left() as i32 != self.left {
                self.update_document_view();
                self.send_root_pipeline_display_list();
                self.set_needs_repaint(RepaintReason::Resize);
            }
            return;
        }

        if let Err(error) = self.rendering_context.make_current() {
            error!("Failed to make the rendering context current: {error:?}");
        }
        self.rendering_context.resize(new_size);

        let new_size = Size2D::new(new_size.width as f32, new_size.height as f32);
        let new_viewport_rect = Rect::from(new_size).to_box2d();
        for webview_renderer in self.webview_renderers.values_mut() {
            webview_renderer.set_rect(new_viewport_rect);
            webview_renderer.webview.notify_viewport_updated();
        }

        self.update_document_view();

        self.send_root_pipeline_display_list();
        self.set_needs_repaint(RepaintReason::Resize);
    }

    /// Sanderling: tells WebRender where on the window the pages are.
    fn update_document_view(&mut self) {
        self.left = self.rendering_context.left() as i32;
        let size = self.rendering_context.size2d().to_i32();
        let place = Rect::new(Point2D::new(self.left, 0), size);
        if let Some(link) = self.webrender_api.link() {
            link.set_size([(self.left + size.width) as u32, size.height as u32]);
        }
        let mut transaction = Transaction::new();
        transaction.set_document_view(place.to_box2d());
        self.send_transaction(transaction);
    }

    pub(crate) fn set_page_zoom(&mut self, webview_id: WebViewId, new_zoom: f32) {
        if let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) &&
            webview_renderer.set_page_zoom(Scale::new(new_zoom))
        {
            webview_renderer.webview.notify_viewport_updated();
        }
    }

    pub(crate) fn page_zoom(&self, webview_id: WebViewId) -> f32 {
        self.webview_renderers
            .get(&webview_id)
            .map(|webview_renderer| webview_renderer.page_zoom.get())
            .unwrap_or(1.)
    }

    pub(crate) fn notify_input_event(
        &mut self,
        webview_id: WebViewId,
        event: InputEventAndId,
    ) -> bool {
        self.webview_renderers
            .get_mut(&webview_id)
            .is_some_and(|webview_renderer| {
                match &event.event {
                    InputEvent::MouseMove(event) => {
                        // We only track the last mouse move position for non-touch events.
                        if !event.is_compatibility_event_for_touch {
                            let event_point = event
                                .point
                                .as_device_point(webview_renderer.device_pixels_per_page_pixel());
                            self.last_mouse_move_position = Some(event_point);
                        }
                    },
                    InputEvent::MouseLeftViewport(_) => {
                        self.last_mouse_move_position = None;
                    },
                    _ => {},
                }

                webview_renderer.notify_input_event(&self.webrender_api, &self.needs_repaint, event)
            })
    }

    /// Sanderling: this event has no place, so it does not come with the others.
    pub(crate) fn mouse_left(&mut self, webview_id: WebViewId) {
        self.last_mouse_move_position = None;
        if let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) {
            webview_renderer.mouse_left();
        }
    }

    pub(crate) fn notify_scroll_event(
        &mut self,
        webview_id: WebViewId,
        scroll: Scroll,
        point: WebViewPoint,
    ) {
        if let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) {
            webview_renderer.notify_scroll_event(scroll, point);
        }
    }

    pub(crate) fn adjust_pinch_zoom(
        &mut self,
        webview_id: WebViewId,
        pinch_zoom_delta: f32,
        center: DevicePoint,
    ) {
        if let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) {
            webview_renderer.adjust_pinch_zoom(pinch_zoom_delta, center);
        }
    }

    pub(crate) fn pinch_zoom(&self, webview_id: WebViewId) -> f32 {
        self.webview_renderers
            .get(&webview_id)
            .map(|webview_renderer| webview_renderer.pinch_zoom().zoom_factor().0)
            .unwrap_or(1.)
    }

    pub(crate) fn device_pixels_per_page_pixel(
        &self,
        webview_id: WebViewId,
    ) -> Scale<f32, CSSPixel, DevicePixel> {
        self.webview_renderers
            .get(&webview_id)
            .map(WebViewRenderer::device_pixels_per_page_pixel)
            .unwrap_or_default()
    }

    pub(crate) fn request_screenshot(
        &self,
        webview_id: WebViewId,
        rect: Option<WebViewRect>,
        callback: Box<dyn FnOnce(Result<RgbaImage, ScreenshotCaptureError>) + 'static>,
    ) {
        let Some(webview) = self.webview_renderers.get(&webview_id) else {
            return;
        };

        let rect = rect.map(|rect| rect.as_device_rect(webview.device_pixels_per_page_pixel()));
        self.screenshot_taker
            .request_screenshot(webview_id, rect, callback);
        self.send_to_constellation(EmbedderToConstellationMessage::RequestScreenshotReadiness(
            webview_id,
        ));
    }

    pub(crate) fn notify_input_event_handled(
        &mut self,
        webview_id: WebViewId,
        input_event_id: InputEventId,
        result: InputEventResult,
    ) {
        let Some(webview_renderer) = self.webview_renderers.get_mut(&webview_id) else {
            warn!("Handled input event for unknown webview: {webview_id}");
            return;
        };
        webview_renderer.notify_input_event_handled(&self.needs_repaint, input_event_id, result);
    }

    pub(crate) fn refresh_cursor(&self) {
        let Some(last_mouse_move_position) = self.last_mouse_move_position else {
            return;
        };

        let Some(hit_test_result) = Self::hit_test_at_point_with_api_and_document(
            &self.webrender_api,
            self.webrender_document,
            last_mouse_move_position,
        )
        .first()
        .filter(|hit| hit.scroll_bar == 0)
        .cloned() else {
            return;
        };

        if let Err(error) = self.embedder_to_constellation_sender.send(
            EmbedderToConstellationMessage::RefreshCursor(hit_test_result.pipeline_id),
        ) {
            warn!("Sending event to constellation failed ({:?}).", error);
        }
    }

    pub(crate) fn handle_new_webrender_frame_ready(&self, repaint_needed: bool) {
        if repaint_needed {
            self.refresh_cursor()
        }

        if repaint_needed || self.animation_callbacks_running() {
            self.set_needs_repaint(RepaintReason::NewWebRenderFrame);
        }

        // Changed for Sanderling: a frame that looks like the last one is not painted, but animations
        // go on. The page relies on us for its next frame, as it has sent a display list.
        if !repaint_needed && !self.animating_webviews().is_empty() {
            self.wants_early_tick.set(true);
        }

        // If we received a new frame and a repaint isn't necessary, it may be that this
        // is the last frame that was pending. In that case, trigger a manual repaint so
        // that the screenshot can be taken at the end of the repaint procedure.
        if !repaint_needed {
            self.screenshot_taker
                .maybe_trigger_paint_for_screenshot(self);
        }
    }

    pub(crate) fn webviews_needing_repaint(&self) -> Vec<WebViewId> {
        if self.needs_repaint() {
            self.webview_renderers
                .values()
                .map(|webview_renderer| webview_renderer.id)
                .collect()
        } else {
            Vec::new()
        }
    }

    pub(crate) fn scroll_trees_memory_usage(
        &self,
        ops: &mut malloc_size_of::MallocSizeOfOps,
    ) -> usize {
        self.webview_renderers
            .values()
            .map(|renderer| renderer.scroll_trees_memory_usage(ops))
            .sum::<usize>()
    }
}

/// A struct that is reponsible for delaying frame requests until all new canvas images
/// for a particular "update the rendering" call in the `ScriptThread` have been
/// sent to WebRender.
///
/// These images may be updated in WebRender asynchronously in the canvas task. A frame
/// is then requested if:
///
///  - The renderer has received a GenerateFrame message from a `ScriptThread`.
///  - All pending image updates have finished and have been noted in the [`FrameDelayer`].
#[derive(Default)]
pub(crate) struct FrameDelayer {
    /// The latest [`Epoch`] of canvas images that have been sent to WebRender. Note
    /// that this only records the `Epoch`s for canvases and only ones that are involved
    /// in "update the rendering".
    image_epochs: FxHashMap<ImageKey, Epoch>,
    /// A map of all pending canvas images. Sanderling: with every [`Epoch`] that is on its way,
    /// oldest first.
    pending_canvas_images: FxHashMap<ImageKey, SmallVec<[Epoch; 2]>>,
    /// Sanderling: WebGL canvases that have shown a picture. The page may prepare the next frame
    /// while the graphics card draws the current one, so that both work at the same time. Until a
    /// newer picture has come, the one before is shown.
    drawn_ahead: FxHashSet<ImageKey>,
    /// Sanderling: a picture has come, and a newer one is on its way already.
    has_older_picture: bool,
    /// Whether or not we have a pending frame.
    pub(crate) pending_frame: bool,
    /// A list of pipelines that should be notified when we are no longer waiting for
    /// canvas images.
    waiting_pipelines: FxHashSet<PipelineId>,
}

/// Sanderling: what a [`FrameDelayer`] knows about the canvases of a page.
#[derive(Default)]
pub(crate) struct MovedCanvases {
    epochs: Vec<(ImageKey, Epoch)>,
    pending: Vec<(ImageKey, SmallVec<[Epoch; 2]>)>,
    drawn_ahead: Vec<ImageKey>,
    waiting_pipelines: Vec<PipelineId>,
    has_pending_frame: bool,
}

impl FrameDelayer {
    /// Sanderling: takes away what belongs to a page that goes to another painter.
    pub(crate) fn take_canvases(
        &mut self,
        images: &[ImageKey],
        pipelines: &FxHashSet<PipelineId>,
    ) -> MovedCanvases {
        let mut moved = MovedCanvases::default();
        for key in images {
            moved.epochs.extend(self.image_epochs.remove_entry(key));
            moved
                .pending
                .extend(self.pending_canvas_images.remove_entry(key));
            moved.drawn_ahead.extend(self.drawn_ahead.take(key));
        }
        moved.waiting_pipelines = self
            .waiting_pipelines
            .extract_if(|pipeline_id| pipelines.contains(pipeline_id))
            .collect();
        moved.has_pending_frame = self.pending_frame && !moved.pending.is_empty();
        // Whoever takes the page away asks for a frame anyway.
        self.pending_frame &= self.is_waiting();
        moved
    }

    pub(crate) fn put_canvases(&mut self, moved: MovedCanvases) {
        self.image_epochs.extend(moved.epochs);
        self.pending_canvas_images.extend(moved.pending);
        self.drawn_ahead.extend(moved.drawn_ahead);
        self.waiting_pipelines.extend(moved.waiting_pipelines);
        self.pending_frame |= moved.has_pending_frame;
    }

    pub(crate) fn delete_image(&mut self, image_key: ImageKey) {
        self.image_epochs.remove(&image_key);
        self.pending_canvas_images.remove(&image_key);
        self.drawn_ahead.remove(&image_key);
    }

    pub(crate) fn update_image(&mut self, image_key: ImageKey, epoch: Epoch, is_webgl: bool) {
        self.image_epochs.insert(image_key, epoch);
        if is_webgl {
            self.drawn_ahead.insert(image_key);
        }
        let Entry::Occupied(mut entry) = self.pending_canvas_images.entry(image_key) else {
            return;
        };
        let count = entry.get().len();
        entry.get_mut().retain(|waiting| *waiting > epoch);
        if entry.get().is_empty() {
            entry.remove();
        } else if entry.get().len() < count {
            self.has_older_picture = true;
        }
    }

    /// Sanderling: returns whether the page can go on with its next frame at once.
    pub(crate) fn add_delay(
        &mut self,
        pipeline_id: PipelineId,
        canvas_epoch: Epoch,
        image_keys: Vec<ImageKey>,
    ) -> bool {
        let mut can_go_on = true;
        for image_key in image_keys.into_iter() {
            // If we've already seen the necessary epoch for this image, do not
            // start waiting for it.
            if self
                .image_epochs
                .get(&image_key)
                .is_some_and(|epoch_seen| *epoch_seen >= canvas_epoch)
            {
                continue;
            }
            let waiting = self.pending_canvas_images.entry(image_key).or_default();
            can_go_on &= waiting.is_empty() && self.drawn_ahead.contains(&image_key);
            waiting.push(canvas_epoch);
        }
        if !can_go_on {
            self.waiting_pipelines.insert(pipeline_id);
        }
        can_go_on
    }

    pub(crate) fn needs_new_frame(&self) -> bool {
        self.pending_frame &&
            (self.pending_canvas_images.is_empty() ||
                self.has_older_picture &&
                    self.pending_canvas_images
                        .keys()
                        .all(|key| self.drawn_ahead.contains(key)))
    }

    /// Sanderling: whether pictures are on their way.
    pub(crate) fn is_waiting(&self) -> bool {
        !self.pending_canvas_images.is_empty()
    }

    /// There is a new frame. Sanderling: another one follows when the pictures come that are still
    /// on their way.
    pub(crate) fn frame_was_generated(&mut self) {
        self.has_older_picture = false;
        self.pending_frame = self.is_waiting();
    }

    pub(crate) fn set_pending_frame(&mut self, value: bool) {
        self.pending_frame = value;
    }

    pub(crate) fn take_waiting_pipelines(&mut self) -> Vec<PipelineId> {
        self.waiting_pipelines.drain().collect()
    }
}

/// The paint status of a particular pipeline in a [`Painter`]. This is used to trigger metrics
/// in script (via the constellation) when display lists are received.
///
/// See <https://w3c.github.io/paint-timing/#first-contentful-paint>.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum PaintMetricState {
    /// The painter is still waiting to process a display list which triggers this metric.
    Waiting,
    /// The painter has processed the display list which will trigger this event, marked the Servo
    /// instance ready to paint, and is waiting for the given epoch to actually be rendered.
    /// Carries the paint timing info of the display list that triggered this metric.
    Seen(
        WebRenderEpoch,
        bool, /* first_reflow */
        PaintTimingInfo,
    ),
    /// The metric has been sent to the constellation and no more work needs to be done.
    Sent,
}

/// Sanderling: more often than this, nothing is drawn until the window is closed. Something that a
/// page does must not lead to the browser drawing it.
const MOST_CRASHES: u32 = 20;

fn start_here(
    painter_id: PainterId,
    paint_proxy: PaintProxy,
    gl: Rc<dyn gleam::gl::Gl>,
    size: webrender_api::units::DeviceIntSize,
    handlers: Box<WebRenderExternalImageHandlers>,
) -> (Api, DocumentId, webrender::Renderer) {
    let notifier = Box::new(RenderNotifier::new(painter_id, paint_proxy));
    let (mut renderer, sender) = start_webrender(gl, notifier, painter_id, None);
    renderer.set_external_image_handler(handlers);
    let api = sender.create_api_by_client(painter_id.into());
    let document = api.add_document(size);
    (Api::Here(api), document, renderer)
}

/// Sanderling: starts WebRender with the OpenGL context that is current.
pub(crate) fn start_webrender(
    gl: Rc<dyn gleam::gl::Gl>,
    notifier: Box<dyn webrender_api::RenderNotifier>,
    painter_id: PainterId,
    cached_programs: Option<Rc<webrender::ProgramCache>>,
) -> (webrender::Renderer, RenderApiSender) {
    let clear_color = servo_config::pref!(shell_background_color_rgba);
    let clear_color = ColorF::new(
        clear_color[0] as f32,
        clear_color[1] as f32,
        clear_color[2] as f32,
        clear_color[3] as f32,
    );

    // Use same texture upload method as Gecko with ANGLE:
    // https://searchfox.org/mozilla-central/source/gfx/webrender_bindings/src/bindings.rs#1215-1219
    let upload_method = if gl.get_string(RENDERER).starts_with("ANGLE") {
        UploadMethod::Immediate
    } else {
        UploadMethod::PixelBuffer(ONE_TIME_USAGE_HINT)
    };
    let worker_threads = std::thread::available_parallelism()
        .map(|i| i.get())
        .unwrap_or(pref!(thread_pool_fallback_workers) as usize)
        .min(pref!(thread_pool_webrender_workers_max).max(1) as usize);
    let workers = Some(Arc::new(
        rayon::ThreadPoolBuilder::new()
            .num_threads(worker_threads)
            .thread_name(|idx| format!("WRWorker#{}", idx))
            .start_handler(|_| {
                servo_base::threadboost::boost_thread(
                    ThreadPriority::Elevated,
                    BoostAffinity::Boost,
                )
            })
            .build()
            .expect("Unable to initialize WebRender worker pool."),
    ));

    webrender::create_webrender_instance(
        gl,
        notifier,
        webrender::WebRenderOptions {
            // We force the use of optimized shaders here because rendering is broken
            // on Android emulators with unoptimized shaders. This is due to a known
            // issue in the emulator's OpenGL emulation layer.
            // See: https://github.com/servo/servo/issues/31726
            use_optimized_shaders: true,
            resource_override_path: opts::get().shaders_path.clone(),
            debug_flags: webrender::DebugFlags::empty(),
            precache_flags: if pref!(gfx_precache_shaders) {
                ShaderPrecacheFlags::FULL_COMPILE
            } else {
                ShaderPrecacheFlags::empty()
            },
            enable_aa: pref!(gfx_text_antialiasing_enabled),
            enable_subpixel_aa: pref!(gfx_subpixel_text_antialiasing_enabled),
            allow_texture_swizzling: pref!(gfx_texture_swizzling_enabled),
            enable_dithering: true,
            clear_color,
            upload_method,
            workers,
            size_of_op: Some(servo_allocator::usable_size),
            // This ensures that we can use the `PainterId` as the `IdNamespace`, which allows mapping
            // from `FontKey`, `FontInstanceKey`, and `ImageKey` back to `PainterId`.
            namespace_alloc_by_client: true,
            render_backend_hooks: Some(Box::new(BoostWebRenderThread)),
            scene_builder_hooks: Some(Box::new(BoostWebRenderThread)),
            shared_font_namespace: Some(painter_id.into()),
            cached_programs,
            ..Default::default()
        },
        None,
    )
    .expect("Unable to initialize WebRender.")
}

/// Hook implementation to boost webrender thread priority.
struct BoostWebRenderThread;

impl RenderBackendHooks for BoostWebRenderThread {
    fn init_thread(&self) {
        servo_base::threadboost::boost_thread(ThreadPriority::Elevated, BoostAffinity::Boost);
    }
}

impl SceneBuilderHooks for BoostWebRenderThread {
    fn register(&self) {
        servo_base::threadboost::boost_thread(ThreadPriority::Elevated, BoostAffinity::Boost);
    }

    fn pre_scene_build(&self) {}

    fn pre_scene_swap(&self) {}

    fn post_scene_swap(
        &self,
        _document_id: &Vec<DocumentId>,
        _info: webrender::PipelineInfo,
        _schedule_frame: bool,
    ) {
    }

    fn post_resource_update(&self, _document_ids: &Vec<DocumentId>) {}

    fn post_empty_scene_build(&self) {}

    fn poke(&self) {}

    fn deregister(&self) {}
}
