/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use embedder_traits::UntrustedNodeAddress;
use euclid::Size2D;
use fonts::FontContext;
use layout_api::{
    AnimatingImages, IFrameSizes, LayoutImageDestination, LayoutNode, PendingImage,
    PendingImageState, PendingRasterizationImage,
};
use net_traits::image_cache::{
    Image as CachedImage, ImageCache, ImageCacheResult, ImageOrMetadataAvailable, PendingImageId,
    RasterizationResult,
};
use net_traits::request::InternalRequest;
use parking_lot::{Mutex, RwLock};
use pixels::RasterImage;
use rustc_hash::FxHashMap;
use script::layout_dom::ServoLayoutNode;
use servo_base::id::PainterId;
use servo_url::{ImmutableOrigin, ServoUrl};
use style::context::SharedStyleContext;
use style::dom::OpaqueNode;
use style::values::computed::color::Color;
use style::values::computed::image::{Gradient, Image};
use style_traits::DevicePixel;
use uuid::Uuid;
use webrender_api::ImageKey;
use webrender_api::units::{DeviceIntSize, DeviceSize};

use crate::anchor_positioning::AnchorContext;
use crate::fades::Fades;
use crate::numbering::CurrentNumbering;

pub(crate) type CachedImageOrError = Result<CachedImage, ResolveImageError>;

/// Changed for Sanderling: an entry of `resolved_images_cache`, which knows when it was needed.
pub(crate) struct StyleImage {
    image: CachedImageOrError,
    last_used: Mutex<Instant>,
}

impl StyleImage {
    fn new(image: CachedImageOrError) -> Self {
        Self {
            image,
            last_used: Mutex::new(Instant::now()),
        }
    }

    fn get(&self) -> CachedImageOrError {
        *self.last_used.lock() = Instant::now();
        self.image.clone()
    }

    /// How much memory the picture takes, once it has been decoded.
    fn size(&self) -> usize {
        match &self.image {
            Ok(CachedImage::Raster(image)) => image.bytes.len(),
            _ => 0,
        }
    }
}

/// Added for Sanderling: how many bytes of pictures in styles a page may keep without showing them.
const MAX_RESOLVED_IMAGE_BYTES: usize = 64 * 1024 * 1024;

/// Added for Sanderling: how long pictures in styles are kept at least after they were shown.
const KEEP_RESOLVED_IMAGE_FOR: Duration = Duration::from_secs(10);

pub(crate) struct LayoutContext<'a> {
    /// Sanderling: for boxes that are anchored to others.
    pub anchoring: AnchorContext,

    /// Sanderling: elements of which only the opacity changed.
    pub fades: Fades,

    /// Sanderling: whether some style makes an element a container for size queries.
    pub has_containers: AtomicBool,

    /// Sanderling: whether some element has its contents left out until it is near.
    pub has_skipped_contents: AtomicBool,

    /// Sanderling: whether `content-visibility: auto` may leave out what can't be seen. Paper and
    /// screen readers get everything.
    pub may_skip_contents: bool,

    /// Sanderling: whether the size of the window has changed (or the screen).
    pub has_device_changed: bool,

    /// Sanderling: the texts of counters, list items and quotes.
    pub numbering: CurrentNumbering,

    /// Bits shared by the layout and style system.
    pub style_context: SharedStyleContext<'a>,

    /// A FontContext to be used during layout.
    pub font_context: Arc<FontContext>,

    /// A collection of `<iframe>` sizes to send back to script.
    pub iframe_sizes: Mutex<IFrameSizes>,

    /// An [`ImageResolver`] used for resolving images during box and fragment
    /// tree construction. Later passed to display list construction.
    pub image_resolver: Arc<ImageResolver>,

    /// The [`PainterId`] that identifies which `RenderingContext` that this layout targets.
    pub painter_id: PainterId,

    /// Whether or not parallel layout should be allowed for this layout.
    pub allow_parallel_layout: bool,

    /// Sanderling: the style/layout Rayon pool, entered lazily only when a parallelizable batch
    /// actually meets the parallelism threshold (avoiding unconditional cross-thread bounces).
    pub rayon_pool: Option<&'a rayon::ThreadPool>,

    /// The minimum number of jobs that need to be larger than
    /// [`Self::parallelism_job_size_minimum`] in order to enable parallelism.
    pub parallelism_job_count_minimum: usize,

    /// The minimum size a job needs to be to be counted when determining if the number of
    /// jobs exceeds [`Self::parallelism_job_count_minimum`].
    pub parallelism_job_size_minimum: usize,

    /// The device dimensions on which this layout is running, in device pixels.
    pub device_size: Size2D<f32, DevicePixel>,
}

impl LayoutContext<'_> {
    pub(crate) fn should_parallelize(&self, number_of_jobs: usize) -> bool {
        self.allow_parallel_layout && number_of_jobs >= self.parallelism_job_count_minimum
    }

    pub(crate) fn should_parallelize_layout(&self, jobs: impl Iterator<Item = usize>) -> bool {
        if !self.allow_parallel_layout {
            return false;
        }
        // Sanderling: parallelize either when enough individual jobs meet the size minimum, or
        // when there are many smaller siblings whose combined work meets the same total budget
        // (such as hundreds of paragraphs or small flex/grid cards).
        let mut qualifying_count = 0usize;
        let mut total_jobs = 0usize;
        let mut total_size = 0usize;
        for job in jobs {
            if job >= self.parallelism_job_size_minimum {
                qualifying_count += 1;
            }
            total_jobs += 1;
            total_size = total_size.saturating_add(job);
        }
        qualifying_count >= self.parallelism_job_count_minimum ||
            (total_jobs >= self.parallelism_job_count_minimum.saturating_mul(2) &&
                total_size >=
                    self.parallelism_job_count_minimum
                        .saturating_mul(self.parallelism_job_size_minimum))
    }

    /// Sanderling: run `f` inside the layout Rayon thread pool if we are not already on a pool
    /// worker thread. Called only after `should_parallelize` / `should_parallelize_layout` is true.
    #[inline]
    pub(crate) fn in_rayon_pool<R: Send>(&self, f: impl FnOnce() -> R + Send) -> R {
        match self.rayon_pool {
            Some(pool) if pool.current_thread_index().is_none() => pool.install(f),
            _ => f(),
        }
    }
}

pub enum ResolvedImage<'a> {
    Gradient(&'a Gradient),
    Color(&'a Color),
    // The size is tracked explicitly as image-set images can specify their
    // natural resolution which affects the final size for raster images.
    Image {
        image: CachedImage,
        size: DeviceSize,
        url: ServoUrl,
    },
}

#[derive(Clone, Copy, Debug)]
pub enum ResolveImageError {
    LoadError,
    ImagePending,
    OnlyMetadata,
    InvalidUrl,
    MissingNode,
    ImageMissingFromImageSet,
    NotImplementedYet,
    None,
}

pub(crate) enum LayoutImageCacheResult {
    Pending,
    DataAvailable(ImageOrMetadataAvailable),
    LoadError,
}

pub(crate) struct ImageResolver {
    /// The origin of the `Document` that this [`ImageResolver`] resolves images for.
    pub origin: ImmutableOrigin,

    /// Reference to the script thread image cache.
    pub image_cache: Arc<dyn ImageCache>,

    /// A list of in-progress image loads to be shared with the script thread.
    pub pending_images: Mutex<Vec<PendingImage>>,

    /// A list of fully loaded vector images that need to be rasterized to a specific
    /// size determined by layout. This will be shared with the script thread.
    pub pending_rasterization_images: Mutex<Vec<PendingRasterizationImage>>,

    /// A list of `SVGSVGElement`s encountered during layout that are not
    /// serialized yet. This is needed to support inline SVGs as they are treated
    /// as replaced elements and the layout is responsible for triggering the
    /// network load for the corresponding serialized data: urls (similar to
    /// background images).
    pub pending_svg_elements_for_serialization: Mutex<Vec<UntrustedNodeAddress>>,

    /// A shared reference to script's map of DOM nodes with animated images. This is used
    /// to manage image animations in script and inform the script about newly animating
    /// nodes.
    pub animating_images: Arc<RwLock<AnimatingImages>>,

    // A cache that maps image resources used in CSS (e.g as the `url()` value
    // for `background-image` or `content` property) to the final resolved image data.
    pub resolved_images_cache: Arc<RwLock<FxHashMap<ServoUrl, StyleImage>>>,

    /// The current animation timeline value used to properly initialize animating images.
    pub animation_timeline_value: f64,

    /// Sanderling: how many device pixels a CSS pixel has.
    pub device_pixel_ratio: f32,
}

impl Drop for ImageResolver {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            assert!(self.pending_images.lock().is_empty());
            assert!(self.pending_rasterization_images.lock().is_empty());
            assert!(
                self.pending_svg_elements_for_serialization
                    .lock()
                    .is_empty()
            );
        }
    }
}

impl ImageResolver {
    pub(crate) fn get_or_request_image_or_meta(
        &self,
        node: OpaqueNode,
        url: ServoUrl,
        destination: LayoutImageDestination,
        is_internal_request: InternalRequest,
    ) -> LayoutImageCacheResult {
        // Check for available image or start tracking.
        let cache_result =
            self.image_cache
                .get_cached_image_status(url.clone(), &self.origin, None);

        match cache_result {
            ImageCacheResult::Available(img_or_meta) => {
                LayoutImageCacheResult::DataAvailable(img_or_meta)
            },
            // Image has been requested, is still pending. Return no image for this paint loop.
            // When the image loads it will trigger a reflow and/or repaint.
            ImageCacheResult::Pending(id) => {
                let image = PendingImage {
                    state: PendingImageState::PendingResponse,
                    node: node.into(),
                    id,
                    origin: self.origin.clone(),
                    destination,
                    is_internal_request,
                };
                self.pending_images.lock().push(image);
                LayoutImageCacheResult::Pending
            },
            // Not yet requested - request image or metadata from the cache
            ImageCacheResult::ReadyForRequest(id) => {
                let image = PendingImage {
                    state: PendingImageState::Unrequested(url),
                    node: node.into(),
                    id,
                    origin: self.origin.clone(),
                    destination,
                    is_internal_request,
                };
                self.pending_images.lock().push(image);
                LayoutImageCacheResult::Pending
            },
            // Image failed to load, so just return the same error.
            ImageCacheResult::FailedToLoadOrDecode => LayoutImageCacheResult::LoadError,
        }
    }

    pub(crate) fn handle_animated_image(&self, node: OpaqueNode, image: Arc<RasterImage>) {
        let mut animating_images = self.animating_images.write();
        if !image.should_animate() {
            animating_images.remove(node);
        } else {
            animating_images.maybe_insert_or_update(node, image, self.animation_timeline_value);
        }
    }

    pub(crate) fn get_cached_image_for_url(
        &self,
        node: OpaqueNode,
        url: ServoUrl,
        destination: LayoutImageDestination,
        is_internal_request: InternalRequest,
    ) -> Result<CachedImage, ResolveImageError> {
        if let Some(cached_image) = self.resolved_images_cache.read().get(&url) {
            return cached_image.get();
        }

        let result =
            self.get_or_request_image_or_meta(node, url.clone(), destination, is_internal_request);
        match result {
            LayoutImageCacheResult::DataAvailable(img_or_meta) => match img_or_meta {
                ImageOrMetadataAvailable::ImageAvailable { image, .. } => {
                    if let Some(image) = image.as_raster_image() {
                        self.handle_animated_image(node, image);
                    }

                    let mut resolved_images_cache = self.resolved_images_cache.write();
                    resolved_images_cache.insert(url, StyleImage::new(Ok(image.clone())));
                    Ok(image)
                },
                ImageOrMetadataAvailable::MetadataAvailable(..) => {
                    Result::Err(ResolveImageError::OnlyMetadata)
                },
            },
            LayoutImageCacheResult::Pending => Result::Err(ResolveImageError::ImagePending),
            LayoutImageCacheResult::LoadError => {
                let error = Err(ResolveImageError::LoadError);
                self.resolved_images_cache
                    .write()
                    .insert(url, StyleImage::new(error.clone()));
                error
            },
        }
    }

    /// Added for Sanderling: forgets pictures in styles that are no longer shown, when they take much
    /// memory. A page that keeps changing its background held on to every picture. Call this after
    /// the display list was built, which began at `build_started`.
    pub(crate) fn forget_old_images(&self, build_started: Instant) {
        let mut size: usize = {
            let cache = self.resolved_images_cache.read();
            cache.values().map(StyleImage::size).sum()
        };
        if size <= MAX_RESOLVED_IMAGE_BYTES {
            return;
        }
        let mut cache = self.resolved_images_cache.write();
        let mut old: Vec<_> = cache
            .iter()
            .map(|(url, image)| (*image.last_used.lock(), image.size(), url))
            .filter(|(last_used, size, _)| {
                *size > 0 &&
                    *last_used < build_started &&
                    last_used.elapsed() > KEEP_RESOLVED_IMAGE_FOR
            })
            .map(|(last_used, size, url)| (last_used, size, url.clone()))
            .collect();
        old.sort_unstable_by_key(|(last_used, ..)| *last_used);
        for (_, image_size, url) in old {
            if size <= MAX_RESOLVED_IMAGE_BYTES {
                break;
            }
            size -= image_size;
            cache.remove(&url);
        }
    }

    pub(crate) fn rasterize_vector_image(
        &self,
        image_id: PendingImageId,
        size: DeviceIntSize,
        node: OpaqueNode,
        svg_id: Option<Uuid>,
    ) -> Option<RasterImage> {
        match self
            .image_cache
            .rasterize_vector_image(image_id, size, self.device_pixel_ratio, svg_id)
        {
            RasterizationResult::Image(raster_image) => Some(raster_image),
            RasterizationResult::PendingRasterization => {
                self.pending_rasterization_images
                    .lock()
                    .push(PendingRasterizationImage {
                        id: image_id,
                        node: node.into(),
                        size,
                    });
                None
            },
            RasterizationResult::InvalidSvgParameters => None,
        }
    }

    /// Resolve a cached image to a WebRender [`ImageKey`]
    pub(crate) fn image_key_from_cached_image(
        &self,
        image: &CachedImage,
        size: DeviceIntSize,
        node: Option<OpaqueNode>,
    ) -> Option<ImageKey> {
        match image {
            CachedImage::Raster(raster_image) => raster_image.id,
            CachedImage::Vector(vector_image) => node.and_then(|node| {
                self.rasterize_vector_image(vector_image.id, size, node, vector_image.svg_id)
                    .and_then(|rasterized_image| rasterized_image.id)
            }),
        }
    }

    /// Sanderling: like [`Self::image_key_from_cached_image`], but for the pixels.
    pub(crate) fn raster_image_from_cached_image(
        &self,
        image: &CachedImage,
        size: DeviceIntSize,
        node: Option<OpaqueNode>,
    ) -> Option<Arc<RasterImage>> {
        match image {
            CachedImage::Raster(image) => Some(image.clone()),
            CachedImage::Vector(image) => self
                .rasterize_vector_image(image.id, size, node?, image.svg_id)
                .map(Arc::new),
        }
    }

    pub(crate) fn queue_svg_element_for_serialization(&self, element: ServoLayoutNode<'_>) {
        self.queue_svg_for_serialization(element.opaque());
    }

    pub(crate) fn queue_svg_for_serialization(&self, element: OpaqueNode) {
        self.pending_svg_elements_for_serialization
            .lock()
            .push(element.into())
    }

    pub(crate) fn resolve_image<'a>(
        &self,
        node: Option<OpaqueNode>,
        image: &'a Image,
    ) -> Result<ResolvedImage<'a>, ResolveImageError> {
        match image {
            // TODO: Add support for PaintWorklet and CrossFade rendering.
            Image::None => Result::Err(ResolveImageError::None),
            Image::CrossFade(_) => Result::Err(ResolveImageError::NotImplementedYet),
            Image::PaintWorklet(_) => Result::Err(ResolveImageError::NotImplementedYet),
            Image::Gradient(gradient) => Ok(ResolvedImage::Gradient(gradient)),
            Image::Image(color) => Ok(ResolvedImage::Color(color)),
            Image::Url(image_url) => {
                // FIXME: images won’t always have in intrinsic width or
                // height when support for SVG is added, or a WebRender
                // `ImageKey`, for that matter.
                //
                // FIXME: It feels like this should take into account the pseudo
                // element and not just the node.
                let image_url = image_url.url().ok_or(ResolveImageError::InvalidUrl)?;
                let node = node.ok_or(ResolveImageError::MissingNode)?;
                let image = self.get_cached_image_for_url(
                    node,
                    image_url.clone().into(),
                    LayoutImageDestination::DisplayListBuilding,
                    InternalRequest::No,
                )?;
                let metadata = image.metadata();
                let size = Size2D::new(metadata.width, metadata.height).to_f32();
                Ok(ResolvedImage::Image {
                    image,
                    size,
                    url: image_url.clone().into(),
                })
            },
            Image::ImageSet(image_set) => {
                image_set
                    .items
                    .get(image_set.selected_index)
                    .ok_or(ResolveImageError::ImageMissingFromImageSet)
                    .and_then(|image| {
                        self.resolve_image(node, &image.image)
                            .map(|info| match info {
                                ResolvedImage::Image {
                                    image: cached_image,
                                    url,
                                    ..
                                } => {
                                    // From <https://drafts.csswg.org/css-images-4/#image-set-notation>:
                                    // > A <resolution> (optional). This is used to help the UA decide
                                    // > which <image-set-option> to choose. If the image reference is
                                    // > for a raster image, it also specifies the image’s natural
                                    // > resolution, overriding any other source of data that might
                                    // > supply a natural resolution.
                                    let image_metadata = cached_image.metadata();
                                    let size = if cached_image.as_raster_image().is_some() {
                                        let scale_factor = image.resolution.dppx();
                                        Size2D::new(
                                            image_metadata.width as f32 / scale_factor,
                                            image_metadata.height as f32 / scale_factor,
                                        )
                                    } else {
                                        Size2D::new(image_metadata.width, image_metadata.height)
                                            .to_f32()
                                    };

                                    ResolvedImage::Image {
                                        image: cached_image,
                                        size,
                                        url,
                                    }
                                },
                                _ => info,
                            })
                    })
            },
            Image::LightDark(..) => unreachable!("light-dark() should be disabled"),
        }
    }
}
