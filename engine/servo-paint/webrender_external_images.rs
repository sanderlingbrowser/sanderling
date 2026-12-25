/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::rc::Rc;

use euclid::default::Size2D;
use paint_api::rendering_context::RenderingContext;
use paint_api::{ExternalImageSource, WebRenderExternalImageApi};
use rustc_hash::FxHashMap;
use sanderling_picture::{Front, Importer};
use servo_canvas_traits::webgl::WebGLContextId;
use webgl::webgl_thread::WebGLFronts;

/// A picture that WebRender is reading. It stays even if its context goes.
struct Locked {
    front: Front,
    texture: u32,
    size: Size2D<i32>,
    /// How often, as a page may show the same canvas in more than one place.
    times: usize,
}

/// What OpenGL has of the pictures. Made for the first one.
pub type SharedImporter = Rc<RefCell<Option<Importer>>>;

/// Bridge between the webrender::ExternalImage callbacks and the pictures of WebGL.
pub struct WebGLExternalImages {
    rendering_context: Rc<dyn RenderingContext>,
    fronts: WebGLFronts,
    importer: SharedImporter,
    /// What WebRender is reading.
    locked: FxHashMap<u64, Locked>,
}

impl WebGLExternalImages {
    pub fn new(
        rendering_context: Rc<dyn RenderingContext>,
        fronts: WebGLFronts,
        importer: SharedImporter,
    ) -> Self {
        Self {
            rendering_context,
            fronts,
            importer,
            locked: FxHashMap::default(),
        }
    }
}

impl WebRenderExternalImageApi for WebGLExternalImages {
    fn lock(&mut self, id: u64) -> (ExternalImageSource<'_>, Size2D<i32>) {
        if let Some(locked) = self.locked.get_mut(&id) {
            locked.times += 1;
            return (
                ExternalImageSource::NativeTexture(locked.texture),
                locked.size,
            );
        }
        // Without a picture, WebRender draws texture 0, which is nothing.
        let nothing = (ExternalImageSource::NativeTexture(0), Size2D::zero());
        let Some(front) = self.fronts.read().get(&WebGLContextId(id)).cloned() else {
            return nothing;
        };
        let mut importer = self.importer.borrow_mut();
        let importer = importer.get_or_insert_with(|| {
            let context = &self.rendering_context;
            Importer::new(context.glow_gl_api(), &|name| {
                context.get_proc_address(name)
            })
        });
        let Some((texture, size)) = importer.lock(&front) else {
            return nothing;
        };
        let (texture, size) = (texture.0.get(), Size2D::from(size));
        self.locked.insert(
            id,
            Locked {
                front,
                texture,
                size,
                times: 1,
            },
        );
        (ExternalImageSource::NativeTexture(texture), size)
    }

    fn unlock(&mut self, id: u64) {
        let Entry::Occupied(mut locked) = self.locked.entry(id) else {
            return;
        };
        locked.get_mut().times -= 1;
        if locked.get().times == 0 {
            let Locked { front, .. } = locked.remove();
            if let Some(importer) = &mut *self.importer.borrow_mut() {
                importer.unlock(&front);
            }
        }
    }
}
