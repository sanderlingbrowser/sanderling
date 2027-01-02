/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: takes a page that runs from one [`Painter`] to another, for a tab that goes
//! to another window.
//!
//! The page does not hear of this, apart from a new size. Its [`WebViewId`] and the keys of its
//! fonts and images keep the number of the painter that it started with, its first one. [`Paint`]
//! knows where the page is now.
//!
//! Images belong to one page, so they go with it. Fonts belong to all pages that started with the
//! same painter. So the new painter gets a copy of all of them, and from then on hears of every
//! change to them, see [`Painter::has_fonts_of`].

use std::sync::Arc;

use euclid::Rect;
use paint_api::WebRenderImageHandlerType;
use rustc_hash::FxHashSet;
use servo_base::generic_channel::GenericSharedMemory;
use servo_base::id::{PainterId, PipelineId, WebViewId};
use webrender::{ResourceUpdate, Transaction};
use webrender_api::{
    BuiltDisplayList, Epoch, ExternalImageData, ExternalImageType, ImageData, ImageDescriptor,
    ImageKey, PipelineId as WebRenderPipelineId, RenderReasons,
};

use crate::painter::{MovedCanvases, Painter};
use crate::screenshot::ScreenshotRequest;
use crate::webview_renderer::WebViewRenderer;

struct MovedImage {
    key: ImageKey,
    descriptor: ImageDescriptor,
    pixels: Pixels,
    /// How many bytes all its pictures have, if it is animated.
    animated_length: Option<usize>,
}

enum Pixels {
    /// Memory that a page process has too. Each painter has its own number for it.
    Shared(Arc<GenericSharedMemory>),
    Other(ImageData),
}

/// All that a painter has of a page.
pub(crate) struct MovedWebView {
    renderer: WebViewRenderer,
    display_lists: Vec<(WebRenderPipelineId, Epoch, BuiltDisplayList)>,
    images: Vec<MovedImage>,
    canvases: MovedCanvases,
    screenshots: Vec<ScreenshotRequest>,
}

impl Painter {
    /// Whether this painter needs to hear of the fonts of pages that started with `first`.
    pub(crate) fn has_fonts_of(&self, first: PainterId) -> bool {
        self.painter_id == first || self.fonts_of.contains(&first)
    }

    pub(crate) fn export_fonts(&self, first: PainterId) -> Vec<ResourceUpdate> {
        self.webrender_api.export_fonts(first.into())
    }

    /// Adds the fonts of pages that started with `first`.
    pub(crate) fn add_fonts_of(&mut self, first: PainterId, fonts: Vec<ResourceUpdate>) {
        self.fonts_of.insert(first);
        let mut transaction = Transaction::new();
        transaction.update_resources(fonts);
        self.send_transaction(transaction);
    }

    /// Takes a page away, to give it to another painter. `images` are all that it may have.
    pub(crate) fn take_webview(
        &mut self,
        webview_id: WebViewId,
        images: Vec<ImageKey>,
    ) -> Option<MovedWebView> {
        let mut renderer = self.webview_renderers.remove(&webview_id)?;
        // Nothing that is only there for the change from one page to the next.
        let mut transaction = Transaction::new();
        renderer.close(&mut transaction);
        self.send_transaction(transaction);

        let pipelines: FxHashSet<PipelineId> = renderer.pipelines.keys().copied().collect();
        let exported = self
            .webrender_api
            .export_pipelines(
                self.webrender_document,
                pipelines.iter().map(|pipeline_id| pipeline_id.into()).collect(),
                images.clone(),
            )
            .unwrap_or_default();
        let canvases = self.frame_delayer.take_canvases(&images, &pipelines);
        let screenshots = self.screenshot_taker.take_requests(webview_id);

        let mut transaction = Transaction::new();
        // First, so that nothing that still shows goes.
        self.send_root_pipeline_display_list_in_transaction(&mut transaction);
        for pipeline_id in &pipelines {
            transaction.remove_pipeline(pipeline_id.into());
        }
        let images = exported
            .images
            .into_iter()
            .map(|(key, descriptor, data)| {
                let shared = (self.shared_image_ids.get(&key))
                    .and_then(|id| self.shared_images.get(id))
                    .map(Pixels::Shared);
                transaction.delete_image(key);
                self.release_shared_image(&mut transaction, key);
                MovedImage {
                    key,
                    descriptor,
                    pixels: shared.unwrap_or(Pixels::Other(data)),
                    animated_length: (self.animation_image_cache.remove(&key))
                        .map(|(_, length)| length),
                }
            })
            .collect();
        self.generate_frame(&mut transaction, RenderReasons::SCENE);
        self.send_transaction(transaction);
        self.last_mouse_move_position = None;

        Some(MovedWebView {
            renderer,
            display_lists: exported.display_lists,
            images,
            canvases,
            screenshots,
        })
    }

    /// Goes on with a page of another painter. The fonts have to be there already.
    pub(crate) fn put_webview(&mut self, webview_id: WebViewId, moved: MovedWebView) {
        let MovedWebView {
            mut renderer,
            display_lists,
            images,
            canvases,
            screenshots,
        } = moved;

        let mut transaction = Transaction::new();
        for image in images {
            let data = match image.pixels {
                Pixels::Shared(pixels) => self.share_image(image.key, pixels),
                Pixels::Other(data) => data,
            };
            if let Some(length) = image.animated_length {
                self.animation_image_cache
                    .insert(image.key, (data.clone(), length));
            }
            transaction.add_image(image.key, image.descriptor, data, None);
        }
        for (pipeline_id, epoch, display_list) in display_lists {
            transaction.set_display_list(epoch, (pipeline_id, display_list));
        }
        self.frame_delayer.put_canvases(canvases);
        self.screenshot_taker.put_requests(screenshots);

        renderer.enter(
            self.refresh_driver.clone(),
            self.webrender_document,
            self.generate_property_binding_key(),
        );
        // It only does something if the size is another one.
        let size = self.rendering_context.size2d().to_f32();
        renderer.set_rect(Rect::from(size).to_box2d());
        renderer.webview.notify_viewport_updated();
        let is_animating = self
            .animation_refresh_driver_observer
            .notify_animation_state_changed(&renderer);
        self.webview_renderers.insert(webview_id, renderer);
        if is_animating {
            self.refresh_driver
                .add_observer(self.animation_refresh_driver_observer.clone());
        }
        // For the text cursor.
        self.web_content_animator.schedule_timer_if_necessary();

        self.send_root_pipeline_display_list_in_transaction(&mut transaction);
        self.generate_frame(&mut transaction, RenderReasons::SCENE);
        self.send_transaction(transaction);
    }

    /// Makes memory that a page process has too the content of an image.
    pub(crate) fn share_image(
        &mut self,
        key: ImageKey,
        pixels: Arc<GenericSharedMemory>,
    ) -> ImageData {
        let id = self
            .external_image_id_manager
            .next_id(WebRenderImageHandlerType::Shared);
        if let Some(link) = self.webrender_api.link() {
            link.add_image(id, &pixels);
        }
        self.shared_images.insert(id, pixels);
        self.shared_image_ids.insert(key, id);
        ImageData::External(ExternalImageData {
            id,
            channel_index: 0,
            image_type: ExternalImageType::Buffer,
            normalized_uvs: false,
        })
    }
}
