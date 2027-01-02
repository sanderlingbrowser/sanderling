/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, Ref, RefCell, RefMut};
use std::collections::HashMap;
use std::env;
use std::fs::create_dir_all;
use std::rc::Rc;
use std::sync::Arc;
#[cfg(feature = "webgl")]
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use bitflags::bitflags;
use crossbeam_channel::Sender;
use dpi::PhysicalSize;
use embedder_traits::{
    EventLoopWaker, InputEventAndId, InputEventId, InputEventResult, PipelineRect,
    ScreenshotCaptureError, Scroll, ShutdownState, ViewportDetails, WebViewPoint, WebViewRect,
    painter_notes,
};
use euclid::{Scale, Size2D};
use image::RgbaImage;
use log::{debug, warn};
use paint_api::rendering_context::RenderingContext;
use paint_api::{
    Drawer, ImageUpdate, OwnKeys, PaintMessage, PaintProxy, WebRenderExternalImageIdManager,
    WebViewTrait,
};
use profile_traits::mem::{
    ProcessReports, ProfilerRegistration, Report, ReportKind, perform_memory_report,
};
use profile_traits::path;
use profile_traits::time::{self as profile_time};
use rustc_hash::FxHashMap;
use servo_base::generic_channel::{self, GenericSender, RoutedReceiver};
use servo_base::Epoch;
use servo_base::id::{PainterId, PipelineId, WebViewId};
#[cfg(feature = "webgl")]
use servo_canvas_traits::webgl::WebGLThreads;
use servo_config::pref;
use servo_constellation_traits::EmbedderToConstellationMessage;
use servo_geometry::DeviceIndependentPixel;
use smallvec::SmallVec;
use style_traits::CSSPixel;
#[cfg(feature = "webgl")]
use webgl::WebGLComm;
#[cfg(feature = "webgl")]
use webgl::webgl_thread::WebGLFronts;
use webrender::{MemoryReport};
use webrender_api::units::{DevicePixel, DevicePoint, DeviceRect};
use webrender_api::{FontInstanceKey, FontKey, ImageKey};
#[cfg(feature = "webxr")]
use webxr::WebXrRegistry;

use crate::InitialPaintState;
use crate::painter::Painter;
use crate::webview_renderer::UnknownWebView;

/// An option to control what kind of WebRender debugging is enabled while Servo is running.
#[derive(Copy, Clone)]
pub enum WebRenderDebugOption {
    Profiler,
    TextureCacheDebug,
    RenderTargetDebug,
}

/// Keeps track of all webgl related elements
#[cfg(feature = "webgl")]
pub struct WebGLPaint {
    /// The [`WebGLThreads`] for this renderer.
    webgl_threads: WebGLThreads,

    /// A [`JoinHandle`] for joining the WebGL thread once the exit message is sent.
    webgl_join_handle: Cell<Option<JoinHandle<()>>>,

    /// The last finished picture of each WebGL canvas.
    pub(crate) fronts: WebGLFronts,
}

#[cfg(feature = "webgl")]
impl WebGLPaint {
    fn shutdown(&self) {
        self.webgl_threads.exit();
        if let Some(webgl_join_handle) = self.webgl_join_handle.take() &&
            webgl_join_handle.join().is_err()
        {
            warn!("Could not join WebGLThread.");
        }
    }
}

/// [`Paint`] is Servo's rendering subsystem. It has a few responsibilities:
///
/// 1. Maintain a WebRender instance for each [`RenderingContext`] that Servo knows about.
///    [`RenderingContext`]s are per-`WebView`, but more than one `WebView` can use the same
///    [`RenderingContext`]. This allows multiple `WebView`s to share the same WebRender
///    instance which is more efficient. This is useful for tabbed web browsers.
/// 2. Receive display lists from the layout of all of the currently active `Pipeline`s
///    (frames). These display lists are sent to WebRender, and new frames are generated.
///    Once the frame is ready the [`Painter`] for the WebRender instance will ask libservo
///    to inform the embedder that a new frame is ready so that it can trigger a paint.
/// 3. Drive animation and animation callback updates. Animation updates should ideally be
///    coordinated with the system vsync signal, so the `RefreshDriver` is exposed in the
///    API to allow the embedder to do this. The [`Painter`] then asks its `WebView`s to
///    update their rendering, which triggers layouts.
/// 4. Eagerly handle scrolling and touch events. In order to avoid latency when handling
///    these kind of actions, each [`Painter`] will eagerly process touch events and
///    perform panning and zooming operations on their WebRender contents -- informing the
///    WebView contents asynchronously.
///
/// `Paint` and all of its contained structs should **never** block on the Constellation,
/// because sometimes the Constellation blocks on us.
pub struct Paint {
    /// All of the [`Painters`] for this [`Paint`]. Each [`Painter`] handles painting to
    /// a single [`RenderingContext`].
    painters: Vec<Rc<RefCell<Painter>>>,

    /// Sanderling: where pages are that are not with the painter that they started with any more.
    /// They stay here after they have closed, for the messages about them that are on their way.
    moved_webviews: FxHashMap<WebViewId, PainterId>,

    /// Sanderling: the page for which each image key was made.
    image_owners: RefCell<FxHashMap<ImageKey, WebViewId>>,

    /// Sanderling: the number of the next key for pages that started with a painter. They go on
    /// needing keys when it is gone and they are with another one.
    next_keys: RefCell<FxHashMap<PainterId, u32>>,

    /// A [`PaintProxy`] which can be used to allow other parts of Servo to communicate
    /// with this [`Paint`].
    pub(crate) paint_proxy: PaintProxy,

    /// An [`EventLoopWaker`] used to wake up the main embedder event loop when the renderer needs
    /// to run.
    pub(crate) event_loop_waker: Box<dyn EventLoopWaker>,

    /// Tracks whether we are in the process of shutting down, or have shut down and
    /// should shut down `Paint`. This is shared with the `Servo` instance.
    shutdown_state: Rc<Cell<ShutdownState>>,

    /// The port on which we receive messages.
    paint_receiver: RoutedReceiver<PaintMessage>,

    /// The channel on which messages can be sent to the constellation.
    pub(crate) embedder_to_constellation_sender: Sender<EmbedderToConstellationMessage>,

    /// The [`WebRenderExternalImageIdManager`] used to generate new `ExternalImageId`s.
    webrender_external_image_id_manager: WebRenderExternalImageIdManager,

    #[cfg(feature = "webgl")]
    /// Keeps track of all webgl related elements.
    pub(crate) webgl_paint: WebGLPaint,

    /// Sanderling: starts a process that draws, see [`crate::apart`].
    pub(crate) start_drawing: Option<crate::apart::Start>,

    /// The channel on which messages can be sent to the time profiler.
    time_profiler_chan: profile_time::ProfilerChan,

    /// A handle to the memory profiler which will automatically unregister
    /// when it's dropped.
    _mem_profiler_registration: ProfilerRegistration,

    /// Some XR devices want to run on the main thread.
    #[cfg(feature = "webxr")]
    webxr_main_thread: RefCell<webxr::MainThreadRegistry>,

}

/// Why we need to be repainted. This is used for debugging.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct RepaintReason(u8);

bitflags! {
    impl RepaintReason: u8 {
        /// We're performing the single repaint in headless mode.
        const ReadyForScreenshot = 1 << 0;
        /// We're performing a repaint to run an animation.
        const ChangedAnimationState = 1 << 1;
        /// A new WebRender frame has arrived.
        const NewWebRenderFrame = 1 << 2;
        /// The window has been resized and will need to be synchronously repainted.
        const Resize = 1 << 3;
        /// A fling has started and a repaint needs to happen to process the animation.
        const StartedFlinging = 1 << 4;
        /// A blinking text caret requires a redraw.
        const BlinkingCaret = 1 << 5;
        /// The observers of the refresh driver wait for a paint after the next frame start.
        const FrameStart = 1 << 6;
    }
}

impl Paint {
    pub fn new(state: InitialPaintState) -> Rc<RefCell<Self>> {
        let registration = state.mem_profiler_chan.prepare_memory_reporting(
            "paint".into(),
            state.paint_proxy.clone(),
            PaintMessage::CollectMemoryReport,
        );

        let webrender_external_image_id_manager = WebRenderExternalImageIdManager::default();
        #[cfg(feature = "webgl")]
        let WebGLComm {
            webgl_threads,
            fronts,
            #[cfg(feature = "webxr")]
            webxr_layer_grand_manager,
            join_handle: webgl_join_handle,
        } = WebGLComm::new(
            state.paint_proxy.cross_process_paint_api.clone(),
            webrender_external_image_id_manager.clone(),
            state.start_webgl,
        );

        // Create the WebXR main thread.
        #[cfg(feature = "webxr")]
        let mut webxr_main_thread = webxr::MainThreadRegistry::new(
            state.event_loop_waker.clone(),
            webxr_layer_grand_manager,
        )
        .expect("Failed to create WebXR device registry");
        #[cfg(feature = "webxr")]
        webxr_main_thread.register_fallback(webxr::inline::InlineDiscovery);

        #[cfg(feature = "webgl")]
        let webgl_paint = WebGLPaint {
            webgl_threads,
            webgl_join_handle: Cell::new(Some(webgl_join_handle)),
            fronts,
        };
        Rc::new(RefCell::new(Paint {
            painters: Default::default(),
            moved_webviews: Default::default(),
            image_owners: Default::default(),
            next_keys: Default::default(),
            paint_proxy: state.paint_proxy,
            event_loop_waker: state.event_loop_waker,
            shutdown_state: state.shutdown_state,
            paint_receiver: state.receiver,
            embedder_to_constellation_sender: state.embedder_to_constellation_sender.clone(),
            webrender_external_image_id_manager,
            #[cfg(feature = "webgl")]
            webgl_paint,
            start_drawing: state.start_drawing,
            time_profiler_chan: state.time_profiler_chan,
            _mem_profiler_registration: registration,
            #[cfg(feature = "webxr")]
            webxr_main_thread: RefCell::new(webxr_main_thread),
        }))
    }

    #[cfg(feature = "webxr")]
    pub fn register_webxr_registry(&self, registry: Box<dyn WebXrRegistry>) {
        let mut webxr_main_thread = self.webxr_main_thread.borrow_mut();
        registry.register(&mut webxr_main_thread)
    }

    pub fn register_rendering_context(
        &mut self,
        rendering_context: Rc<dyn RenderingContext>,
    ) -> PainterId {
        if let Some(painter_id) = self.painters.iter().find_map(|painter| {
            let painter = painter.borrow();
            if Rc::ptr_eq(&painter.rendering_context, &rendering_context) {
                Some(painter.painter_id)
            } else {
                None
            }
        }) {
            return painter_id;
        }

        let painter = Painter::new(rendering_context.clone(), self);
        let painter_id = painter.painter_id;
        self.next_keys.get_mut().insert(painter_id, 1);
        self.painters.push(Rc::new(RefCell::new(painter)));

        painter_id
    }

    /// Added for Sanderling: gets ready for pages in this context before there is one.
    pub fn prepare_rendering_context(&mut self, rendering_context: Rc<dyn RenderingContext>) {
        if self.shutdown_state() != ShutdownState::NotShuttingDown {
            return;
        }
        let painter_id = self.register_rendering_context(rendering_context);
        let mut painter = self.painter_mut(painter_id);
        if !painter.wants_warm_up {
            painter.wants_warm_up = true;
            self.event_loop_waker.wake();
        }
    }

    /// Added for Sanderling: for a context without a page that is about to go.
    pub fn forget_rendering_context(&mut self, rendering_context: &Rc<dyn RenderingContext>) {
        self.painters.retain(|painter| {
            let mut painter = painter.borrow_mut();
            !painter.is_empty() || !Rc::ptr_eq(&painter.rendering_context, rendering_context)
        });
    }

    /// Sanderling: the painter that has this page now.
    fn painter_of(&self, webview_id: WebViewId) -> PainterId {
        match self.moved_webviews.get(&webview_id) {
            Some(painter_id) => *painter_id,
            None => webview_id.into(),
        }
    }

    /// Added for Sanderling: shows a page in another context from now on. It goes on as it was.
    /// Not to be called while Servo is running a delegate.
    pub fn move_webview(
        &mut self,
        webview_id: WebViewId,
        rendering_context: Rc<dyn RenderingContext>,
    ) {
        if self.shutdown_state() != ShutdownState::NotShuttingDown {
            return;
        }
        let old = self.painter_of(webview_id);
        let new = self.register_rendering_context(rendering_context);
        if old == new || self.maybe_painter(old).is_none() {
            return;
        }

        // Fonts come first, as they can stay if there is nothing to move.
        let first = webview_id.into();
        if !self.painter(new).has_fonts_of(first) {
            let fonts = self.painter(old).export_fonts(first);
            self.painter_mut(new).add_fonts_of(first, fonts);
        }
        let images = self
            .image_owners
            .get_mut()
            .iter()
            .filter(|(_, owner)| **owner == webview_id)
            .map(|(key, _)| *key)
            .collect();
        let Some(moved) = self.painter_mut(old).take_webview(webview_id, images) else {
            return;
        };
        self.moved_webviews.insert(webview_id, new);
        self.painter_mut(new).put_webview(webview_id, moved);
        if self.painter_mut(old).is_empty() {
            self.remove_painter(old);
        }
    }

    /// Sanderling: all painters that have the fonts of pages that started with `first`.
    fn painters_with_fonts_of(&self, first: PainterId) -> impl Iterator<Item = RefMut<'_, Painter>> {
        self.painters
            .iter()
            .map(|painter| painter.borrow_mut())
            .filter(move |painter| painter.has_fonts_of(first))
    }

    /// Sanderling: each image is with the painter that has its page now.
    fn update_images(&self, painter_id: PainterId, updates: SmallVec<[ImageUpdate; 1]>) {
        let mut owners = self.image_owners.borrow_mut();
        // Nearly always.
        if self.moved_webviews.is_empty() {
            for update in &updates {
                if let ImageUpdate::DeleteImage(key) | ImageUpdate::DeleteSnapshot(key) = update {
                    owners.remove(key);
                    self.webrender_external_image_id_manager.forget_webgl_key(key);
                }
            }
            if let Some(mut painter) = self.maybe_painter_mut(painter_id) {
                painter.update_images(updates);
            }
            return;
        }

        let mut by_painter: SmallVec<[(PainterId, SmallVec<[ImageUpdate; 1]>); 1]> =
            SmallVec::new();
        let mut is_redraw = false;
        for update in updates {
            let owner = match &update {
                ImageUpdate::AddImage(key, ..) |
                ImageUpdate::AddSnapshot(key) |
                ImageUpdate::UpdateImage(key, ..) |
                ImageUpdate::UpdateImageForAnimation(key, _) => owners.get(key).copied(),
                ImageUpdate::DeleteImage(key) | ImageUpdate::DeleteSnapshot(key) => {
                    self.webrender_external_image_id_manager.forget_webgl_key(key);
                    owners.remove(key)
                },
                ImageUpdate::Redraw => {
                    is_redraw = true;
                    continue;
                },
            };
            let painter_id = owner.map_or(painter_id, |owner| self.painter_of(owner));
            match by_painter.iter_mut().find(|(id, _)| *id == painter_id) {
                Some((_, updates)) => updates.push(update),
                None => by_painter.push((painter_id, [update].into())),
            }
        }
        for (painter_id, mut updates) in by_painter {
            if is_redraw {
                updates.push(ImageUpdate::Redraw);
            }
            if let Some(mut painter) = self.maybe_painter_mut(painter_id) {
                painter.update_images(updates);
            }
        }
    }

    /// Sanderling: a number for the key of an image or a font. None if there never was such a
    /// painter.
    fn next_key(&self, first: PainterId) -> Option<u32> {
        let mut next_keys = self.next_keys.borrow_mut();
        let next = next_keys.get_mut(&first)?;
        let key = *next;
        *next += 1;
        Some(key)
    }

    /// `keys` are those of the page process that it is for.
    fn generate_image_key(&self, webview_id: WebViewId, keys: Option<&OwnKeys>) -> ImageKey {
        let first: PainterId = webview_id.into();
        let Some(number) = self.next_key(first) else {
            return ImageKey::new(first.into(), 0);
        };
        let key = ImageKey::new(first.into(), number);
        self.image_owners.borrow_mut().insert(key, webview_id);
        if let Some(keys) = keys {
            keys.add(key.0, key.1);
        }
        key
    }

    fn remove_painter(&mut self, painter_id: PainterId) {
        self.painters
            .retain(|painter| painter.borrow().painter_id != painter_id);
    }

    pub(crate) fn maybe_painter<'a>(&'a self, painter_id: PainterId) -> Option<Ref<'a, Painter>> {
        self.painters
            .iter()
            .map(|painter| painter.borrow())
            .find(|painter| painter.painter_id == painter_id)
    }

    pub(crate) fn painter<'a>(&'a self, painter_id: PainterId) -> Ref<'a, Painter> {
        self.maybe_painter(painter_id)
            .expect("painter_id not found")
    }

    pub(crate) fn maybe_painter_mut<'a>(
        &'a self,
        painter_id: PainterId,
    ) -> Option<RefMut<'a, Painter>> {
        self.painters
            .iter()
            .map(|painter| painter.borrow_mut())
            .find(|painter| painter.painter_id == painter_id)
    }

    pub(crate) fn painter_mut<'a>(&'a self, painter_id: PainterId) -> RefMut<'a, Painter> {
        self.maybe_painter_mut(painter_id)
            .expect("painter_id not found")
    }

    pub fn painter_id(&self) -> PainterId {
        self.painters[0].borrow().painter_id
    }

    pub fn rendering_context_size(&self, painter_id: PainterId) -> Size2D<u32, DevicePixel> {
        self.painter(painter_id).rendering_context.size2d()
    }

    #[cfg(feature = "webgl")]
    pub fn webgl_threads(&self) -> WebGLThreads {
        self.webgl_paint.webgl_threads.clone()
    }

    /// Sanderling: where the painters find what canvases show.
    #[cfg(feature = "webgl")]
    pub fn canvas_fronts(&self) -> WebGLFronts {
        self.webgl_paint.fronts.clone()
    }

    pub fn webrender_external_image_id_manager(&self) -> WebRenderExternalImageIdManager {
        self.webrender_external_image_id_manager.clone()
    }

    pub fn webxr_running(&self) -> bool {
        #[cfg(feature = "webxr")]
        {
            self.webxr_main_thread.borrow().running()
        }
        #[cfg(not(feature = "webxr"))]
        {
            false
        }
    }

    #[cfg(feature = "webxr")]
    pub fn webxr_main_thread_registry(&self) -> webxr_api::Registry {
        self.webxr_main_thread.borrow().registry()
    }

    pub fn webviews_needing_repaint(&self) -> Vec<WebViewId> {
        self.painters
            .iter()
            .flat_map(|painter| painter.borrow().webviews_needing_repaint())
            .collect()
    }

    pub fn finish_shutting_down(&self) {
        // Drain paint port, sometimes messages contain channels that are blocking
        // another thread from finishing (i.e. SetFrameTree).
        while self.paint_receiver.try_recv().is_ok() {}

        #[cfg(feature = "webgl")]
        self.webgl_paint.shutdown();

        // Tell the profiler, memory profiler, and scrolling timer to shut down.
        if let Some((sender, receiver)) = generic_channel::channel() {
            self.time_profiler_chan
                .send(profile_time::ProfilerMsg::Exit(sender));
            let _ = receiver.recv();
        }
    }

    fn handle_browser_message(&self, msg: PaintMessage) {
        trace_msg_from_constellation!(msg, "{msg:?}");

        match self.shutdown_state() {
            ShutdownState::NotShuttingDown => {},
            ShutdownState::ShuttingDown => {
                self.handle_browser_message_while_shutting_down(msg);
                return;
            },
            ShutdownState::FinishedShuttingDown => {
                // Messages to Paint are ignored after shutdown is complete.
                return;
            },
        }

        match msg {
            PaintMessage::CollectMemoryReport(sender) => {
                self.collect_memory_report(sender);
            },
            PaintMessage::ChangeRunningAnimationsState(
                webview_id,
                pipeline_id,
                animation_state,
            ) => {
                if let Some(mut painter) = self.maybe_painter_mut(self.painter_of(webview_id)) {
                    painter.change_running_animations_state(
                        webview_id,
                        pipeline_id,
                        animation_state,
                    );
                }
            },
            PaintMessage::SetFrameTreeForWebView(webview_id, frame_tree) => {
                if let Some(mut painter) = self.maybe_painter_mut(self.painter_of(webview_id)) {
                    painter.set_frame_tree_for_webview(&frame_tree);
                }
            },
            PaintMessage::SetThrottled(webview_id, pipeline_id, throttled) => {
                if let Some(mut painter) = self.maybe_painter_mut(self.painter_of(webview_id)) {
                    painter.set_throttled(webview_id, pipeline_id, throttled);
                }
            },
            PaintMessage::PipelineExited(webview_id, pipeline_id, pipeline_exit_source) => {
                if let Some(mut painter) = self.maybe_painter_mut(self.painter_of(webview_id)) {
                    painter.notify_pipeline_exited(webview_id, pipeline_id, pipeline_exit_source);
                }
            },
            PaintMessage::NewWebRenderFrameReady(..) => {
                unreachable!("New WebRender frames should be handled in the caller.");
            },
            PaintMessage::DrawingProcessEnded(painter_id, was_able) => {
                if let Some(mut painter) = self.maybe_painter_mut(painter_id) {
                    // It has not seen anything yet if it was not able to draw.
                    let start = self.start_drawing.filter(|_| was_able);
                    let fronts = self.webgl_paint.fronts.clone();
                    painter.draw_again(start, self.paint_proxy.clone(), fronts);
                }
            },
            PaintMessage::SendInitialTransaction(webview_id, pipeline_id) => {
                if let Some(mut painter) = self.maybe_painter_mut(self.painter_of(webview_id)) {
                    painter.send_initial_pipeline_transaction(webview_id, pipeline_id);
                }
            },
            PaintMessage::ScrollNodeByDelta(
                webview_id,
                pipeline_id,
                offset,
                external_scroll_id,
            ) => {
                if let Some(mut painter) = self.maybe_painter_mut(self.painter_of(webview_id)) {
                    painter.scroll_node_by_delta(
                        webview_id,
                        pipeline_id,
                        offset,
                        external_scroll_id,
                    );
                }
            },
            PaintMessage::ScrollViewportByDelta(webview_id, delta) => {
                if let Some(mut painter) = self.maybe_painter_mut(self.painter_of(webview_id)) {
                    painter.scroll_viewport_by_delta(webview_id, delta);
                }
            },
            PaintMessage::UpdateEpoch {
                webview_id,
                pipeline_id,
                epoch,
            } => {
                if let Some(mut painter) = self.maybe_painter_mut(self.painter_of(webview_id)) {
                    painter.update_epoch(webview_id, pipeline_id, epoch);
                }
            },
            PaintMessage::PainterNote(note) => painter_notes::receive(note),
            // Without processes, everybody may use all images.
            PaintMessage::TakeOverImage(..) => {},
            PaintMessage::VisibleAreaReport(webview_id, pipeline_id, visible_area) => {
                if let Some(mut painter) = self.maybe_painter_mut(self.painter_of(webview_id)) {
                    painter.handle_visible_area_report(webview_id, pipeline_id, visible_area);
                }
            },
            PaintMessage::SendDisplayList {
                webview_id,
                display_list_descriptor,
                display_list_info,
                display_list_data,
            } => {
                if let Some(mut painter) = self.maybe_painter_mut(self.painter_of(webview_id)) {
                    painter.handle_new_display_list(
                        webview_id,
                        display_list_descriptor,
                        display_list_info,
                        display_list_data,
                    );
                }
            },
            PaintMessage::GenerateFrame(webview_ids) => {
                let mut painter_ids: SmallVec<[PainterId; 1]> = SmallVec::new();
                for webview_id in webview_ids {
                    let painter_id = self.painter_of(webview_id);
                    if !painter_ids.contains(&painter_id) {
                        painter_ids.push(painter_id);
                    }
                }
                for painter_id in painter_ids {
                    if let Some(mut painter) = self.maybe_painter_mut(painter_id) {
                        painter.generate_frame_for_script();
                    }
                }
            },
            PaintMessage::GenerateImageKey(webview_id, result_sender, keys) => {
                self.handle_generate_image_key(webview_id, result_sender, keys);
            },
            PaintMessage::GenerateWebGLImageKey(webview_id, drawer, result_sender, keys) => {
                self.handle_generate_webgl_image_key(webview_id, drawer, result_sender, keys);
            },
            PaintMessage::GenerateImageKeys(webview_id, count, result_sender, keys) => {
                let _ = result_sender.send(self.generate_image_keys(webview_id, count, keys));
            },
            PaintMessage::GenerateImageKeysForPipeline(webview_id, pipeline_id, keys) => {
                self.handle_generate_image_keys_for_pipeline(webview_id, pipeline_id, keys);
            },
            PaintMessage::UpdateImages(painter_id, updates) => {
                self.update_images(painter_id, updates);
            },
            PaintMessage::DelayNewFrameForCanvas(
                webview_id,
                pipeline_id,
                canvas_epoch,
                image_keys,
            ) => {
                if let Some(mut painter) = self.maybe_painter_mut(self.painter_of(webview_id)) {
                    painter.delay_new_frames_for_canvas(pipeline_id, canvas_epoch, image_keys);
                }
            },
            PaintMessage::AddFont(painter_id, font_key, data, index) => {
                debug_assert!(painter_id == font_key.into());

                let data = Arc::new((**data).to_vec());
                for mut painter in self.painters_with_fonts_of(painter_id) {
                    painter.add_font(font_key, data.clone(), index);
                }
            },
            PaintMessage::AddSystemFont(painter_id, font_key, native_handle) => {
                debug_assert!(painter_id == font_key.into());

                for mut painter in self.painters_with_fonts_of(painter_id) {
                    painter.add_system_font(font_key, native_handle.clone());
                }
            },
            PaintMessage::AddFontInstance(
                painter_id,
                font_instance_key,
                font_key,
                size,
                flags,
                platform_options,
                variations,
            ) => {
                debug_assert!(painter_id == font_key.into());
                debug_assert!(painter_id == font_instance_key.into());

                for mut painter in self.painters_with_fonts_of(painter_id) {
                    painter.add_font_instance(
                        font_instance_key,
                        font_key,
                        size,
                        flags,
                        platform_options,
                        variations.clone(),
                    );
                }
            },
            PaintMessage::RemoveFonts(painter_id, keys, instance_keys) => {
                for mut painter in self.painters_with_fonts_of(painter_id) {
                    painter.remove_fonts(keys.clone(), instance_keys.clone());
                }
            },
            PaintMessage::GenerateFontKeys(
                number_of_font_keys,
                number_of_font_instance_keys,
                result_sender,
                painter_id,
            ) => {
                self.handle_generate_font_keys(
                    number_of_font_keys,
                    number_of_font_instance_keys,
                    result_sender,
                    painter_id,
                );
            },
            PaintMessage::Viewport(webview_id, viewport_description) => {
                if let Some(mut painter) = self.maybe_painter_mut(self.painter_of(webview_id)) {
                    painter.set_viewport_description(webview_id, viewport_description);
                }
            },
            PaintMessage::ScreenshotReadinessReponse(webview_id, pipelines_and_epochs) => {
                if let Some(mut painter) = self.maybe_painter_mut(self.painter_of(webview_id)) {
                    painter.handle_screenshot_readiness_reply(webview_id, pipelines_and_epochs);
                }
            },
        }
    }

    pub fn remove_webview(&mut self, webview_id: WebViewId) {
        let painter_id = self.painter_of(webview_id);
        // Of a page that has moved, the images still have to be found when they are deleted. Those
        // of others are found without this.
        if !self.moved_webviews.contains_key(&webview_id) {
            self.image_owners
                .get_mut()
                .retain(|_, owner| *owner != webview_id);
        }

        {
            let mut painter = self.painter_mut(painter_id);
            painter.remove_webview(webview_id);
            if !painter.is_empty() {
                return;
            }
        }

        self.remove_painter(painter_id);
    }

    fn collect_memory_report(&self, sender: profile_traits::mem::ReportsChan) {
        let mut memory_report = MemoryReport::default();
        for painter in &self.painters {
            memory_report += painter.borrow().report_memory();
        }

        let mut reports = vec![
            Report {
                path: path!["webrender", "fonts"],
                kind: ReportKind::ExplicitJemallocHeapSize,
                size: memory_report.fonts,
            },
            Report {
                path: path!["webrender", "images"],
                kind: ReportKind::ExplicitJemallocHeapSize,
                size: memory_report.images,
            },
            Report {
                path: path!["webrender", "display-list"],
                kind: ReportKind::ExplicitJemallocHeapSize,
                size: memory_report.display_list,
            },
        ];
        // Sanderling: textures and buffers of the graphics driver. Some of them are on the graphics
        // card, so they do not count towards the memory of the process.
        for (name, size) in [
            ("tiles", memory_report.picture_tile_textures),
            ("image-atlas", memory_report.atlas_textures),
            ("large-images", memory_report.standalone_textures),
            ("render-targets", memory_report.render_target_textures),
            ("upload-buffers", memory_report.texture_upload_pbos),
            ("upload-textures", memory_report.upload_staging_textures),
            ("upload-memory", memory_report.upload_staging_memory),
            ("vertex-data", memory_report.vertex_data_textures),
            ("depth", memory_report.depth_target_textures),
            ("frame-allocator", memory_report.frame_allocator),
        ] {
            reports.push(Report {
                path: path!["webrender-graphics", name],
                kind: ReportKind::NonExplicitSize,
                size,
            });
        }

        perform_memory_report(|ops| {
            let scroll_trees_memory_usage = self
                .painters
                .iter()
                .map(|painter| painter.borrow().scroll_trees_memory_usage(ops))
                .sum();
            reports.push(Report {
                path: path!["paint", "scroll-tree"],
                kind: ReportKind::ExplicitJemallocHeapSize,
                size: scroll_trees_memory_usage,
            });
        });

        sender.send(ProcessReports::new(reports));
    }

    /// Handle messages sent to `Paint` during the shutdown process. In general,
    /// the things `Paint` can do in this state are limited. It's very important to
    /// answer any synchronous messages though as other threads might be waiting on the
    /// results to finish their own shut down process. We try to do as little as possible
    /// during this time.
    ///
    /// When that involves generating WebRender ids, our approach here is to simply
    /// generate them, but assume they will never be used, since once shutting down
    /// `Paint` no longer does any WebRender frame generation.
    fn handle_browser_message_while_shutting_down(&self, msg: PaintMessage) {
        match msg {
            PaintMessage::PipelineExited(webview_id, pipeline_id, pipeline_exit_source) => {
                if let Some(mut painter) = self.maybe_painter_mut(self.painter_of(webview_id)) {
                    painter.notify_pipeline_exited(webview_id, pipeline_id, pipeline_exit_source);
                }
            },
            PaintMessage::GenerateImageKey(webview_id, result_sender, keys) => {
                self.handle_generate_image_key(webview_id, result_sender, keys);
            },
            PaintMessage::GenerateWebGLImageKey(webview_id, drawer, result_sender, keys) => {
                self.handle_generate_webgl_image_key(webview_id, drawer, result_sender, keys);
            },
            PaintMessage::GenerateImageKeys(webview_id, count, result_sender, keys) => {
                let _ = result_sender.send(self.generate_image_keys(webview_id, count, keys));
            },
            PaintMessage::GenerateImageKeysForPipeline(webview_id, pipeline_id, keys) => {
                self.handle_generate_image_keys_for_pipeline(webview_id, pipeline_id, keys);
            },
            PaintMessage::GenerateFontKeys(
                number_of_font_keys,
                number_of_font_instance_keys,
                result_sender,
                painter_id,
            ) => {
                self.handle_generate_font_keys(
                    number_of_font_keys,
                    number_of_font_instance_keys,
                    result_sender,
                    painter_id,
                );
            },
            _ => {
                debug!("Ignoring message ({:?} while shutting down", msg);
            },
        }
    }

    pub fn add_webview(&self, webview: Box<dyn WebViewTrait>, viewport_details: ViewportDetails) {
        self.painter_mut(self.painter_of(webview.id()))
            .add_webview(webview, viewport_details);
    }

    pub fn show_webview(&self, webview_id: WebViewId) -> Result<(), UnknownWebView> {
        self.painter_mut(self.painter_of(webview_id))
            .set_webview_hidden(webview_id, false)
    }

    /// Added for Sanderling, see `WebView::show_in_place_of`.
    pub fn replace_webview(&self, before: WebViewId, now: WebViewId) -> Result<(), UnknownWebView> {
        self.painter_mut(self.painter_of(now))
            .replace_webview(before, now)
    }

    pub fn hide_webview(&self, webview_id: WebViewId) -> Result<(), UnknownWebView> {
        self.painter_mut(self.painter_of(webview_id))
            .set_webview_hidden(webview_id, true)
    }

    pub fn set_hidpi_scale_factor(
        &self,
        webview_id: WebViewId,
        new_scale_factor: Scale<f32, DeviceIndependentPixel, DevicePixel>,
    ) {
        if self.shutdown_state() != ShutdownState::NotShuttingDown {
            return;
        }
        self.painter_mut(self.painter_of(webview_id))
            .set_hidpi_scale_factor(webview_id, new_scale_factor);
    }

    pub fn resize_rendering_context(&self, webview_id: WebViewId, new_size: PhysicalSize<u32>) {
        if self.shutdown_state() != ShutdownState::NotShuttingDown {
            return;
        }
        self.painter_mut(self.painter_of(webview_id))
            .resize_rendering_context(new_size);
    }

    pub fn set_screen_size(&self, webview_id: WebViewId, new_size: Size2D<f32, DevicePixel>) {
        if self.shutdown_state() != ShutdownState::NotShuttingDown {
            return;
        }
        self.painter_mut(self.painter_of(webview_id))
            .set_screen_size(webview_id, new_size);
    }

    pub fn set_page_zoom(&self, webview_id: WebViewId, new_zoom: f32) {
        if self.shutdown_state() != ShutdownState::NotShuttingDown {
            return;
        }
        self.painter_mut(self.painter_of(webview_id))
            .set_page_zoom(webview_id, new_zoom);
    }

    pub fn page_zoom(&self, webview_id: WebViewId) -> f32 {
        self.painter(self.painter_of(webview_id)).page_zoom(webview_id)
    }

    /// Render the WebRender scene to the active `RenderingContext`.
    pub fn render(&self, webview_id: WebViewId) {
        self.painter_mut(self.painter_of(webview_id))
            .render(&self.time_profiler_chan);
    }

    /// Get the message receiver for this [`Paint`].
    pub fn receiver(&self) -> &RoutedReceiver<PaintMessage> {
        &self.paint_receiver
    }

    #[servo_tracing::instrument(skip_all)]
    pub fn handle_messages(&self, mut messages: Vec<PaintMessage>) {
        // Pull out the `NewWebRenderFrameReady` messages from the list of messages and handle them
        // at the end of this function. This prevents overdraw when more than a single message of
        // this type of received. In addition, if any of these frames need a repaint, that reflected
        // when calling `handle_new_webrender_frame_ready`.
        let mut saw_webrender_frame_ready_for_painter = HashMap::new();
        messages.retain(|message| match message {
            PaintMessage::NewWebRenderFrameReady(painter_id, _document_id, need_repaint) => {
                if let Some(painter) = self.maybe_painter(*painter_id) {
                    painter.decrement_pending_frames();
                    *saw_webrender_frame_ready_for_painter
                        .entry(*painter_id)
                        .or_insert(*need_repaint) |= *need_repaint;
                }

                false
            },
            _ => true,
        });

        for message in messages {
            self.handle_browser_message(message);
            if self.shutdown_state() == ShutdownState::FinishedShuttingDown {
                return;
            }
        }

        for (painter_id, repaint_needed) in saw_webrender_frame_ready_for_painter.iter() {
            if let Some(mut painter) = self.maybe_painter_mut(*painter_id) {
                painter.generate_late_frame();
                painter.finish_releasing_memory();
                painter.handle_new_webrender_frame_ready(*repaint_needed);
            }
        }
    }

    #[servo_tracing::instrument(skip_all)]
    pub fn perform_updates(&self) -> bool {
        if self.shutdown_state() == ShutdownState::FinishedShuttingDown {
            return false;
        }

        // Run the WebXR main thread
        #[cfg(feature = "webxr")]
        self.webxr_main_thread.borrow_mut().run_one_frame();

        for painter in &self.painters {
            let mut painter = painter.borrow_mut();
            painter.perform_updates();
            if painter.warm_up() {
                // Other work can go first.
                self.event_loop_waker.wake();
            }
        }

        self.shutdown_state() != ShutdownState::FinishedShuttingDown
    }

    /// Changed for Sanderling: gives back what is only kept to paint faster.
    pub fn release_memory(&self) {
        for painter in &self.painters {
            painter.borrow_mut().release_memory();
        }
    }

    /// Added for Sanderling: see [`Painter::release_render_targets`].
    pub fn release_render_targets(&self) {
        for painter in &self.painters {
            painter.borrow_mut().release_render_targets();
        }
    }

    pub fn toggle_webrender_debug(&self, option: WebRenderDebugOption) {
        for painter in &self.painters {
            painter.borrow_mut().toggle_webrender_debug(option);
        }
    }

    pub fn capture_webrender(&self, webview_id: WebViewId) {
        let capture_id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            .to_string();
        let available_path = [env::current_dir(), Ok(env::temp_dir())]
            .iter()
            .filter_map(|val| {
                val.as_ref()
                    .map(|dir| dir.join("webrender-captures").join(&capture_id))
                    .ok()
            })
            .find(|val| create_dir_all(val).is_ok());

        let Some(capture_path) = available_path else {
            log::error!("Couldn't create a path for WebRender captures.");
            return;
        };

        log::info!("Saving WebRender capture to {capture_path:?}");
        self.painter(self.painter_of(webview_id))
            .webrender_api
            .save_capture(capture_path);
    }

    /// Returning `false` means this is not going to reach the Constellation,
    /// and we need to directly notify the embedder that input event is handled.
    pub fn notify_input_event(&self, webview_id: WebViewId, event: InputEventAndId) -> bool {
        if self.shutdown_state() != ShutdownState::NotShuttingDown {
            return false;
        }
        self.painter_mut(self.painter_of(webview_id))
            .notify_input_event(webview_id, event)
    }

    /// Sanderling: call this for a key, which has no place and does not come with the other events.
    pub fn stop_coasting(&self, webview_id: WebViewId) {
        if self.shutdown_state() == ShutdownState::NotShuttingDown &&
            let Some(webview_renderer) = self
                .painter_mut(self.painter_of(webview_id))
                .webview_renderer_mut(webview_id)
        {
            webview_renderer.glide.stop_coasting();
        }
    }

    /// Sanderling: the mouse is not over the page any more.
    pub fn mouse_left(&self, webview_id: WebViewId) {
        if self.shutdown_state() == ShutdownState::NotShuttingDown {
            self.painter_mut(self.painter_of(webview_id))
                .mouse_left(webview_id);
        }
    }

    pub fn notify_scroll_event(&self, webview_id: WebViewId, scroll: Scroll, point: WebViewPoint) {
        if self.shutdown_state() != ShutdownState::NotShuttingDown {
            return;
        }
        self.painter_mut(self.painter_of(webview_id))
            .notify_scroll_event(webview_id, scroll, point);
    }

    pub fn adjust_pinch_zoom(
        &self,
        webview_id: WebViewId,
        pinch_zoom_delta: f32,
        center: DevicePoint,
    ) {
        if self.shutdown_state() != ShutdownState::NotShuttingDown {
            return;
        }
        self.painter_mut(self.painter_of(webview_id))
            .adjust_pinch_zoom(webview_id, pinch_zoom_delta, center);
    }

    pub fn pinch_zoom(&self, webview_id: WebViewId) -> f32 {
        self.painter(self.painter_of(webview_id)).pinch_zoom(webview_id)
    }

    pub fn device_pixels_per_page_pixel(
        &self,
        webview_id: WebViewId,
    ) -> Scale<f32, CSSPixel, DevicePixel> {
        self.painter_mut(self.painter_of(webview_id))
            .device_pixels_per_page_pixel(webview_id)
    }

    pub(crate) fn shutdown_state(&self) -> ShutdownState {
        self.shutdown_state.get()
    }

    /// Added for Sanderling: whether what this page had laid out at `epoch` shows, so that input
    /// finds it.
    pub fn has_drawn(&self, webview_id: WebViewId, pipeline_id: PipelineId, epoch: Epoch) -> bool {
        self.maybe_painter(self.painter_of(webview_id)).is_none_or(|painter| {
            let webview = painter.webview_renderer(webview_id);
            // The page before can still be the one that shows.
            if webview.is_some_and(|webview| webview.is_holding_page()) {
                return false;
            }
            painter.has_drawn(pipeline_id, epoch) || {
                // Not every update of a page leads to a new frame.
                let details = webview.and_then(|webview| webview.pipelines.get(&pipeline_id));
                !painter.has_pending_frames() &&
                    details.is_some_and(|details| {
                        details.display_list_epoch.is_some_and(|known| known >= epoch) &&
                            (details.last_list_epoch)
                                .is_some_and(|last| painter.has_drawn(pipeline_id, last))
                    })
            }
        })
    }

    pub fn request_screenshot(
        &self,
        webview_id: WebViewId,
        rect: Option<WebViewRect>,
        callback: Box<dyn FnOnce(Result<RgbaImage, ScreenshotCaptureError>) + 'static>,
    ) {
        self.painter(self.painter_of(webview_id))
            .request_screenshot(webview_id, rect, callback);
    }

    pub fn notify_input_event_handled(
        &self,
        webview_id: WebViewId,
        input_event_id: InputEventId,
        result: InputEventResult,
    ) {
        if let Some(mut painter) = self.maybe_painter_mut(self.painter_of(webview_id)) {
            painter.notify_input_event_handled(webview_id, input_event_id, result);
        }
    }

    /// Generate an image key from the appropriate [`Painter`] or, if it is unknown, generate
    /// a dummy image key. The unknown case needs to be handled because requests for keys
    /// could theoretically come after a [`Painter`] has been released. A dummy key is okay
    /// in this case because we will never render again in that case.
    fn handle_generate_image_key(
        &self,
        webview_id: WebViewId,
        result_sender: GenericSender<ImageKey>,
        keys: Option<OwnKeys>,
    ) {
        let _ = result_sender.send(self.generate_image_key(webview_id, keys.as_ref()));
    }

    /// Sanderling: the process with WebGL could be taken over, and must not name other images.
    fn handle_generate_webgl_image_key(
        &self,
        webview_id: WebViewId,
        drawer: Drawer,
        result_sender: GenericSender<(ImageKey, u64)>,
        keys: Option<OwnKeys>,
    ) {
        let key = self.generate_image_key(webview_id, keys.as_ref());
        let proof = self.webrender_external_image_id_manager.expect_webgl_key(key, drawer);
        let _ = result_sender.send((key, proof));
    }

    /// Sanderling: as many as wanted, unless that is absurd. Without a painter they are useless,
    /// as above.
    fn generate_image_keys(
        &self,
        webview_id: WebViewId,
        count: usize,
        keys: Option<OwnKeys>,
    ) -> Vec<ImageKey> {
        std::iter::repeat_with(|| self.generate_image_key(webview_id, keys.as_ref()))
            .take(count.min(paint_api::MAX_IMAGE_KEYS))
            .collect()
    }

    /// Generate image keys from the appropriate [`Painter`] or, if it is unknown, generate
    /// dummy image keys. The unknown case needs to be handled because requests for keys
    /// could theoretically come after a [`Painter`] has been released. A dummy key is okay
    /// in this case because we will never render again in that case.
    fn handle_generate_image_keys_for_pipeline(
        &self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        keys: Option<OwnKeys>,
    ) {
        let image_keys = (0..pref!(image_key_batch_size))
            .map(|_| self.generate_image_key(webview_id, keys.as_ref()))
            .collect();

        let _ = self.embedder_to_constellation_sender.send(
            EmbedderToConstellationMessage::SendImageKeysForPipeline(pipeline_id, image_keys),
        );
    }

    /// Generate font keys from the appropriate [`Painter`] or, if it is unknown, generate
    /// dummy font keys. The unknown case needs to be handled because requests for keys
    /// could theoretically come after a [`Painter`] has been released. A dummy key is okay
    /// in this case because we will never render again in that case.
    fn handle_generate_font_keys(
        &self,
        number_of_font_keys: usize,
        number_of_font_instance_keys: usize,
        result_sender: GenericSender<(Vec<FontKey>, Vec<FontInstanceKey>)>,
        painter_id: PainterId,
    ) {
        let next_key = || self.next_key(painter_id).unwrap_or(0);
        let font_keys = (0..number_of_font_keys)
            .map(|_| FontKey::new(painter_id.into(), next_key()))
            .collect();
        let font_instance_keys = (0..number_of_font_instance_keys)
            .map(|_| FontInstanceKey::new(painter_id.into(), next_key()))
            .collect();

        let _ = result_sender.send((font_keys, font_instance_keys));
    }

    /// Map the given [`PipelineRect`] into the device coordinates relative to the WebView origin,
    /// returning `None` if the pipeline isn't known or active.
    pub fn map_pipeline_rect_to_device_rect(
        &self,
        webview_id: WebViewId,
        pipeline_rect: PipelineRect,
    ) -> Option<DeviceRect> {
        Some(
            self.maybe_painter(self.painter_of(webview_id))?
                .webview_renderer(webview_id)?
                .map_rect_to_device_pixel(pipeline_rect.pipeline_id, pipeline_rect.rect),
        )
    }
}
