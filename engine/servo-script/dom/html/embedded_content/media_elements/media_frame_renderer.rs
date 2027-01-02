/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::{Arc, Mutex, RwLock, Weak};

use euclid::default::Size2D;
use layout_api::{MediaFrame, MediaFrameColor};
use media::{GLPlayerMsg, GLPlayerMsgForward, WindowGLContext};
use paint_api::{CrossProcessPaintApi, ImageUpdate, SerializableImageData};
use pixels::RasterImage;
use servo_base::generic_channel::{GenericCallback, GenericSharedMemory};
use servo_base::id::WebViewId;
use servo_media::player::video::{VideoColor, VideoFrame, VideoFrameRenderer, VideoMatrix};
use smallvec::SmallVec;
use webrender_api::{
    ColorRange, ExternalImageData, ExternalImageId, ExternalImageType, ImageBufferKind,
    ImageDescriptor, ImageDescriptorFlags, ImageFormat, ImageKey, YuvColorSpace,
};

use crate::dom::media::smallwindow::SmallWindow;
use crate::tasks::task_source::SendableTaskSource;

#[derive(MallocSizeOf, PartialEq)]
enum FrameStatus {
    Locked,
    Unlocked,
}

#[derive(MallocSizeOf)]
pub(crate) struct FrameHolder(FrameStatus, VideoFrame);

impl FrameHolder {
    fn new(frame: VideoFrame) -> FrameHolder {
        FrameHolder(FrameStatus::Unlocked, frame)
    }

    fn lock(&mut self) {
        if self.0 == FrameStatus::Unlocked {
            self.0 = FrameStatus::Locked;
        };
    }

    fn unlock(&mut self) {
        if self.0 == FrameStatus::Locked {
            self.0 = FrameStatus::Unlocked;
        };
    }

    fn set(&mut self, new_frame: VideoFrame) {
        if self.0 == FrameStatus::Unlocked {
            self.1 = new_frame
        };
    }

    fn get(&self) -> (u32, Size2D<i32>, usize) {
        if self.0 == FrameStatus::Locked {
            (
                self.1.get_texture_id(),
                Size2D::new(self.1.get_width(), self.1.get_height()),
                0,
            )
        } else {
            unreachable!();
        }
    }

    pub(crate) fn get_frame(&self) -> VideoFrame {
        self.1.clone()
    }
}

/// Sanderling: for how many frames images that were replaced are kept, because what is on screen
/// refers to them until the page has been laid out again.
const FRAMES_TO_KEEP_IMAGES: u8 = 10;

/// Sanderling: WebRender puts images up to this size together in large textures, which it cannot do
/// with those that have two values for each pixel. It would panic.
const LARGEST_SHARED_IMAGE: i32 = 512;

#[derive(MallocSizeOf)]
pub(crate) struct MediaFrameRenderer {
    webview_id: WebViewId,
    player_id: Option<usize>,
    #[conditional_malloc_size_of]
    glplayer_id: Arc<RwLock<Option<u64>>>,
    paint_api: CrossProcessPaintApi,
    player_context: WindowGLContext,
    current_frame: Option<MediaFrame>,
    /// The images of earlier frames of another size, and how many frames they are still kept for.
    old_images: Vec<(ImageKey, u8)>,
    current_frame_holder: Option<FrameHolder>,
    /// <https://html.spec.whatwg.org/multipage/#poster-frame>
    poster_frame: Option<MediaFrame>,
    /// Added for Sanderling: tells the image cache that the picture of `poster_frame` is in use.
    #[conditional_malloc_size_of]
    poster_image: Option<Arc<RasterImage>>,
    /// Added for Sanderling: gets every picture, too.
    #[ignore_malloc_size_of = "Small"]
    small_window: Option<Arc<SmallWindow>>,
}

impl MediaFrameRenderer {
    pub(crate) fn new(
        webview_id: WebViewId,
        paint_api: CrossProcessPaintApi,
        player_context: WindowGLContext,
    ) -> Self {
        Self {
            webview_id,
            player_id: None,
            glplayer_id: Arc::new(RwLock::new(None)),
            paint_api,
            player_context,
            current_frame: None,
            old_images: Vec::new(),
            current_frame_holder: None,
            poster_frame: None,
            poster_image: None,
            small_window: None,
        }
    }

    pub(crate) fn set_small_window(&mut self, small_window: Option<Arc<SmallWindow>>) {
        self.small_window = small_window;
    }

    pub(crate) fn current_frame(&self) -> Option<MediaFrame> {
        self.current_frame
    }

    pub(crate) fn poster_frame(&self) -> Option<MediaFrame> {
        self.poster_frame
    }

    pub(crate) fn current_frame_holder(&self) -> Option<&FrameHolder> {
        self.current_frame_holder.as_ref()
    }

    pub(crate) fn setup(
        &mut self,
        player_id: usize,
        task_source: SendableTaskSource,
        weak_video_renderer: Weak<Mutex<MediaFrameRenderer>>,
    ) {
        self.player_id = Some(player_id);
        let glplayer_id = self.glplayer_id.clone();
        let callback = GenericCallback::new(move |message| {
            let message = message.unwrap();
            let weak_video_renderer = weak_video_renderer.clone();

            let glplayer_id = glplayer_id.clone();
            task_source.queue(task!(handle_glplayer_message: move || {
                trace!("GLPlayer message {:?}", message);

                let Some(video_renderer) = weak_video_renderer.upgrade() else {
                    return;
                };

                match message {
                    GLPlayerMsgForward::Lock(sender) => {
                        if let Some(holder) = video_renderer
                            .lock()
                            .unwrap()
                            .current_frame_holder
                            .as_mut() {
                                holder.lock();
                                sender.send(holder.get()).unwrap();
                            };
                    },
                    GLPlayerMsgForward::Unlock() => {
                        if let Some(holder) = video_renderer
                            .lock()
                            .unwrap()
                            .current_frame_holder
                            .as_mut() { holder.unlock() }
                    },
                    GLPlayerMsgForward::PlayerId(id) => {
                        let mut glplayer_id = glplayer_id.write().unwrap();
                        if let Some(already_set_id) = *glplayer_id {
                            error!("Player id already set to {already_set_id} will be replaced with {id}");
                        }
                        *glplayer_id = Some(id);
                    },
                }
            }));
        })
        .expect("Could not create callback");

        if let Some(glplayer_thread_sender) = &self.player_context.glplayer_thread_sender {
            glplayer_thread_sender
                .send(GLPlayerMsg::RegisterPlayer(callback))
                .unwrap();
        }
    }

    pub(crate) fn reset(&mut self) {
        self.player_id = None;

        if let Some(glplayer_id) = self.glplayer_id.write().unwrap().take() {
            self.player_context
                .send(GLPlayerMsg::UnregisterPlayer(glplayer_id));
        }

        self.current_frame_holder = None;

        let mut updates = SmallVec::new();

        self.retire_current_frame();
        for (image_key, _) in self.old_images.drain(..) {
            updates.push(ImageUpdate::DeleteImage(image_key));
        }

        if !updates.is_empty() {
            self.paint_api
                .update_images(self.webview_id.into(), updates);
        }
    }

    pub(crate) fn set_poster_frame(&mut self, image: Option<Arc<RasterImage>>) {
        self.poster_image = image.clone();
        self.poster_frame = image.and_then(|image| {
            image.id.map(|image_key| MediaFrame {
                image_key,
                width: image.metadata.width as i32,
                height: image.metadata.height as i32,
                color: None,
            })
        });
    }

    fn retire_current_frame(&mut self) {
        if let Some(frame) = self.current_frame.take() {
            let old = frame.image_keys().map(|key| (key, FRAMES_TO_KEEP_IMAGES));
            self.old_images.extend(old);
        }
    }

    /// Sanderling: the images that make up a frame. There are two if brightness and colours are
    /// apart, which share their memory, or three if it is a small one.
    fn images_for(
        &self,
        frame: &VideoFrame,
    ) -> SmallVec<[(ImageDescriptor, SerializableImageData); 3]> {
        let (width, height) = (frame.get_width(), frame.get_height());
        let flags = ImageDescriptorFlags::empty();
        let raw = |data| SerializableImageData::Raw(GenericSharedMemory::from_arc_vec(data));

        if let Some((planes, _)) = frame.planes() {
            let shared = || SerializableImageData::Raw(GenericSharedMemory::clone(planes));
            let flags = ImageDescriptorFlags::IS_OPAQUE;
            let brightness = ImageDescriptor::new(width, height, ImageFormat::R8, flags);
            let mut images = SmallVec::from_iter([(brightness, shared())]);
            let (width, height) = ((width + 1) / 2, (height + 1) / 2);
            let start = brightness.size.area();
            if width.max(height) > LARGEST_SHARED_IMAGE {
                let mut colors = ImageDescriptor::new(width, height, ImageFormat::RG8, flags);
                colors.offset = start;
                images.push((colors, shared()));
            } else {
                let colors = ImageDescriptor::new(width, height, ImageFormat::R8, flags);
                for which in 0..2 {
                    let values = planes[start as usize + which..].iter().step_by(2).copied();
                    images.push((colors, raw(Arc::new(values.collect()))));
                }
            }
            return images;
        }

        let data = match *self.glplayer_id.read().unwrap() {
            Some(glplayer_id) if frame.is_gl_texture() => {
                let texture_target = if frame.is_external_oes() {
                    ImageBufferKind::TextureExternal
                } else {
                    ImageBufferKind::Texture2D
                };

                SerializableImageData::External(ExternalImageData {
                    id: ExternalImageId(glplayer_id),
                    channel_index: 0,
                    image_type: ExternalImageType::TextureHandle(texture_target),
                    normalized_uvs: false,
                })
            },
            _ => raw(frame.get_data()),
        };
        let descriptor = ImageDescriptor::new(width, height, ImageFormat::BGRA8, flags);
        SmallVec::from_iter([(descriptor, data)])
    }
}

impl Drop for MediaFrameRenderer {
    fn drop(&mut self) {
        self.reset();
    }
}

impl VideoFrameRenderer for MediaFrameRenderer {
    fn render(&mut self, frame: VideoFrame) {
        if let Some(small_window) = &self.small_window {
            small_window.show(&frame, false);
        }

        if self.player_id.is_none() ||
            (frame.is_gl_texture() && self.glplayer_id.read().unwrap().is_none())
        {
            return;
        }

        let mut updates = SmallVec::new();

        self.old_images.retain_mut(|(image_key, frames)| {
            *frames -= 1;
            if *frames == 0 {
                updates.push(ImageUpdate::DeleteImage(*image_key));
            }
            *frames != 0
        });

        let color = frame.planes().map(|(_, color)| color);
        let fits = self.current_frame.is_some_and(|current_frame| {
            current_frame.width == frame.get_width() &&
                current_frame.height == frame.get_height() &&
                current_frame.color.map(|color| (color.space, color.range)) ==
                    color.map(space_and_range)
        });

        if fits && let Some(current_frame) = self.current_frame {
            if !frame.is_gl_texture() {
                for (image_key, (descriptor, data)) in
                    current_frame.image_keys().zip(self.images_for(&frame))
                {
                    updates.push(ImageUpdate::UpdateImage(image_key, descriptor, data, None));
                }
            }
            // Nothing else changes on the page, so it does not have to be laid out again.
            updates.push(ImageUpdate::Redraw);
        } else {
            let images = self.images_for(&frame);
            let keys = self
                .paint_api
                .generate_image_keys_blocking(self.webview_id, images.len());
            if keys.len() < images.len() {
                return;
            }

            self.retire_current_frame();
            self.current_frame = Some(MediaFrame {
                image_key: keys[0],
                width: frame.get_width(),
                height: frame.get_height(),
                color: color
                    .map(space_and_range)
                    .map(|(space, range)| MediaFrameColor {
                        image_key: keys[1],
                        red_key: keys.get(2).copied(),
                        space,
                        range,
                    }),
            });
            for (image_key, (descriptor, data)) in keys.into_iter().zip(images) {
                updates.push(ImageUpdate::AddImage(image_key, descriptor, data, false));
            }
        }

        self.current_frame_holder
            .get_or_insert_with(|| FrameHolder::new(frame.clone()))
            .set(frame);

        self.paint_api
            .update_images(self.webview_id.into(), updates);
    }
}

fn space_and_range(color: VideoColor) -> (YuvColorSpace, ColorRange) {
    let space = match color.matrix {
        VideoMatrix::Rec601 => YuvColorSpace::Rec601,
        VideoMatrix::Rec709 => YuvColorSpace::Rec709,
        VideoMatrix::Rec2020 => YuvColorSpace::Rec2020,
    };
    let range = if color.full_range {
        ColorRange::Full
    } else {
        ColorRange::Limited
    };
    (space, range)
}
