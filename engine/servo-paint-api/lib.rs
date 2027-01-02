/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The interface to the `paint` crate, which helps to break dependency cycles.

use std::collections::{BTreeMap, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::fmt::{Debug, Error, Formatter};

use crossbeam_channel::Sender;
use embedder_traits::painter_notes::PainterNote;
use embedder_traits::{AnimationState, EventLoopWaker};
use euclid::{Rect, Scale, Size2D};
use log::warn;
use malloc_size_of_derive::MallocSizeOf;
use parking_lot::RwLock;
use rustc_hash::{FxHashMap, FxHashSet};
use servo_base::Epoch;
use servo_base::id::{PainterId, PipelineId, WebViewId};
use smallvec::SmallVec;
use strum::IntoStaticStr;
use style_traits::CSSPixel;
use webrender_api::{DocumentId, FontInstancePlatformOptions, FontVariation};

pub mod display_list;
pub mod rendering_context;
pub mod scroll_bars;
pub mod viewport_description;

use std::sync::{Arc, Mutex};

use bitflags::bitflags;
use display_list::PaintDisplayListInfo;
use embedder_traits::ScreenGeometry;
use euclid::default::Size2D as UntypedSize2D;
use profile_traits::mem::{OpaqueSender, ReportsChan};
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{
    self, GenericCallback, GenericSender, GenericSharedMemory, SendError,
};
pub use webrender_api::{ExternalImageSource, PipelineId as WebRenderPipelineId};
use webrender_api::units::{DevicePixel, LayoutVector2D, TexelRect};
use webrender_api::{
    BuiltDisplayList, BuiltDisplayListDescriptor, ExternalImage, ExternalImageData,
    ExternalImageHandler, ExternalImageId, ExternalScrollId, FontInstanceFlags, FontInstanceKey,
    FontKey, IdNamespace, ImageData, ImageDescriptor, ImageKey, NativeFontHandle,
};

use crate::viewport_description::ViewportDescription;

/// Sends messages to `Paint`.
#[derive(Clone)]
pub struct PaintProxy {
    pub sender: Sender<Result<PaintMessage, SendError>>,
    /// Access to [`Self::sender`] that is possible to send across an IPC
    /// channel. These messages are routed via the router thread to
    /// [`Self::sender`].
    pub cross_process_paint_api: CrossProcessPaintApi,
    pub event_loop_waker: Box<dyn EventLoopWaker>,
}

impl OpaqueSender<PaintMessage> for PaintProxy {
    fn send(&self, message: PaintMessage) {
        PaintProxy::send(self, message)
    }
}

impl PaintProxy {
    pub fn send(&self, msg: PaintMessage) {
        self.route_msg(Ok(msg))
    }

    /// Added for Sanderling: like [`Self::cross_process_paint_api`], but only for this process, and a
    /// message is with the receiver as soon as it is sent. Over the router, a message of a page that
    /// was sent later can come first.
    pub fn in_process_paint_api(&self) -> CrossProcessPaintApi {
        let sender = self.sender.clone();
        let event_loop_waker = self.event_loop_waker.clone();
        CrossProcessPaintApi::new(GenericCallback::new_in_process(move |message| {
            if let Err(error) = sender.send(message) {
                warn!("Failed to send response ({error:?}).");
            }
            event_loop_waker.wake();
        }))
    }

    /// Helper method to route a deserialized IPC message to the receiver.
    ///
    /// This method is a temporary solution, and will be removed when migrating
    /// to `GenericChannel`.
    pub fn route_msg(&self, msg: Result<PaintMessage, SendError>) {
        if let Err(err) = self.sender.send(msg) {
            warn!("Failed to send response ({:?}).", err);
        }
        self.event_loop_waker.wake();
    }
}

/// Added for Sanderling: how much of what can be seen of a page is there.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum VisibleArea {
    /// More may change place, for example when a font comes.
    #[default]
    Unfinished,
    /// Everything is in its place, but pictures are missing.
    WithoutPictures,
    Complete,
}

/// Sanderling: how many image keys can be asked for at once.
pub const MAX_IMAGE_KEYS: usize = 1024;

/// Sanderling: the names of images and fonts that the painter has given to one page process. The browser notes
/// here whose they are before the process hears of them.
#[derive(Clone, Default)]
pub struct OwnKeys(Arc<Mutex<BTreeMap<(IdNamespace, u32), u32>>>);

impl OwnKeys {
    /// Images and fonts are counted together. Names that follow each other, as they nearly always
    /// do, take the room of one: from the first to the last.
    pub fn add(&self, space: IdNamespace, number: u32) {
        let mut keys = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if let Some((&(its_space, _), last)) = keys.range_mut(..=(space, number)).next_back() &&
            its_space == space
        {
            if number <= *last {
                return;
            }
            if number - 1 == *last {
                *last = number;
                return;
            }
        }
        keys.insert((space, number), number);
    }

    pub fn has(&self, space: IdNamespace, number: u32) -> bool {
        let keys = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let before = keys.range(..=(space, number)).next_back();
        before.is_some_and(|(&(its_space, _), last)| its_space == space && number <= *last)
    }

    pub fn has_image(&self, key: &ImageKey) -> bool {
        self.has(key.0, key.1)
    }
}

/// Messages from (or via) the constellation thread to `Paint`.
#[derive(Deserialize, IntoStaticStr, Serialize)]
pub enum PaintMessage {
    /// Sanderling: what a page in another process writes down for the painter.
    PainterNote(PainterNote),
    /// Alerts `Paint` that the given pipeline has changed whether it is running animations.
    ChangeRunningAnimationsState(WebViewId, PipelineId, AnimationState),
    /// Updates the frame tree for the given webview.
    SetFrameTreeForWebView(WebViewId, SendableFrameTree),
    /// Set whether to use less resources by stopping animations.
    SetThrottled(WebViewId, PipelineId, bool),
    /// WebRender has produced a new frame. This message informs `Paint` that
    /// the frame is ready. It contains a bool to indicate if it needs to composite, the
    /// `DocumentId` of the new frame and the `PainterId` of the associated painter.
    NewWebRenderFrameReady(PainterId, DocumentId, bool),
    /// Sanderling: the process that draws for this painter is gone, and whether it was able to draw.
    DrawingProcessEnded(PainterId, bool),
    /// Script or the Constellation is notifying the renderer that a Pipeline has finished
    /// shutting down. The renderer will not discard the Pipeline until both report that
    /// they have fully shut it down, to avoid recreating it due to any subsequent
    /// messages.
    PipelineExited(WebViewId, PipelineId, PipelineExitSource),
    /// Inform WebRender of the existence of this pipeline.
    SendInitialTransaction(WebViewId, WebRenderPipelineId),
    /// Scroll the given node ([`ExternalScrollId`]) by the provided delta. This
    /// will only adjust the node's scroll position and will *not* do panning in
    /// the pinch zoom viewport.
    ScrollNodeByDelta(
        WebViewId,
        WebRenderPipelineId,
        LayoutVector2D,
        ExternalScrollId,
    ),
    /// Scroll the WebView's viewport by the given delta. This will also do panning
    /// in the pinch zoom viewport if possible and the remaining delta will be used
    /// to scroll the root layer.
    ScrollViewportByDelta(WebViewId, LayoutVector2D),
    /// Update the rendering epoch of the given `Pipeline`.
    UpdateEpoch {
        /// The [`WebViewId`] that this display list belongs to.
        webview_id: WebViewId,
        /// The [`PipelineId`] of the `Pipeline` to update.
        pipeline_id: PipelineId,
        /// The new [`Epoch`] value.
        epoch: Epoch,
    },
    /// Added for Sanderling: whether what can be seen of the page now, in its last display list, is
    /// complete, with its pictures and fonts.
    VisibleAreaReport(WebViewId, PipelineId, VisibleArea),
    /// Inform WebRender of a new display list for the given pipeline.
    /// Sanderling: inline `display_list_info` and `display_list_data` instead of creating
    /// two throwaway one-shot channels per frame (`ipc-channel` already moves large payloads
    /// through shared memory automatically).
    SendDisplayList {
        /// The [`WebViewId`] that this display list belongs to.
        webview_id: WebViewId,
        /// A descriptor of this display list used to construct this display list from raw data.
        display_list_descriptor: BuiltDisplayListDescriptor,
        /// Paint-side metadata for this display list.
        display_list_info: Box<PaintDisplayListInfo>,
        /// The serialized version of `DisplayListPayload`.
        display_list_data: SerializableDisplayListPayload,
    },
    /// Ask the renderer to generate a frame for the current set of display lists
    /// for the given `WebViewId`s that have been sent to the renderer.
    GenerateFrame(Vec<WebViewId>),
    /// Create a new image key. The result will be returned via the
    /// provided channel sender.
    /// Sanderling: the browser adds whose it will be, if a page process asks. This is never sent.
    GenerateImageKey(WebViewId, GenericSender<ImageKey>, #[serde(skip)] Option<OwnKeys>),
    /// Sanderling: the same for a canvas with WebGL or WebGPU. Their processes get no other names.
    /// The number proves that it got this one, see [`WebRenderExternalImageIdManager::expect_webgl_key`].
    GenerateWebGLImageKey(
        WebViewId,
        Drawer,
        GenericSender<(ImageKey, u64)>,
        #[serde(skip)] Option<OwnKeys>,
    ),
    /// Sanderling: create this many image keys, but at most [`MAX_IMAGE_KEYS`].
    GenerateImageKeys(
        WebViewId,
        usize,
        GenericSender<Vec<ImageKey>>,
        #[serde(skip)] Option<OwnKeys>,
    ),
    /// The same as the above but it will be forwarded to the pipeline instead
    /// of send via a channel.
    GenerateImageKeysForPipeline(WebViewId, PipelineId, #[serde(skip)] Option<OwnKeys>),
    /// Sanderling: this process draws into an image that another one has asked for, and has handed
    /// over with its proof (see [`WebRenderExternalImageIdManager::is_proof`]): the canvas of a page
    /// whose `OffscreenCanvas` was sent elsewhere. Only for the browser's check of page processes.
    TakeOverImage(ImageKey, u64),
    /// Perform a resource update operation.
    UpdateImages(PainterId, SmallVec<[ImageUpdate; 1]>),
    /// Pause all pipeline display list processing for the given pipeline until the
    /// following image updates have been received. This is used to ensure that canvas
    /// elements have had a chance to update their rendering and send the image update to
    /// the renderer before their associated display list is actually displayed.
    DelayNewFrameForCanvas(WebViewId, PipelineId, Epoch, Vec<ImageKey>),

    /// Generate a new batch of font keys which can be used to allocate
    /// keys asynchronously.
    GenerateFontKeys(
        usize,
        usize,
        GenericSender<(Vec<FontKey>, Vec<FontInstanceKey>)>,
        PainterId,
    ),
    /// Add a font with the given data and font key.
    AddFont(PainterId, FontKey, Arc<GenericSharedMemory>, u32),
    /// Add a system font with the given font key and handle.
    AddSystemFont(PainterId, FontKey, NativeFontHandle),
    /// Add an instance of a font with the given instance key.
    AddFontInstance(
        PainterId,
        FontInstanceKey,
        FontKey,
        f32,
        FontInstanceFlags,
        FontInstancePlatformOptions,
        Vec<FontVariation>,
    ),
    /// Remove the given font resources from our WebRender instance.
    RemoveFonts(PainterId, Vec<FontKey>, Vec<FontInstanceKey>),
    /// Measure the current memory usage associated with `Paint`.
    /// The report must be sent on the provided channel once it's complete.
    CollectMemoryReport(ReportsChan),
    /// A top-level frame has parsed a viewport metatag and is sending the new constraints.
    Viewport(WebViewId, ViewportDescription),
    /// Let `Paint` know that the given WebView is ready to have a screenshot taken
    /// after the given pipeline's epochs have been rendered.
    ScreenshotReadinessReponse(WebViewId, FxHashMap<PipelineId, Epoch>),
}

impl Debug for PaintMessage {
    fn fmt(&self, formatter: &mut Formatter) -> Result<(), Error> {
        let string: &'static str = self.into();
        write!(formatter, "{string}")
    }
}

#[derive(Deserialize, Serialize)]
pub struct SendableFrameTree {
    pub pipeline: CompositionPipeline,
    pub children: Vec<SendableFrameTree>,
}

/// The subset of the pipeline that is needed for layer composition.
#[derive(Clone, Deserialize, Serialize)]
pub struct CompositionPipeline {
    pub id: PipelineId,
    pub webview_id: WebViewId,
}

/// A serializable version of `DisplayListPayload`.
#[derive(Serialize, Deserialize)]
pub struct SerializableDisplayListPayload {
    /// Serde encoded bytes of the display list' `DisplayItems` and their supporting data.
    #[serde(with = "serde_bytes")]
    pub items_data: Vec<u8>,

    #[serde(with = "serde_bytes")]
    pub spatial_tree: Vec<u8>,
}

/// A mechanism to send messages from ScriptThread to the parent process' WebRender instance.
#[derive(Clone, Deserialize, MallocSizeOf, Serialize)]
pub struct CrossProcessPaintApi(GenericCallback<PaintMessage>);

impl CrossProcessPaintApi {
    /// Create a new [`CrossProcessPaintApi`] struct.
    pub fn new(callback: GenericCallback<PaintMessage>) -> Self {
        CrossProcessPaintApi(callback)
    }

    /// Create a new [`CrossProcessPaintApi`] struct that does not have a listener on the other
    /// end to use for unit testing.
    pub fn dummy() -> Self {
        Self::dummy_with_callback(None)
    }

    /// Create a new [`CrossProcessPaintApi`] struct for unit testing with an optional callback
    /// that can respond to `PaintMessage`s.
    pub fn dummy_with_callback(
        callback: Option<Box<dyn Fn(PaintMessage) + Send + 'static>>,
    ) -> Self {
        let callback = GenericCallback::new(move |msg| {
            if let Some(ref handler) = callback &&
                let Ok(paint_message) = msg
            {
                handler(paint_message);
            }
        })
        .unwrap();
        Self(callback)
    }

    /// Sanderling: see [`PaintMessage::PainterNote`].
    pub fn send_note(&self, note: PainterNote) {
        if let Err(error) = self.0.send(PaintMessage::PainterNote(note)) {
            warn!("Error sending a note to the painter: {error}");
        }
    }

    /// Inform WebRender of the existence of this pipeline.
    pub fn send_initial_transaction(&self, webview_id: WebViewId, pipeline: WebRenderPipelineId) {
        if let Err(e) = self
            .0
            .send(PaintMessage::SendInitialTransaction(webview_id, pipeline))
        {
            warn!("Error sending initial transaction: {}", e);
        }
    }

    /// Scroll the given node ([`ExternalScrollId`]) by the provided delta. This
    /// will only adjust the node's scroll position and will *not* do panning in
    /// the pinch zoom viewport.
    pub fn scroll_node_by_delta(
        &self,
        webview_id: WebViewId,
        pipeline_id: WebRenderPipelineId,
        delta: LayoutVector2D,
        scroll_id: ExternalScrollId,
    ) {
        if let Err(error) = self.0.send(PaintMessage::ScrollNodeByDelta(
            webview_id,
            pipeline_id,
            delta,
            scroll_id,
        )) {
            warn!("Error scrolling node: {error}");
        }
    }

    /// Scroll the WebView's viewport by the given delta. This will also do panning
    /// in the pinch zoom viewport if possible and the remaining delta will be used
    /// to scroll the root layer.
    ///
    /// Note the value provided here is in `DeviceIndependentPixels` and will first be
    /// converted to `DevicePixels` by the renderer.
    pub fn scroll_viewport_by_delta(&self, webview_id: WebViewId, delta: LayoutVector2D) {
        if let Err(error) = self
            .0
            .send(PaintMessage::ScrollViewportByDelta(webview_id, delta))
        {
            warn!("Error scroll viewport: {error}");
        }
    }

    pub fn delay_new_frame_for_canvas(
        &self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        canvas_epoch: Epoch,
        image_keys: Vec<ImageKey>,
    ) {
        if let Err(error) = self.0.send(PaintMessage::DelayNewFrameForCanvas(
            webview_id,
            pipeline_id,
            canvas_epoch,
            image_keys,
        )) {
            warn!("Error delaying frames for canvas image updates {error:?}");
        }
    }

    /// Inform the renderer that the rendering epoch has advanced. This typically happens after
    /// a new display list is sent and/or canvas and animated images are updated.
    pub fn update_epoch(&self, webview_id: WebViewId, pipeline_id: PipelineId, epoch: Epoch) {
        if let Err(error) = self.0.send(PaintMessage::UpdateEpoch {
            webview_id,
            pipeline_id,
            epoch,
        }) {
            warn!("Error updating epoch for pipeline: {error:?}");
        }
    }

    /// Inform WebRender of a new display list for the given pipeline.
    /// Sanderling: send the info and payload inline in a single message to avoid creating two
    /// throwaway IPC channels (and Windows named pipes) on every frame.
    #[servo_tracing::instrument(skip_all)]
    pub fn send_display_list(
        &self,
        webview_id: WebViewId,
        display_list_info: &PaintDisplayListInfo,
        list: BuiltDisplayList,
    ) {
        let (display_list_data, display_list_descriptor) = list.into_data();
        let display_list_data = SerializableDisplayListPayload {
            items_data: display_list_data.items_data,
            spatial_tree: display_list_data.spatial_tree,
        };
        if let Err(e) = self.0.send(PaintMessage::SendDisplayList {
            webview_id,
            display_list_descriptor,
            display_list_info: Box::new(display_list_info.clone()),
            display_list_data,
        }) {
            warn!("Error sending display list: {}", e);
        }
    }

    /// Added for Sanderling: tell the painter whether a page is ready to be shown.
    pub fn report_visible_area(
        &self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        visible_area: VisibleArea,
    ) {
        let message = PaintMessage::VisibleAreaReport(webview_id, pipeline_id, visible_area);
        if let Err(error) = self.0.send(message) {
            warn!("Error sending the state of the visible area: {error}");
        }
    }

    /// Ask the Servo renderer to generate a new frame after having new display lists.
    pub fn generate_frame(&self, webview_ids: Vec<WebViewId>) {
        if let Err(error) = self.0.send(PaintMessage::GenerateFrame(webview_ids)) {
            warn!("Error generating frame: {error}");
        }
    }

    /// Create a new image key. Blocks until the key is available.
    pub fn generate_image_key_blocking(&self, webview_id: WebViewId) -> Option<ImageKey> {
        let (sender, receiver) = generic_channel::channel().unwrap();
        self.0
            .send(PaintMessage::GenerateImageKey(webview_id, sender, None))
            .ok()?;
        receiver.recv().ok()
    }

    /// Added for Sanderling: create an image key for WebGL, with its proof. Blocks until it is
    /// available.
    pub fn generate_webgl_image_key_blocking(
        &self,
        webview_id: WebViewId,
        drawer: Drawer,
    ) -> Option<(ImageKey, u64)> {
        let (sender, receiver) = generic_channel::channel()?;
        self.0
            .send(PaintMessage::GenerateWebGLImageKey(webview_id, drawer, sender, None))
            .ok()?;
        receiver.recv().ok()
    }

    /// Added for Sanderling: create several image keys. Blocks until they are available.
    pub fn generate_image_keys_blocking(
        &self,
        webview_id: WebViewId,
        count: usize,
    ) -> Vec<ImageKey> {
        let Some((sender, receiver)) = generic_channel::channel() else {
            return vec![];
        };
        let message = PaintMessage::GenerateImageKeys(webview_id, count, sender, None);
        if self.0.send(message).is_err() {
            return vec![];
        }
        receiver.recv().unwrap_or_default()
    }

    /// Sends a message to `Paint` for creating new image keys.
    /// `Paint` will then send a batch of keys over the constellation to the script_thread
    /// and the appropriate pipeline.
    pub fn generate_image_key_async(&self, webview_id: WebViewId, pipeline_id: PipelineId) {
        if let Err(e) = self.0.send(PaintMessage::GenerateImageKeysForPipeline(
            webview_id,
            pipeline_id,
            None,
        )) {
            warn!("Could not send image keys to Paint {}", e);
        }
    }

    /// Added for Sanderling: see [`PaintMessage::TakeOverImage`].
    pub fn take_over_image(&self, key: ImageKey, proof: u64) {
        if let Err(error) = self.0.send(PaintMessage::TakeOverImage(key, proof)) {
            warn!("Error taking over an image: {error}");
        }
    }

    pub fn add_image(
        &self,
        key: ImageKey,
        descriptor: ImageDescriptor,
        data: SerializableImageData,
        is_animated_image: bool,
    ) {
        self.update_images(
            key.into(),
            [ImageUpdate::AddImage(
                key,
                descriptor,
                data,
                is_animated_image,
            )]
            .into(),
        );
    }

    pub fn update_image(
        &self,
        key: ImageKey,
        descriptor: ImageDescriptor,
        data: SerializableImageData,
        epoch: Option<Epoch>,
    ) {
        self.update_images(
            key.into(),
            [ImageUpdate::UpdateImage(key, descriptor, data, epoch)].into(),
        );
    }

    pub fn delete_image(&self, key: ImageKey) {
        self.update_images(key.into(), [ImageUpdate::DeleteImage(key)].into());
    }

    /// Perform an image resource update operation.
    pub fn update_images(&self, painter_id: PainterId, updates: SmallVec<[ImageUpdate; 1]>) {
        if let Err(e) = self.0.send(PaintMessage::UpdateImages(painter_id, updates)) {
            warn!("error sending image updates: {}", e);
        }
    }

    pub fn remove_unused_font_resources(
        &self,
        painter_id: PainterId,
        keys: Vec<FontKey>,
        instance_keys: Vec<FontInstanceKey>,
    ) {
        if keys.is_empty() && instance_keys.is_empty() {
            return;
        }
        let _ = self
            .0
            .send(PaintMessage::RemoveFonts(painter_id, keys, instance_keys));
    }

    pub fn add_font_instance(
        &self,
        font_instance_key: FontInstanceKey,
        font_key: FontKey,
        size: f32,
        flags: FontInstanceFlags,
        options: FontInstancePlatformOptions,
        variations: Vec<FontVariation>,
    ) {
        let _x = self.0.send(PaintMessage::AddFontInstance(
            font_key.into(),
            font_instance_key,
            font_key,
            size,
            flags,
            options,
            variations,
        ));
    }

    pub fn add_font(&self, font_key: FontKey, data: Arc<GenericSharedMemory>, index: u32) {
        let _ = self.0.send(PaintMessage::AddFont(
            font_key.into(),
            font_key,
            data,
            index,
        ));
    }

    pub fn add_system_font(&self, font_key: FontKey, handle: NativeFontHandle) {
        let _ = self.0.send(PaintMessage::AddSystemFont(
            font_key.into(),
            font_key,
            handle,
        ));
    }

    pub fn fetch_font_keys(
        &self,
        number_of_font_keys: usize,
        number_of_font_instance_keys: usize,
        painter_id: PainterId,
    ) -> (Vec<FontKey>, Vec<FontInstanceKey>) {
        let (sender, receiver) = generic_channel::channel().expect("Could not create IPC channel");
        let _ = self.0.send(PaintMessage::GenerateFontKeys(
            number_of_font_keys,
            number_of_font_instance_keys,
            sender,
            painter_id,
        ));
        receiver.recv().unwrap()
    }

    pub fn viewport(&self, webview_id: WebViewId, description: ViewportDescription) {
        let _ = self.0.send(PaintMessage::Viewport(webview_id, description));
    }

    pub fn pipeline_exited(
        &self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        source: PipelineExitSource,
    ) {
        let _ = self.0.send(PaintMessage::PipelineExited(
            webview_id,
            pipeline_id,
            source,
        ));
    }
}

/// This trait is used as a bridge between the different GL clients
/// in Servo that handles WebRender ExternalImages and the WebRender
/// ExternalImageHandler API.
//
/// This trait is used to notify lock/unlock messages and get the
/// required info that WR needs.
pub trait WebRenderExternalImageApi {
    fn lock(&mut self, id: u64) -> (ExternalImageSource<'_>, UntypedSize2D<i32>);
    fn unlock(&mut self, id: u64);
    /// Sanderling: whether the first row of what `lock` has returned is the top one.
    fn is_upright(&self, _id: u64) -> bool {
        false
    }
}

/// Type of WebRender External Image Handler.
#[derive(Clone, Copy)]
pub enum WebRenderImageHandlerType {
    WebGl,
    Media,
    WebGpu,
    /// Sanderling: memory that a page process shares with the painter, see [`SharedImages`].
    Shared,
}

/// Changed for Sanderling: the pixels of images that page processes gave to the painter. Both use
/// the same memory, so that they do not need a copy each.
#[derive(Clone, Default)]
pub struct SharedImages(Arc<Mutex<FxHashMap<ExternalImageId, Arc<GenericSharedMemory>>>>);

impl SharedImages {
    pub fn insert(&self, id: ExternalImageId, pixels: Arc<GenericSharedMemory>) {
        self.0.lock().unwrap().insert(id, pixels);
    }

    pub fn remove(&self, id: &ExternalImageId) {
        self.0.lock().unwrap().remove(id);
    }

    pub fn get(&self, id: &ExternalImageId) -> Option<Arc<GenericSharedMemory>> {
        self.0.lock().unwrap().get(id).cloned()
    }
}

/// List of WebRender external images to be shared among all external image
/// consumers (WebGL, Media, WebGPU).
/// It ensures that external image identifiers are unique.
#[derive(Default)]
struct WebRenderExternalImageIdManagerInner {
    /// Map of all generated external images.
    external_images: FxHashMap<ExternalImageId, WebRenderImageHandlerType>,
    /// Id generator for the next external image identifier.
    next_image_id: u64,
    secret: RandomState,
    /// Sanderling: names of images for WebGL and WebGPU that they have not used yet.
    webgl_keys: FxHashMap<ImageKey, Drawer>,
    /// Sanderling: names of the images that WebGPU has made, until they are deleted.
    webgpu_keys: FxHashSet<ImageKey>,
    /// Sanderling: names of their images that are gone, oldest first.
    gone_webgl_keys: VecDeque<ImageKey>,
}

impl WebRenderExternalImageIdManagerInner {
    /// The text keeps these apart from the names of external images, which have the same secret.
    fn proof(&self, key: &ImageKey) -> u64 {
        self.secret.hash_one(("image for WebGL", key))
    }
}

/// Sanderling: who makes an image, in a process that is not trusted.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Drawer {
    WebGl,
    WebGpu,
}

/// Sanderling: far more than a page has canvases that are just being made.
const MOST_WEBGL_KEYS: usize = 16384;
/// Sanderling: pages hear soon that an image is gone. This only keeps the memory for it small.
const MOST_GONE_WEBGL_KEYS: usize = 2 * MOST_WEBGL_KEYS;

#[derive(Default, Clone)]
pub struct WebRenderExternalImageIdManager(Arc<RwLock<WebRenderExternalImageIdManagerInner>>);

impl WebRenderExternalImageIdManager {
    pub fn next_id(&mut self, handler_type: WebRenderImageHandlerType) -> ExternalImageId {
        let mut inner = self.0.write();
        // Changed for Sanderling: a page process must not be able to guess the images and WebGL
        // contexts of others.
        let key = loop {
            inner.next_image_id += 1;
            let key = ExternalImageId(inner.secret.hash_one(inner.next_image_id));
            if !inner.external_images.contains_key(&key) {
                break key;
            }
        };
        inner.external_images.insert(key, handler_type);
        key
    }

    /// Sanderling: WebGL or WebGPU may make an image with this name, once, and with the proof that this
    /// returns. Only the page that the name is for gets it.
    pub fn expect_webgl_key(&self, key: ImageKey, drawer: Drawer) -> u64 {
        let mut inner = self.0.write();
        if inner.webgl_keys.len() < MOST_WEBGL_KEYS {
            inner.webgl_keys.insert(key, drawer);
        }
        inner.proof(&key)
    }

    /// Sanderling: whether they may make an image with this name. After that it may not again.
    /// A wrong proof changes nothing for the page that the name is for.
    pub fn take_webgl_key(&self, key: &ImageKey, proof: u64) -> bool {
        let mut inner = self.0.write();
        if inner.proof(key) != proof {
            return false;
        }
        let drawer = inner.webgl_keys.remove(key);
        if drawer == Some(Drawer::WebGpu) {
            inner.webgpu_keys.insert(*key);
        }
        drawer.is_some()
    }

    /// Sanderling: whether there still is an image with this name that WebGPU has made.
    pub fn is_webgpu_key(&self, key: &ImageKey) -> bool {
        self.0.read().webgpu_keys.contains(key)
    }

    /// Sanderling: whether this is the proof for the name, which only the page that it is for gets,
    /// and whoever that page gives it to.
    pub fn is_proof(&self, key: &ImageKey, proof: u64) -> bool {
        self.0.read().proof(key) == proof
    }

    /// Sanderling: an image with this name is gone. Those of canvases that were transferred to a
    /// worker can also end without a drawing of WebGPU.
    pub fn forget_webgl_key(&self, key: &ImageKey) {
        let inner = self.0.read();
        if inner.webgl_keys.is_empty() && inner.webgpu_keys.is_empty() {
            return;
        }
        drop(inner);
        let mut inner = self.0.write();
        inner.webgl_keys.remove(key);
        inner.webgpu_keys.remove(key);
    }

    /// Sanderling: the process with WebGL has ended. Takes the names that it has not used, and
    /// never will. Those for WebGPU stay, as each site has a process of its own for that.
    pub fn take_unused_webgl_keys(&self) -> Vec<ImageKey> {
        let keys = &mut self.0.write().webgl_keys;
        keys.extract_if(|_, drawer| *drawer == Drawer::WebGl).map(|(key, _)| key).collect()
    }

    /// Sanderling: no picture will come for this image any more. This has to be known before the
    /// image is deleted: a page can still say after that that it waits for a picture.
    pub fn webgl_key_is_gone(&self, key: ImageKey) {
        let gone = &mut self.0.write().gone_webgl_keys;
        if gone.len() >= MOST_GONE_WEBGL_KEYS {
            gone.pop_front();
        }
        gone.push_back(key);
    }

    /// Sanderling: whether it makes no sense to wait for a picture for this image.
    pub fn is_gone_webgl_key(&self, key: &ImageKey) -> bool {
        self.0.read().gone_webgl_keys.contains(key)
    }

    pub fn remove(&mut self, key: &ExternalImageId) {
        self.0.write().external_images.remove(key);
    }

    pub fn get(&self, key: &ExternalImageId) -> Option<WebRenderImageHandlerType> {
        self.0.read().external_images.get(key).cloned()
    }
}

/// WebRender External Image Handler implementation.
pub struct WebRenderExternalImageHandlers {
    /// WebGL handler.
    webgl_handler: Option<Box<dyn WebRenderExternalImageApi>>,
    /// Media player handler.
    media_handler: Option<Box<dyn WebRenderExternalImageApi>>,
    /// WebGPU handler.
    webgpu_handler: Option<Box<dyn WebRenderExternalImageApi>>,
    /// A [`WebRenderExternalImageIdManager`] responsible for creating new [`ExternalImageId`]s.
    /// This is shared with the WebGL, WebGPU, and hardware-accelerated media threads and
    /// all other instances of [`WebRenderExternalImageHandlers`] -- one per WebRender instance.
    id_manager: WebRenderExternalImageIdManager,
    /// Sanderling: images in memory that is shared with page processes.
    shared_images: SharedImages,
    /// Sanderling: the one of [`Self::shared_images`] that WebRender reads at the moment.
    locked_shared_image: Option<Arc<GenericSharedMemory>>,
}

impl WebRenderExternalImageHandlers {
    pub fn new(id_manager: WebRenderExternalImageIdManager, shared_images: SharedImages) -> Self {
        Self {
            shared_images,
            locked_shared_image: None,
            webgl_handler: Default::default(),
            media_handler: Default::default(),
            webgpu_handler: Default::default(),
            id_manager,
        }
    }

    pub fn id_manager(&self) -> WebRenderExternalImageIdManager {
        self.id_manager.clone()
    }

    pub fn set_handler(
        &mut self,
        handler: Box<dyn WebRenderExternalImageApi>,
        handler_type: WebRenderImageHandlerType,
    ) {
        match handler_type {
            WebRenderImageHandlerType::WebGl => self.webgl_handler = Some(handler),
            WebRenderImageHandlerType::Media => self.media_handler = Some(handler),
            WebRenderImageHandlerType::WebGpu => self.webgpu_handler = Some(handler),
            WebRenderImageHandlerType::Shared => unreachable!("these do not need a handler"),
        }
    }
}

impl ExternalImageHandler for WebRenderExternalImageHandlers {
    /// Lock the external image. Then, WR could start to read the
    /// image content.
    /// The WR client should not change the image content until the
    /// unlock() call.
    fn lock(
        &mut self,
        key: ExternalImageId,
        _channel_index: u8,
        _is_composited: bool,
    ) -> ExternalImage<'_> {
        let handler_type = self
            .id_manager()
            .get(&key)
            .expect("Tried to get unknown external image");
        match handler_type {
            WebRenderImageHandlerType::WebGl => {
                let handler = self.webgl_handler.as_mut().unwrap();
                let (source, size) = handler.lock(key.0);
                let texture_id = match source {
                    ExternalImageSource::NativeTexture(b) => b,
                    _ => panic!("Wrong type"),
                };
                ExternalImage {
                    uv: rows(size, handler.is_upright(key.0)),
                    source: ExternalImageSource::NativeTexture(texture_id),
                }
            },
            WebRenderImageHandlerType::Media => {
                let (source, size) = self.media_handler.as_mut().unwrap().lock(key.0);
                let texture_id = match source {
                    ExternalImageSource::NativeTexture(b) => b,
                    _ => panic!("Wrong type"),
                };
                ExternalImage {
                    uv: TexelRect::new(0.0, size.height as f32, size.width as f32, 0.0),
                    source: ExternalImageSource::NativeTexture(texture_id),
                }
            },
            WebRenderImageHandlerType::WebGpu => {
                let (source, size) = self.webgpu_handler.as_mut().unwrap().lock(key.0);
                ExternalImage {
                    uv: TexelRect::new(0.0, size.height as f32, size.width as f32, 0.0),
                    source,
                }
            },
            WebRenderImageHandlerType::Shared => {
                self.locked_shared_image = self.shared_images.get(&key);
                ExternalImage {
                    uv: TexelRect::invalid(),
                    source: match &self.locked_shared_image {
                        Some(pixels) => ExternalImageSource::RawData(pixels),
                        None => ExternalImageSource::Invalid,
                    },
                }
            },
        }
    }

    /// Unlock the external image. The WR should not read the image
    /// content after this call.
    fn unlock(&mut self, key: ExternalImageId, _channel_index: u8) {
        let handler_type = self
            .id_manager()
            .get(&key)
            .expect("Tried to get unknown external image");
        match handler_type {
            WebRenderImageHandlerType::WebGl => self.webgl_handler.as_mut().unwrap().unlock(key.0),
            WebRenderImageHandlerType::Media => self.media_handler.as_mut().unwrap().unlock(key.0),
            WebRenderImageHandlerType::WebGpu => {
                self.webgpu_handler.as_mut().unwrap().unlock(key.0)
            },
            WebRenderImageHandlerType::Shared => self.locked_shared_image = None,
        };
    }
}

/// Sanderling: where a texture has its corners, if its first row is the top or the bottom one.
pub fn rows(size: UntypedSize2D<i32>, upright: bool) -> TexelRect {
    let (width, height) = (size.width as f32, size.height as f32);
    if upright {
        TexelRect::new(0.0, 0.0, width, height)
    } else {
        TexelRect::new(0.0, height, width, 0.0)
    }
}

#[derive(Deserialize, Serialize)]
/// Serializable image updates that must be performed by WebRender.
pub enum ImageUpdate {
    /// Register a new image.
    AddImage(
        ImageKey,
        ImageDescriptor,
        SerializableImageData,
        bool, /* is_animated_image */
    ),
    /// Sanderling: make room for a picture that a display list makes from a part of a page.
    AddSnapshot(ImageKey),
    /// Delete a previously registered image registration.
    DeleteImage(ImageKey),
    /// Sanderling: for those of `AddSnapshot`.
    DeleteSnapshot(ImageKey),
    /// Update an existing image registration.
    UpdateImage(
        ImageKey,
        ImageDescriptor,
        SerializableImageData,
        Option<Epoch>,
    ),
    /// Update an [`ImageDescriptor`] for an existing image. This is used primarily
    /// to modify the data offset for image animations.
    UpdateImageForAnimation(ImageKey, ImageDescriptor),
    /// Added for Sanderling: draw again when these updates are done. For images which change
    /// while the page stays the same, as in a video.
    Redraw,
}

impl Debug for ImageUpdate {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AddImage(image_key, image_desc, _, is_animated_image) => f
                .debug_tuple("AddImage")
                .field(image_key)
                .field(image_desc)
                .field(is_animated_image)
                .finish(),
            Self::AddSnapshot(image_key) => f.debug_tuple("AddSnapshot").field(image_key).finish(),
            Self::DeleteSnapshot(image_key) => {
                f.debug_tuple("DeleteSnapshot").field(image_key).finish()
            },
            Self::DeleteImage(image_key) => f.debug_tuple("DeleteImage").field(image_key).finish(),
            Self::UpdateImage(image_key, image_desc, _, epoch) => f
                .debug_tuple("UpdateImage")
                .field(image_key)
                .field(image_desc)
                .field(epoch)
                .finish(),
            Self::UpdateImageForAnimation(image_key, image_desc) => f
                .debug_tuple("UpdateAnimation")
                .field(image_key)
                .field(image_desc)
                .finish(),
            Self::Redraw => f.write_str("Redraw"),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
/// Serialized `ImageData`.
pub enum SerializableImageData {
    /// A simple series of bytes, provided by the embedding and owned by WebRender.
    /// The format is stored out-of-band, currently in ImageDescriptor.
    /// Sanderling: another process may change them at any time.
    Raw(#[serde(deserialize_with = "GenericSharedMemory::deserialize_shared")] GenericSharedMemory),
    /// An image owned by the embedding, and referenced by WebRender. This may
    /// take the form of a texture or a heap-allocated buffer.
    External(ExternalImageData),
}

impl From<SerializableImageData> for ImageData {
    fn from(value: SerializableImageData) -> Self {
        match value {
            SerializableImageData::Raw(shared_memory) => {
                ImageData::Raw(shared_memory.into_arc_vec())
            },
            SerializableImageData::External(image) => ImageData::External(image),
        }
    }
}

/// A trait that exposes the embedding layer's `WebView` to the Servo renderer.
/// This is to prevent a dependency cycle between the renderer and the embedding
/// layer.
pub trait WebViewTrait {
    fn id(&self) -> WebViewId;
    fn screen_geometry(&self) -> Option<ScreenGeometry>;
    fn set_animating(&self, new_value: bool);
    /// Sanderling: over a scroll bar the mouse is an arrow, whatever the page has below it.
    fn set_mouse_on_scroll_bar(&self, is_on_bar: bool);
    /// Notify the embedding layer that this `WebView`'s viewport geometry changed — its size, page
    /// or pinch zoom, or HiDPI scale — so it can refresh geometry, such as the accessibility root
    /// node, that the embedder derives from the viewport rather than from a pipeline update.
    fn notify_viewport_updated(&self);
}

/// What entity is reporting that a `Pipeline` has exited. Only when all have
/// done this will the renderer discard its details.
#[derive(Clone, Copy, Default, Deserialize, PartialEq, Serialize)]
pub struct PipelineExitSource(u8);

bitflags! {
    impl PipelineExitSource: u8 {
        const Script = 1 << 0;
        const Constellation = 1 << 1;
    }
}

/// A [`PinchZoomInfos`] for a root [`Pipeline`] of an [`WebView`]. For any [`Pipeline`]
/// that is not a root, it should follow the viewport description of its pipeline since
/// pinch-zoom and resizing due to overlay UIs are not applicable there.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct PinchZoomInfos {
    /// The zoom factor (or pinch-zoom).
    pub zoom_factor: Scale<f32, DevicePixel, DevicePixel>,

    /// The size relative to layout viewport.
    pub rect: Rect<f32, CSSPixel>,
}

impl PinchZoomInfos {
    /// New initial [`PinchZoomInfos`] without any pinch-zoom or resizing from a viewport size
    /// for a nested pipeline or newly initialized root pipeline.
    pub fn new_from_viewport_size(size: Size2D<f32, CSSPixel>) -> Self {
        Self {
            zoom_factor: Scale::identity(),
            rect: Rect::from_size(size),
        }
    }
}

#[cfg(test)]
mod tests {
    use webrender_api::IdNamespace;

    use super::*;

    #[test]
    fn names_for_webgl_need_their_proof() {
        let names = WebRenderExternalImageIdManager::default();
        let [mine, other] = [1, 2].map(|number| ImageKey::new(IdNamespace(1), number));
        let (proof, proof_of_other) = (names.expect_webgl_key(mine, Drawer::WebGl), names.expect_webgl_key(other, Drawer::WebGl));
        assert!(!names.take_webgl_key(&other, proof));
        assert!(!names.take_webgl_key(&other, 0));
        assert!(names.take_webgl_key(&other, proof_of_other));
        assert!(!names.take_webgl_key(&other, proof_of_other), "only once");
        assert!(names.take_webgl_key(&mine, proof));
        let unused = ImageKey::new(IdNamespace(1), 3);
        names.expect_webgl_key(unused, Drawer::WebGl);
        let of_webgpu = ImageKey::new(IdNamespace(1), 4);
        let proof_of_webgpu = names.expect_webgl_key(of_webgpu, Drawer::WebGpu);
        assert_eq!(names.take_unused_webgl_keys(), [unused]);
        assert!(!names.is_gone_webgl_key(&unused));
        names.webgl_key_is_gone(unused);
        assert!(names.is_gone_webgl_key(&unused) && !names.is_gone_webgl_key(&mine));
        assert!(!names.is_webgpu_key(&of_webgpu));
        assert!(names.take_webgl_key(&of_webgpu, proof_of_webgpu), "WebGL's end takes only its own");
        assert!(names.is_webgpu_key(&of_webgpu) && !names.is_webgpu_key(&mine));
        names.forget_webgl_key(&of_webgpu);
        assert!(!names.is_webgpu_key(&of_webgpu));
        // Another browser has other proofs.
        let elsewhere = WebRenderExternalImageIdManager::default();
        assert_ne!(elsewhere.expect_webgl_key(mine, Drawer::WebGl), proof);
    }

    #[test]
    fn names_that_follow_each_other_take_little_room() {
        let keys = OwnKeys::default();
        let [space, other] = [1, 2].map(IdNamespace);
        for number in (1..=1000).chain([5, 2000, 1999, 1001, 2000]) {
            keys.add(space, number);
        }
        keys.add(other, 0);
        for number in [1, 500, 1000, 1001, 1999, 2000] {
            assert!(keys.has(space, number), "{number}");
        }
        for number in [0, 1002, 1998, 2001, u32::MAX] {
            assert!(!keys.has(space, number), "{number}");
        }
        assert!(keys.has(other, 0) && !keys.has(other, 1) && !keys.has(IdNamespace(3), 1));
        assert!(keys.0.lock().unwrap().len() <= 4);
    }
}
