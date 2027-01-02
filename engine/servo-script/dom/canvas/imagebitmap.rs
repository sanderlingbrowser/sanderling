/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, Ref};
use std::panic::catch_unwind;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dom_struct::dom_struct;
use euclid::default::{Point2D, Rect, Size2D};
use js::context::{JSContext, NoGC};
use js::realm::CurrentRealm;
use net_traits::image_cache::Image;
use pixels::{CorsStatus, Snapshot, SnapshotAlphaMode, SnapshotPixelFormat};
use rustc_hash::FxHashMap;
use script_bindings::cell::DomRefCell;
use script_bindings::error::{Error, Fallible};
use script_bindings::reflector::{AssociatedMemory, Reflector, reflect_dom_object};
use script_bindings::serializable::Serializable;
use script_bindings::structuredclone::StructuredData;
use servo_base::generic_channel::{GenericReceiver, GenericSharedMemory};
use servo_base::id::{ImageBitmapId, ImageBitmapIndex};
use servo_base::threadpool::ThreadPool;
use servo_canvas_traits::webgl::webgl_channel;
use servo_constellation_traits::SerializableImageBitmap;
use timers::TimerEventRequest;

use crate::dom::bindings::codegen::Bindings::ImageBitmapBinding::{
    ImageBitmapMethods, ImageBitmapOptions, ImageBitmapSource, ImageOrientation, PremultiplyAlpha,
    ResizeQuality,
};
use crate::dom::bindings::refcounted::{Trusted, TrustedPromise};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::transferable::Transferable;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise};
use crate::event_loop::slow_steps::Step;

/// What `createImageBitmap()` is asked to do with a picture.
#[derive(Clone, Copy)]
pub(crate) struct Transformation {
    orientation: ImageOrientation,
    premultiply_alpha: PremultiplyAlpha,
    resize_width: Option<u32>,
    resize_height: Option<u32>,
    resize_quality: ResizeQuality,
}

impl From<&ImageBitmapOptions> for Transformation {
    fn from(options: &ImageBitmapOptions) -> Self {
        Transformation {
            orientation: options.imageOrientation,
            premultiply_alpha: options.premultiplyAlpha,
            resize_width: options.resizeWidth,
            resize_height: options.resizeHeight,
            resize_quality: options.resizeQuality,
        }
    }
}

/// Where the pixels for an [`ImageBitmap`] come from.
enum Picture {
    Pixels(Snapshot),
    /// The bytes of a picture file.
    File(Vec<u8>),
}

/// How to make the pixels of an [`ImageBitmap`] again.
struct Origin {
    /// The bytes of the picture file.
    file: Vec<u8>,
    crop: Crop,
    transformation: Transformation,
}

/// The arguments of `createImageBitmap()`: left, top, width and height.
type Crop = (i32, i32, Option<i32>, Option<i32>);

impl Origin {
    fn decode(&self) -> Option<Snapshot> {
        // A picture that makes a decoder panic must not end the browser.
        catch_unwind(|| {
            let picture = pixels::load_from_memory(&self.file, CorsStatus::Safe)?.as_snapshot();
            let (sx, sy, sw, sh) = self.crop;
            ImageBitmap::crop_and_transform_bitmap_data(
                picture,
                sx,
                sy,
                sw,
                sh,
                self.transformation,
            )
        })
        .ok()
        .flatten()
    }
}

/// Smaller pictures keep their pixels, as making them again is not worth it.
const MIN_BYTES_TO_FORGET: usize = 256 * 1024;

/// How long a picture keeps its pixels if nobody uses them.
const PATIENCE: Duration = Duration::from_secs(1);

/// Pictures for textures are nearly always 512, 1024 or 2048 pixels wide and high. Pages draw others,
/// such as a map, on a canvas, and would stop until they are decoded.
fn is_probably_a_texture(size: Size2D<u32>) -> bool {
    size.width.is_power_of_two() && size.height.is_power_of_two()
}

/// How often a picture is decoded again before it is made to stay.
const MOST_DECODINGS: u32 = 3;

/// The pixels of an [`ImageBitmap`] for a texture.
pub(crate) enum TexturePixels {
    Here(Snapshot),
    /// Another thread makes them.
    Decoding {
        size: Size2D<u32>,
        format: SnapshotPixelFormat,
        pixels: GenericReceiver<GenericSharedMemory>,
    },
}

#[dom_struct]
pub(crate) struct ImageBitmap {
    /// Changed for Sanderling: the JavaScript engine knows how large the picture is, so that it
    /// collects pictures that a page forgot to close.
    reflector_: Reflector<AssociatedMemory>,
    /// The actual pixel data of the bitmap
    ///
    /// If this is `None`, then the bitmap data has been released by calling
    /// [`close`](https://html.spec.whatwg.org/multipage/#dom-imagebitmap-close)
    #[no_trace]
    bitmap_data: DomRefCell<Option<Snapshot>>,
    /// Added for Sanderling. 3D pages decode large pictures long before they need them, and often
    /// never close them. A picture that nobody has used for a while, or that is on its way to the
    /// graphics card, keeps only its file. The pixels are made again when somebody wants them.
    #[no_trace]
    #[ignore_malloc_size_of = "Counted by update_memory_size"]
    origin: DomRefCell<Option<Arc<Origin>>>,
    /// Size and format of the picture while the pixels are gone.
    #[no_trace]
    #[ignore_malloc_size_of = "Has nothing on the heap"]
    forgotten: Cell<Option<(Size2D<u32>, SnapshotPixelFormat)>>,
    last_use: Cell<Instant>,
    /// Whether a timer runs that will look if the pixels are still used. It keeps this alive, so
    /// it must be short, and there is only one.
    has_timer: Cell<bool>,
    /// How often the pixels were made again.
    decodings: Cell<u32>,
    origin_clean: Cell<bool>,
}

impl ImageBitmap {
    fn new_inherited(bitmap_data: Snapshot) -> ImageBitmap {
        ImageBitmap {
            reflector_: Reflector::new(),
            bitmap_data: DomRefCell::new(Some(bitmap_data)),
            origin: DomRefCell::new(None),
            forgotten: Cell::new(None),
            last_use: Cell::new(Instant::now()),
            has_timer: Cell::new(false),
            decodings: Cell::new(0),
            origin_clean: Cell::new(true),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        bitmap_data: Snapshot,
    ) -> DomRoot<ImageBitmap> {
        let bitmap = reflect_dom_object(
            cx,
            Box::new(ImageBitmap::new_inherited(bitmap_data)),
            global,
        );
        bitmap.update_memory_size();
        bitmap
    }

    fn update_memory_size(&self) {
        let size = self
            .bitmap_data
            .borrow()
            .as_ref()
            .map_or(0, |bitmap_data| bitmap_data.as_raw_bytes().len());
        let file = self
            .origin
            .borrow()
            .as_ref()
            .map_or(0, |origin| origin.file.len());
        self.reflector_.update_memory_size(self, size + file);
    }

    fn set_origin(&self, origin: Option<Origin>) {
        *self.origin.borrow_mut() = origin.map(Arc::new);
        self.update_memory_size();
        // Without this, the pixels go only when they are on their way to the graphics card.
        if self.size().is_none_or(is_probably_a_texture) {
            self.forget_after(PATIENCE);
        }
    }

    fn forget_after(&self, duration: Duration) {
        if self.origin.borrow().is_none() || self.has_timer.replace(true) {
            return;
        }
        let this = Trusted::new(self);
        let global = self.global();
        let task_source = global.task_manager().bitmap_task_source().to_sendable();
        global.schedule_timer(TimerEventRequest {
            // Timers cannot be set while one runs, so this is a task.
            callback: Box::new(move || {
                let this = this.clone();
                task_source.queue(task!(forget_unused_picture: move || {
                    this.root().forget_if_unused();
                }));
            }),
            duration,
        });
    }

    fn forget_if_unused(&self) {
        self.has_timer.set(false);
        if self.forgotten.get().is_some() {
            return;
        }
        match PATIENCE.checked_sub(self.last_use.get().elapsed()) {
            Some(rest) if !rest.is_zero() => self.forget_after(rest),
            _ => drop(self.forget()),
        }
    }

    /// Lets go of the pixels if they can be made again.
    fn forget(&self) -> Option<Snapshot> {
        if self.origin.borrow().is_none() {
            return None;
        }
        let bitmap_data = self.bitmap_data.borrow_mut().take()?;
        self.forgotten
            .set(Some((bitmap_data.size(), bitmap_data.format())));
        self.update_memory_size();
        Some(bitmap_data)
    }

    /// Makes the pixels again if they are gone.
    fn remember(&self) {
        self.last_use.set(Instant::now());
        if self.forgotten.take().is_none() {
            return;
        }
        let bitmap_data = self
            .origin
            .borrow()
            .as_ref()
            .and_then(|origin| origin.decode());
        *self.bitmap_data.borrow_mut() = bitmap_data;
        self.decodings.set(self.decodings.get() + 1);
        if self.decodings.get() >= MOST_DECODINGS {
            // The page needs it again and again.
            *self.origin.borrow_mut() = None;
        }
        self.update_memory_size();
    }

    pub(crate) fn bitmap_data(&self) -> Ref<'_, Option<Snapshot>> {
        let step = Step::new("decoding of an image bitmap");
        self.remember();
        drop(step);
        self.forget_after(PATIENCE);
        self.bitmap_data.borrow()
    }

    /// The pixels for a drawing on a canvas. They stay from now on: pages draw the same picture again
    /// after seconds, such as a map, and would stop each time until it is decoded.
    pub(crate) fn pixels_for_canvas(&self) -> Option<Snapshot> {
        let bitmap_data = self.bitmap_data().clone();
        if self.origin.take().is_some() {
            self.update_memory_size();
        }
        bitmap_data
    }

    /// The pixels for a texture. Unless the page wants to `keep` them, they will probably not be
    /// needed again.
    pub(crate) fn texture_pixels(&self, keep: bool) -> Option<TexturePixels> {
        let forgotten = self.forgotten.get();
        let is_last_decoding = self.decodings.get() + 1 >= MOST_DECODINGS;
        if keep || (forgotten.is_some() && is_last_decoding) {
            return self.bitmap_data().clone().map(TexturePixels::Here);
        }
        let Some((size, format)) = forgotten else {
            let bitmap_data = self.forget().or_else(|| self.bitmap_data().clone());
            return bitmap_data.map(TexturePixels::Here);
        };
        let origin = self.origin.borrow().clone()?;
        let (sender, pixels) = webgl_channel()?;
        self.decodings.set(self.decodings.get() + 1);
        ThreadPool::global().spawn(move || {
            if let Some(bitmap_data) = origin.decode() {
                // An error means that the page is gone.
                let _ = sender.send(bitmap_data.into_shared().shared_memory());
            }
        });
        Some(TexturePixels::Decoding {
            size,
            format,
            pixels,
        })
    }

    fn size(&self) -> Option<Size2D<u32>> {
        match self.forgotten.get() {
            Some((size, _)) => Some(size),
            None => Some(self.bitmap_data.borrow().as_ref()?.size()),
        }
    }

    pub(crate) fn origin_is_clean(&self) -> bool {
        self.origin_clean.get()
    }

    pub(crate) fn set_origin_clean(&self, origin_is_clean: bool) {
        self.origin_clean.set(origin_is_clean);
    }

    /// Return the value of the [`[[Detached]]`](https://html.spec.whatwg.org/multipage/#detached)
    /// internal slot
    pub(crate) fn is_detached(&self) -> bool {
        self.size().is_none()
    }

    /// <https://html.spec.whatwg.org/multipage/#cropped-to-the-source-rectangle-with-formatting>
    pub(crate) fn crop_and_transform_bitmap_data(
        input: Snapshot,
        mut sx: i32,
        mut sy: i32,
        sw: Option<i32>,
        sh: Option<i32>,
        options: Transformation,
    ) -> Option<Snapshot> {
        let input_size = input.size().to_i32();

        // Step 2. If sx, sy, sw and sh are specified, let sourceRectangle be a rectangle whose corners
        // are the four points (sx, sy), (sx+sw, sy), (sx+sw, sy+sh), (sx, sy+sh). Otherwise,
        // let sourceRectangle be a rectangle whose corners are the four points (0, 0), (width of input, 0),
        // (width of input, height of input), (0, height of input). If either sw or sh are negative,
        // then the top-left corner of this rectangle will be to the left or above the (sx, sy) point.
        let sw = sw.map_or(input_size.width, |width| {
            if width < 0 {
                sx = sx.saturating_add(width);
                width.saturating_abs()
            } else {
                width
            }
        });

        let sh = sh.map_or(input_size.height, |height| {
            if height < 0 {
                sy = sy.saturating_add(height);
                height.saturating_abs()
            } else {
                height
            }
        });

        let source_rect = Rect::new(Point2D::new(sx, sy), Size2D::new(sw, sh));

        // Whether the byte length of the source bitmap exceeds the supported range.
        // In the case the source is too large, we should fail, and that is not defined.
        // <https://github.com/whatwg/html/issues/3323>
        let Some(source_byte_length) = pixels::compute_rgba8_byte_length_if_within_limit(
            source_rect.size.width as usize,
            source_rect.size.height as usize,
        ) else {
            log::warn!(
                "Failed to allocate bitmap of size {:?}, too large",
                source_rect.size
            );
            return None;
        };

        // Step 3. Let outputWidth be determined as follows:
        // Step 4. Let outputHeight be determined as follows:
        let output_size = match (options.resize_width, options.resize_height) {
            (Some(width), Some(height)) => Size2D::new(width, height),
            (Some(width), None) => {
                let height =
                    source_rect.size.height as f64 * width as f64 / source_rect.size.width as f64;
                Size2D::new(width, height.round() as u32)
            },
            (None, Some(height)) => {
                let width =
                    source_rect.size.width as f64 * height as f64 / source_rect.size.height as f64;
                Size2D::new(width.round() as u32, height)
            },
            (None, None) => source_rect.size.to_u32(),
        };

        // Whether the byte length of the output bitmap exceeds the supported range.
        // In the case the output is too large, we should fail, and that is not defined.
        // <https://github.com/whatwg/html/issues/3323>
        let Some(output_byte_length) = pixels::compute_rgba8_byte_length_if_within_limit(
            output_size.width as usize,
            output_size.height as usize,
        ) else {
            log::warn!(
                "Failed to allocate bitmap of size {:?}, too large",
                output_size
            );
            return None;
        };

        // TODO: Take into account the image orientation (such as EXIF metadata).

        // Step 5. Place input on an infinite transparent black grid plane, positioned so that
        // its top left corner is at the origin of the plane, with the x-coordinate increasing to the right,
        // and the y-coordinate increasing down, and with each pixel in the input image data occupying a cell
        // on the plane's grid.
        let input_rect = Rect::new(Point2D::zero(), input_size);

        let input_rect_cropped = source_rect
            .intersection(&input_rect)
            .unwrap_or(Rect::zero());

        // Early out for empty tranformations.
        if input_rect_cropped.is_empty() {
            return Some(Snapshot::cleared(output_size));
        }

        // Step 6. Let output be the rectangle on the plane denoted by sourceRectangle.
        let source = if source_rect == input_rect {
            input
        } else {
            let mut source = Snapshot::from_vec(
                source_rect.size.cast(),
                input.format(),
                input.alpha_mode(),
                vec![0; source_byte_length],
            );

            let source_rect_cropped = Rect::new(
                Point2D::new(
                    input_rect_cropped.origin.x - source_rect.origin.x,
                    input_rect_cropped.origin.y - source_rect.origin.y,
                ),
                input_rect_cropped.size,
            );

            pixels::copy_rgba8_image(
                input.size(),
                input_rect_cropped.cast(),
                input.as_raw_bytes(),
                source.size(),
                source_rect_cropped.cast(),
                source.as_raw_bytes_mut(),
            );
            source
        };

        // Step 7. Scale output to the size specified by outputWidth and outputHeight.
        let mut output = if source.size() != output_size {
            let quality = match options.resize_quality {
                ResizeQuality::Pixelated => pixels::FilterQuality::None,
                ResizeQuality::Low => pixels::FilterQuality::Low,
                ResizeQuality::Medium => pixels::FilterQuality::Medium,
                ResizeQuality::High => pixels::FilterQuality::High,
            };

            let Some(output_data) = pixels::scale_rgba8_image(
                source.size(),
                source.as_raw_bytes(),
                output_size,
                quality,
            ) else {
                log::warn!(
                    "Failed to scale the bitmap of size {:?} to required size {:?}",
                    source.size(),
                    output_size
                );
                return None;
            };

            debug_assert_eq!(output_data.len(), output_byte_length);

            Snapshot::from_vec(
                output_size,
                source.format(),
                source.alpha_mode(),
                output_data,
            )
        } else {
            source
        };

        // Step 8. If the value of the imageOrientation member of options is "flipY",
        // output must be flipped vertically, disregarding any image orientation metadata
        // of the source (such as EXIF metadata), if any.
        if options.orientation == ImageOrientation::FlipY {
            pixels::flip_y_rgba8_image_inplace(output.size(), output.as_raw_bytes_mut());
        }

        // TODO: Step 9. If image is an img element or a Blob object, let val be the value
        // of the colorSpaceConversion member of options, and then run these substeps:

        // Step 10. Let val be the value of premultiplyAlpha member of options,
        // and then run these substeps:
        // TODO: Preserve the original input pixel format and perform conversion on demand.
        match options.premultiply_alpha {
            PremultiplyAlpha::Default | PremultiplyAlpha::Premultiply => {
                output.transform(
                    SnapshotAlphaMode::Transparent {
                        premultiplied: true,
                    },
                    SnapshotPixelFormat::BGRA,
                );
            },
            PremultiplyAlpha::None => {
                output.transform(
                    SnapshotAlphaMode::Transparent {
                        premultiplied: false,
                    },
                    SnapshotPixelFormat::BGRA,
                );
            },
        }

        // Step 11. Return output.
        Some(output)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-createimagebitmap>
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn create_image_bitmap(
        global_scope: &GlobalScope,
        image: ImageBitmapSource,
        sx: i32,
        sy: i32,
        sw: Option<i32>,
        sh: Option<i32>,
        options: &ImageBitmapOptions,
        realm: &mut CurrentRealm,
    ) -> RootedPromise {
        let p = Promise::new_in_realm(realm);

        // Step 1. If either sw or sh is given and is 0, then return a promise rejected with a RangeError.
        if sw.is_some_and(|w| w == 0) {
            p.reject_error(
                realm,
                Error::Range(c"'sw' must be a non-zero value".to_owned()),
            );
            return p;
        }

        if sh.is_some_and(|h| h == 0) {
            p.reject_error(
                realm,
                Error::Range(c"'sh' must be a non-zero value".to_owned()),
            );
            return p;
        }

        // Step 2. If either options's resizeWidth or options's resizeHeight is present and is 0,
        // then return a promise rejected with an "InvalidStateError" DOMException.
        if options.resizeWidth.is_some_and(|w| w == 0) {
            p.reject_error(realm, Error::InvalidState(None));
            return p;
        }

        if options.resizeHeight.is_some_and(|h| h == 0) {
            p.reject_error(realm, Error::InvalidState(None));
            return p;
        }

        // Step 3. Check the usability of the image argument. If this throws an exception or returns bad,
        // then return a promise rejected with an "InvalidStateError" DOMException.
        // Step 6. Switch on image:
        //
        // Sanderling: this only finds out where the pixels come from. Reading, cropping and scaling
        // them takes milliseconds for each picture, so another thread does it.
        let (picture, origin_is_clean) = match image {
            ImageBitmapSource::HTMLImageElement(ref image) => {
                // <https://html.spec.whatwg.org/multipage/#check-the-usability-of-the-image-argument>
                if !image.is_usable().is_ok_and(|u| u) {
                    p.reject_error(realm, Error::InvalidState(None));
                    return p;
                }

                // If no ImageBitmap object can be constructed, then the promise
                // is rejected instead.
                // Sanderling: an SVG file that says nothing about its size has to be given one.
                if let Some(Image::Vector(vector_image)) = image.image_data() &&
                    !vector_image.has_width &&
                    !vector_image.has_height &&
                    (options.resizeWidth.is_none() || options.resizeHeight.is_none())
                {
                    p.reject_error(realm, Error::InvalidState(None));
                    return p;
                }

                let Some(snapshot) = image.get_raster_image_data() else {
                    p.reject_error(realm, Error::InvalidState(None));
                    return p;
                };

                // Step 6.4. If image is not origin-clean, then set the origin-clean flag
                // of imageBitmap's bitmap to false.
                (
                    Picture::Pixels(snapshot),
                    image.same_origin(&GlobalScope::entry().origin()),
                )
            },
            ImageBitmapSource::HTMLVideoElement(ref video) => {
                // <https://html.spec.whatwg.org/multipage/#check-the-usability-of-the-image-argument>
                if !video.is_usable() {
                    p.reject_error(realm, Error::InvalidState(None));
                    return p;
                }

                // Step 6.1. If image's networkState attribute is NETWORK_EMPTY, then return
                // a promise rejected with an "InvalidStateError" DOMException.
                if video.is_network_state_empty() {
                    p.reject_error(realm, Error::InvalidState(None));
                    return p;
                }

                // If no ImageBitmap object can be constructed, then the promise is rejected instead.
                let Some(snapshot) = video.get_current_frame_data() else {
                    p.reject_error(realm, Error::InvalidState(None));
                    return p;
                };

                // Step 6.3. If image is not origin-clean, then set the origin-clean flag
                // of imageBitmap's bitmap to false.
                (Picture::Pixels(snapshot), video.origin_is_clean())
            },
            ImageBitmapSource::HTMLCanvasElement(ref canvas) => {
                // <https://html.spec.whatwg.org/multipage/#check-the-usability-of-the-image-argument>
                if canvas.get_size().is_empty() {
                    p.reject_error(realm, Error::InvalidState(None));
                    return p;
                }

                // If no ImageBitmap object can be constructed, then the promise is rejected instead.
                let Some(snapshot) = canvas.get_image_data() else {
                    p.reject_error(realm, Error::InvalidState(None));
                    return p;
                };

                // Step 6.2. Set the origin-clean flag of the imageBitmap's bitmap to the same value
                // as the origin-clean flag of image's bitmap.
                (Picture::Pixels(snapshot), canvas.origin_is_clean())
            },
            ImageBitmapSource::ImageBitmap(ref bitmap) => {
                // <https://html.spec.whatwg.org/multipage/#check-the-usability-of-the-image-argument>
                if bitmap.is_detached() {
                    p.reject_error(realm, Error::InvalidState(None));
                    return p;
                }

                // If no ImageBitmap object can be constructed, then the promise is rejected instead.
                let Some(snapshot) = bitmap.bitmap_data().clone() else {
                    p.reject_error(realm, Error::InvalidState(None));
                    return p;
                };

                // Step 6.2. Set the origin-clean flag of imageBitmap's bitmap to the same value
                // as the origin-clean flag of image's bitmap.
                (Picture::Pixels(snapshot), bitmap.origin_is_clean())
            },
            ImageBitmapSource::OffscreenCanvas(ref canvas) => {
                // <https://html.spec.whatwg.org/multipage/#check-the-usability-of-the-image-argument>
                if canvas.get_size().is_empty() {
                    p.reject_error(realm, Error::InvalidState(None));
                    return p;
                }

                // If no ImageBitmap object can be constructed, then the promise is rejected instead.
                let Some(snapshot) = canvas.get_image_data() else {
                    p.reject_error(realm, Error::InvalidState(None));
                    return p;
                };

                // Step 6.2. Set the origin-clean flag of the imageBitmap's bitmap to the same value
                // as the origin-clean flag of image's bitmap.
                (Picture::Pixels(snapshot), canvas.origin_is_clean())
            },
            ImageBitmapSource::Blob(ref blob) => {
                // Step 6.1. Let imageData be the result of reading image's data.
                // If an error occurs during reading of the object, then queue
                // a global task, using the bitmap task source, to reject promise
                // with an "InvalidStateError" DOMException and abort these steps.
                (Picture::File(blob.get_bytes().unwrap_or_default()), true)
            },
            ImageBitmapSource::ImageData(ref image_data) => {
                // Step 6.1. Let buffer be image's data attribute value's [[ViewedArrayBuffer]] internal slot.
                // Step 6.2. If IsDetachedBuffer(buffer) is true, then return a promise rejected
                // with an "InvalidStateError" DOMException.
                if image_data.is_detached(realm) {
                    p.reject_error(realm, Error::InvalidState(None));
                    return p;
                }

                let alpha_mode = SnapshotAlphaMode::Transparent {
                    premultiplied: false,
                };

                let snapshot = Snapshot::from_vec(
                    image_data.get_size().cast(),
                    SnapshotPixelFormat::RGBA,
                    alpha_mode,
                    image_data.to_vec(realm.no_gc()),
                );

                (Picture::Pixels(snapshot), true)
            },
            ImageBitmapSource::CSSStyleValue(_) => {
                // TODO: CSSStyleValue is not part of ImageBitmapSource
                // <https://html.spec.whatwg.org/multipage/#imagebitmapsource>
                p.reject_error(realm, Error::NotSupported(None));
                return p;
            },
        };

        let transformation = Transformation::from(options);
        let task_source = global_scope
            .task_manager()
            .bitmap_task_source()
            .to_sendable();
        let trusted_promise = TrustedPromise::from(&p);
        let trusted_global = Trusted::new(global_scope);
        ThreadPool::global().spawn(move || {
            let crop = (sx, sy, sw, sh);
            let (bitmap_data, origin) = match picture {
                // Set imageBitmap's bitmap data to the picture, cropped to the source rectangle
                // with formatting.
                Picture::Pixels(snapshot) => {
                    let bitmap_data = catch_unwind(|| {
                        ImageBitmap::crop_and_transform_bitmap_data(
                            snapshot,
                            sx,
                            sy,
                            sw,
                            sh,
                            transformation,
                        )
                    });
                    (bitmap_data.ok().flatten(), None)
                },
                // Step 6.2. Apply the image sniffing rules to determine the file
                // format of imageData, with MIME type of image (as given by
                // image's type attribute) giving the official type.
                // Step 6.3. If imageData is not in a supported image file format
                // (e.g., it's not an image at all), or if imageData is corrupted
                // in some fatal way such that the image dimensions cannot be obtained
                // (e.g., a vector graphic with no natural size), then queue
                // a global task, using the bitmap task source, to reject promise
                // with an "InvalidStateError" DOMException and abort these steps.
                Picture::File(file) => {
                    let origin = Origin {
                        file,
                        crop,
                        transformation,
                    };
                    let bitmap_data = origin.decode();
                    let size = bitmap_data
                        .as_ref()
                        .map_or(0, |bitmap_data| bitmap_data.as_raw_bytes().len());
                    let is_worth_it = size >= MIN_BYTES_TO_FORGET && origin.file.len() < size / 2;
                    (bitmap_data, is_worth_it.then_some(origin))
                },
            };

            // Queue a global task, using the bitmap task source, to resolve promise with
            // imageBitmap.
            task_source.queue(task!(settle_image_bitmap: move |cx| {
                let promise = trusted_promise.root(cx);
                let Some(bitmap_data) = bitmap_data else {
                    promise.reject_error(cx, Error::InvalidState(None));
                    return;
                };
                let image_bitmap = ImageBitmap::new(cx, &trusted_global.root(), bitmap_data);
                image_bitmap.set_origin_clean(origin_is_clean);
                image_bitmap.set_origin(origin);
                promise.resolve_native(cx, &image_bitmap);
            }));
        });

        // Step 7. Return promise.
        p
    }
}

impl Serializable<crate::DomTypeHolder> for ImageBitmap {
    type Index = ImageBitmapIndex;
    type Data = SerializableImageBitmap;

    /// <https://html.spec.whatwg.org/multipage/#the-imagebitmap-interface:serialization-steps>
    fn serialize(&self, _no_gc: &NoGC) -> Result<(ImageBitmapId, Self::Data), ()> {
        // <https://html.spec.whatwg.org/multipage/#structuredserializeinternal>
        // Step 19.1. If value has a [[Detached]] internal slot whose value is
        // true, then throw a "DataCloneError" DOMException.
        if self.is_detached() {
            return Err(());
        }

        // Step 1. If value's origin-clean flag is not set, then throw a
        // "DataCloneError" DOMException.
        if !self.origin_is_clean() {
            return Err(());
        }

        let Some(bitmap_data) = &*self.bitmap_data() else {
            return Err(());
        };

        // Step 2. Set serialized.[[BitmapData]] to a copy of value's bitmap data.
        let serialized = SerializableImageBitmap {
            bitmap_data: bitmap_data.to_shared(),
        };

        Ok((ImageBitmapId::new(), serialized))
    }

    /// <https://html.spec.whatwg.org/multipage/#the-imagebitmap-interface:deserialization-steps>
    fn deserialize(
        cx: &mut JSContext,
        owner: &GlobalScope,
        serialized: Self::Data,
    ) -> Result<DomRoot<Self>, ()> {
        // Step 1. Set value's bitmap data to serialized.[[BitmapData]].
        Ok(ImageBitmap::new(
            cx,
            owner,
            serialized.bitmap_data.to_owned(),
        ))
    }

    fn serialized_storage<'a>(
        data: StructuredData<'a, '_>,
    ) -> &'a mut Option<FxHashMap<ImageBitmapId, Self::Data>> {
        match data {
            StructuredData::Reader(r) => &mut r.image_bitmaps,
            StructuredData::Writer(w) => &mut w.image_bitmaps,
        }
    }
}

impl Transferable for ImageBitmap {
    type Index = ImageBitmapIndex;
    type Data = SerializableImageBitmap;

    /// <https://html.spec.whatwg.org/multipage/#the-imagebitmap-interface:transfer-steps>
    fn transfer(&self, cx: &mut JSContext) -> Fallible<(ImageBitmapId, SerializableImageBitmap)> {
        // <https://html.spec.whatwg.org/multipage/#structuredserializewithtransfer>
        // Step 5.2. If transferable has a [[Detached]] internal slot and
        // transferable.[[Detached]] is true, then throw a "DataCloneError"
        // DOMException.
        if self.is_detached() {
            return Err(Error::DataClone(None));
        }

        // Step 1. If value's origin-clean flag is not set, then throw a
        // "DataCloneError" DOMException.
        if !self.origin_is_clean() {
            return Err(Error::DataClone(None));
        }

        self.remember();
        let Some(bitmap_data) = self.bitmap_data.safe_borrow_mut(cx.no_gc()).take() else {
            return Err(Error::DataClone(None));
        };
        self.set_origin(None);
        self.update_memory_size();

        // Step 2. Set dataHolder.[[BitmapData]] to value's bitmap data.
        // Step 3. Unset value's bitmap data.
        let transferred = SerializableImageBitmap {
            bitmap_data: bitmap_data.into_shared(),
        };

        Ok((ImageBitmapId::new(), transferred))
    }

    /// <https://html.spec.whatwg.org/multipage/#the-imagebitmap-interface:transfer-receiving-steps>
    fn transfer_receive(
        cx: &mut JSContext,
        owner: &GlobalScope,
        _: ImageBitmapId,
        transferred: SerializableImageBitmap,
    ) -> Result<DomRoot<Self>, ()> {
        // Step 1. Set value's bitmap data to serialized.[[BitmapData]].
        Ok(ImageBitmap::new(
            cx,
            owner,
            transferred.bitmap_data.to_owned(),
        ))
    }

    fn serialized_storage<'a>(
        data: StructuredData<'a, '_>,
    ) -> &'a mut Option<FxHashMap<ImageBitmapId, Self::Data>> {
        match data {
            StructuredData::Reader(r) => &mut r.transferred_image_bitmaps,
            StructuredData::Writer(w) => &mut w.transferred_image_bitmaps,
        }
    }
}

impl ImageBitmapMethods<crate::DomTypeHolder> for ImageBitmap {
    /// <https://html.spec.whatwg.org/multipage/#dom-imagebitmap-height>
    fn Height(&self) -> u32 {
        // Step 1. If this's [[Detached]] internal slot's value is true, then return 0.
        if self.is_detached() {
            return 0;
        }

        // Step 2. Return this's height, in CSS pixels.
        self.size().unwrap_or_default().height
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-imagebitmap-width>
    fn Width(&self) -> u32 {
        // Step 1. If this's [[Detached]] internal slot's value is true, then return 0.
        if self.is_detached() {
            return 0;
        }

        // Step 2. Return this's width, in CSS pixels.
        self.size().unwrap_or_default().width
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-imagebitmap-close>
    fn Close(&self) {
        // Step 1. Set this's [[Detached]] internal slot value to true.
        // Step 2. Unset this's bitmap data.
        // NOTE: The existence of the bitmap data is the internal slot in our implementation
        self.bitmap_data.borrow_mut().take();
        self.forgotten.set(None);
        self.set_origin(None);
    }
}
