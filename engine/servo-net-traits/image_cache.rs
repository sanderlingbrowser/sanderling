/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::Arc;

use log::debug;
use malloc_size_of::{MallocSizeOf, MallocSizeOfOps};
use malloc_size_of_derive::MallocSizeOf;
use paint_api::CrossProcessPaintApi;
use pixels::{CorsStatus, ImageMetadata, RasterImage};
use profile_traits::mem::Report;
use resvg::usvg::{self, Font, fontdb};
use serde::{Deserialize, Serialize};
use servo_base::Epoch;
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_base::id::{PipelineId, WebViewId};
use servo_url::{ImmutableOrigin, ServoUrl};
use uuid::Uuid;
use webrender_api::ImageKey;
use webrender_api::units::{DeviceIntRect, DeviceIntSize};

use crate::FetchResponseMsg;
use crate::request::CorsSettings;

// ======================================================================
// Aux structs and enums.
// ======================================================================

/// An interface for resolving font families and styles for SVG images.
pub trait FontResolver: Sync + Send + MallocSizeOf {
    /// Attempt to resolve a font reference using the provided database of fonts.
    /// Adding new fonts to the database is allowed. Return an index into the database
    /// if the font resolves to an entry, otherwise return None.
    fn resolve(&self, font: &Font, database: &mut Arc<fontdb::Database>) -> Option<fontdb::ID>;
    /// Backup resolve. Find a font that can represent `char` and is not in `excluded`.
    fn resolve_fallback(
        &self,
        char: char,
        excluded: &[fontdb::ID],
        database: &mut Arc<fontdb::Database>,
    ) -> Option<fontdb::ID>;
}

pub type VectorImageId = PendingImageId;

// Represents either a raster image for which the pixel data is available
// or a vector image for which only the natural dimensions are available
// and thus requires a further rasterization step to render.
#[derive(Clone, Debug, MallocSizeOf)]
pub enum Image {
    Raster(#[conditional_malloc_size_of] Arc<RasterImage>),
    Vector(VectorImage),
}

#[derive(Clone, Debug, Deserialize, MallocSizeOf, Serialize)]
pub struct VectorImage {
    pub id: VectorImageId,
    pub svg_id: Option<Uuid>,
    pub metadata: ImageMetadata,
    pub cors_status: CorsStatus,
    pub load_time: Option<CrossProcessInstant>,
    /// Sanderling: whether the drawing says how wide and how high it is. If not, `metadata` has the
    /// size of its `viewBox`, of which only the aspect ratio matters.
    pub has_width: bool,
    pub has_height: bool,
    /// Its width divided by its height, if it has an aspect ratio.
    pub ratio: Option<f32>,
}

impl Image {
    pub fn metadata(&self) -> ImageMetadata {
        match self {
            Image::Vector(image, ..) => image.metadata,
            Image::Raster(image) => image.metadata,
        }
    }

    pub fn cors_status(&self) -> CorsStatus {
        match self {
            Image::Vector(image) => image.cors_status,
            Image::Raster(image) => image.cors_status,
        }
    }

    pub fn as_raster_image(&self) -> Option<Arc<RasterImage>> {
        match self {
            Image::Raster(image) => Some(image.clone()),
            Image::Vector(..) => None,
        }
    }

    pub fn load_time(&self) -> Option<CrossProcessInstant> {
        match self {
            Image::Raster(image) => image.load_time,
            Image::Vector(image) => image.load_time,
        }
    }
}

/// Indicating either entire image or just metadata availability
#[derive(Clone, Debug, MallocSizeOf)]
pub enum ImageOrMetadataAvailable {
    ImageAvailable { image: Image, url: ServoUrl },
    MetadataAvailable(ImageMetadata, PendingImageId),
}

/// The result of requesting vector image rasterization.
#[derive(Clone, Debug, MallocSizeOf)]
pub enum RasterizationResult {
    /// The raster image is already available in the cache.
    Image(RasterImage),
    /// The image is being rasterized asynchronously.
    PendingRasterization,
    /// Rasterization was not started because the requested parameters were invalid.
    InvalidSvgParameters,
}

pub type ImageCacheResponseCallback = Box<dyn Fn(ImageCacheResponseMessage) + Send + 'static>;

/// This is optionally passed to the image cache when requesting
/// and image, and returned to the specified event loop when the
/// image load completes. It is typically used to trigger a reflow
/// and/or repaint.
#[derive(MallocSizeOf)]
pub struct ImageLoadListener {
    pipeline_id: PipelineId,
    pub id: PendingImageId,
    #[ignore_malloc_size_of = "Difficult to measure FnOnce"]
    callback: ImageCacheResponseCallback,
}

impl ImageLoadListener {
    pub fn new(
        callback: ImageCacheResponseCallback,
        pipeline_id: PipelineId,
        id: PendingImageId,
    ) -> ImageLoadListener {
        ImageLoadListener {
            pipeline_id,
            callback,
            id,
        }
    }

    pub fn respond(&self, response: ImageResponse) {
        debug!("Notifying listener");
        (self.callback)(ImageCacheResponseMessage::NotifyPendingImageLoadStatus(
            PendingImageResponse {
                pipeline_id: self.pipeline_id,
                response,
                id: self.id,
            },
        ));
    }
}

/// The returned image.
#[derive(Clone, Debug, MallocSizeOf)]
pub enum ImageResponse {
    /// The requested image was loaded.
    Loaded(Image, ServoUrl),
    /// The request image metadata was loaded.
    MetadataLoaded(ImageMetadata),
    /// The requested image failed to load or decode.
    FailedToLoadOrDecode,
}

/// The unique id for an image that has previously been requested.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, MallocSizeOf, PartialEq, Serialize)]
pub struct PendingImageId(pub u64);

#[derive(Clone, Debug)]
pub struct PendingImageResponse {
    pub pipeline_id: PipelineId,
    pub response: ImageResponse,
    pub id: PendingImageId,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RasterizationCompleteResponse {
    pub pipeline_id: PipelineId,
    pub image_id: PendingImageId,
    pub requested_size: DeviceIntSize,
}

#[derive(Clone, Debug)]
pub enum ImageCacheResponseMessage {
    NotifyPendingImageLoadStatus(PendingImageResponse),
    VectorImageRasterizationComplete(RasterizationCompleteResponse),
}

// ======================================================================
// ImageCache public API.
// ======================================================================

pub enum ImageCacheResult {
    Available(ImageOrMetadataAvailable),
    FailedToLoadOrDecode,
    Pending(PendingImageId),
    ReadyForRequest(PendingImageId),
}

/// A shared [`ImageCacheFactory`] is a per-process data structure used to create an [`ImageCache`]
/// inside that process in any `ScriptThread`. This allows sharing the same font database (for
/// SVGs) and also decoding thread pool among all [`ImageCache`]s in the same process.
pub trait ImageCacheFactory: Sync + Send {
    fn create(
        &self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        paint_api: &CrossProcessPaintApi,
        font_resolver: Arc<dyn FontResolver>,
    ) -> Arc<dyn ImageCache>;
}

/// An [`ImageCache`] manages fetching and decoding images for a single `Pipeline` for its
/// `Document` and all of its associated `Worker`s.
pub trait ImageCache: Sync + Send {
    fn memory_reports(&self, prefix: &str, ops: &mut MallocSizeOfOps) -> Vec<Report>;

    #[cfg(feature = "test-util")]
    /// Returns the number of rasterization tasks
    fn number_of_rasterize_tasks(&self) -> usize;

    /// Get an [`ImageKey`] to be used for external WebRender image management for
    /// things like canvas rendering. Returns `None` when an [`ImageKey`] cannot
    /// be generated properly.
    fn get_image_key(&self) -> Option<ImageKey>;

    /// Definitively check whether there is a cached, fully loaded image available.
    fn get_image(
        &self,
        url: ServoUrl,
        origin: ImmutableOrigin,
        cors_setting: Option<CorsSettings>,
    ) -> Option<Image>;

    /// Returns if the Image is already in the cache or not. If the Image is not yet completely decoded, we return [`ImageCacheResult::Pending`] or [`ImageCacheResult::Available`].
    fn get_cached_image_status(
        &self,
        url: ServoUrl,
        origin: &ImmutableOrigin,
        cors_setting: Option<CorsSettings>,
    ) -> ImageCacheResult;

    /// Returns `RasterizationResult::Image` if the given `image_id` has already been rasterized at the given `size`.
    /// Returns `RasterizationResult::PendingRasterization` if a new job was triggered to perform the rasterization.
    /// If a notification is needed after rasterization is completed, the `add_rasterization_complete_listener`
    /// API below can be used to add a listener.
    /// Returns `RasterizationResult::InvalidSvgParameters` if the parameters were invalid & no job was started.
    /// `scale` says how many device pixels a CSS pixel has, for drawings that go by their size.
    fn rasterize_vector_image(
        &self,
        image_id: VectorImageId,
        size: DeviceIntSize,
        scale: f32,
        svg_id: Option<Uuid>,
    ) -> RasterizationResult;

    /// Adds a new listener to be notified once the given `image_id` has been rasterized at
    /// the given `size`. The listener will receive a `VectorImageRasterizationComplete`
    /// message on the given `sender`, even if the listener is called after rasterization
    /// at has already completed.
    fn add_rasterization_complete_listener(
        &self,
        pipeline_id: PipelineId,
        image_id: VectorImageId,
        size: DeviceIntSize,
        callback: ImageCacheResponseCallback,
    );

    /// Removes the rasterized image from the image_cache, identified by the id of the SVG
    fn evict_rasterized_image(&self, svg_id: &Uuid);

    /// Removes the completed image from the image_cache, identified by url, origin, and cors
    fn evict_completed_image(
        &self,
        url: &ServoUrl,
        origin: &ImmutableOrigin,
        cors_setting: &Option<CorsSettings>,
    );

    /// Synchronously get the broken image icon for this [`ImageCache`]. This will
    /// allocate space for this icon and upload it to WebRender.
    fn get_broken_image_icon(&self) -> Option<Arc<RasterImage>>;

    /// Add a new listener for the given pending image id. If the image is already present,
    /// the responder will still receive the expected response.
    fn add_listener(&self, listener: ImageLoadListener);

    /// Inform the image cache about a response for a pending request.
    fn notify_pending_response(&self, id: PendingImageId, action: FetchResponseMsg);

    /// Fills the image cache with a batch of keys.
    fn dispatch_fill_key_cache_with_batch_of_keys(&self, image_keys: Vec<ImageKey>);

    /// Added for Sanderling: gives up decoded pictures that nothing has used for a while, when they
    /// take much memory. They are fetched again when they are needed, usually from the disk cache.
    /// Call this about once a second.
    fn release_unused_images(&self) {}

    /// Clear the image cache.
    fn clear(&self);

    /// Sanderling: draws an SVG file for a canvas right away. `box_size` is the size of the drawing in
    /// CSS pixels, and `size` how many pixels the result has. They come premultiplied, with red first.
    fn draw_vector_image(
        &self,
        image_id: VectorImageId,
        box_size: (f32, f32),
        size: DeviceIntSize,
    ) -> Option<Vec<u8>>;

    /// Sanderling: takes new contents of inline `<svg>` elements, and draws those that the page
    /// shows already. The answers are in the same order. If there is an epoch, larger ones may be
    /// drawn later, and that epoch is sent with their images.
    fn update_inline_svgs(
        &self,
        sources: Vec<InlineSvgSource>,
        epoch: Option<Epoch>,
    ) -> Vec<InlineSvgUpdate>;

    /// Sanderling: whether an inline `<svg>` with unknown contents has an image of a size that they
    /// will not change, so that it need not be drawn before the page is shown.
    fn can_draw_inline_svg_later(&self, id: &Uuid) -> bool;

    /// Sanderling: the image of an inline `<svg>` for a box, drawn right away if necessary, or
    /// by the next call of [`ImageCache::update_inline_svgs`] if its contents are not known yet. There
    /// is none if it cannot be drawn.
    fn inline_svg_image(&self, id: &Uuid, svg_box: InlineSvgBox) -> Option<InlineSvgImage>;

    /// Sanderling: what the drawing library needs to read an inline `<svg>` of this page, with the
    /// fonts of the page.
    fn inline_svg_options(&self) -> Arc<usvg::Options<'static>>;

    /// Sanderling: makes a picture that an `<image>` in an inline `<svg>` has fetched known to the
    /// drawing library, for as long as something else keeps it. Returns the address that stands for
    /// it in an [`InlineSvgSource`], or nothing if this is no picture that the library can draw.
    fn add_inline_svg_picture(&self, picture: &Arc<Vec<u8>>) -> Option<String>;

    /// Sanderling: forgets an inline `<svg>`.
    fn remove_inline_svg(&self, id: &Uuid);
}

/// Sanderling: an inline `<svg>`, written as a document of its own.
pub struct InlineSvgSource {
    /// Which element this is.
    pub id: Uuid,
    /// The document. Its root has a `viewBox`, or no size at all. In that case the size of the
    /// element's box is added before it is drawn.
    pub xml: String,
    pub fit: SvgFit,
}

/// How a drawing fits into the box of its `<svg>`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SvgFit {
    /// There is no `viewBox`: a unit of the drawing is a CSS pixel.
    NoViewBox,
    /// `preserveAspectRatio="none"`
    Stretch,
    /// Where the drawing goes in the space that is left, from 0 to 1, and whether it covers the
    /// box (`slice`) or is all in it (`meet`).
    Keep { x: f32, y: f32, covers: bool },
}

/// What became of a change to an inline `<svg>`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InlineSvgUpdate {
    /// The image that the page shows already has new contents.
    Redrawn,
    /// The same will happen soon. The painter has to wait for the new contents of this image.
    Drawing(ImageKey),
    /// Layout has to ask for the image, as it was not shown yet or takes up more space now.
    NeedsLayout,
}

/// The box that an inline `<svg>` is drawn for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InlineSvgBox {
    /// In device pixels.
    pub size: DeviceIntSize,
    /// Device pixels per CSS pixel.
    pub scale: f32,
    /// Whether what is outside of the box is shown.
    pub overflows: bool,
}

/// An image of an inline `<svg>`, ready to be shown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InlineSvgImage {
    pub key: ImageKey,
    /// What the image shows, in device pixels from the corner of the element's box.
    pub area: DeviceIntRect,
}
