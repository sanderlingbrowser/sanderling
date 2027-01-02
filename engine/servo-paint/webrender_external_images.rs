/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::rc::Rc;

use euclid::default::Size2D;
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
    upright: bool,
    /// How often, as a page may show the same canvas in more than one place.
    times: usize,
}

/// What OpenGL has of the pictures. Made for the first one.
pub type SharedImporter = Rc<RefCell<Option<Importer>>>;

/// Bridge between the webrender::ExternalImage callbacks and the pictures of WebGL.
pub struct WebGLExternalImages {
    make_importer: Box<dyn Fn() -> Importer>,
    fronts: WebGLFronts,
    importer: SharedImporter,
    /// What WebRender is reading.
    locked: FxHashMap<u64, Locked>,
}

impl WebGLExternalImages {
    pub fn new(
        make_importer: Box<dyn Fn() -> Importer>,
        fronts: WebGLFronts,
        importer: SharedImporter,
    ) -> Self {
        Self {
            make_importer,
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
        let front = self.fronts.read().get(&WebGLContextId(id)).cloned();
        let mut importer = self.importer.borrow_mut();
        let importer = importer.get_or_insert_with(&self.make_importer);
        // Texture 0 is black, as a canvas without transparency has to be until something is drawn.
        let has_alpha = front.as_ref().is_none_or(|front| front.alpha);
        let Some((front, (texture, size), upright)) = front.and_then(|front| {
            let picture = importer.lock(&front.pictures)?;
            let upright = importer.is_upright(&front.pictures);
            Some((front.pictures, picture, upright))
        }) else {
            let nothing = importer.nothing().filter(|_| has_alpha);
            let nothing = nothing.map_or(0, |texture| texture.0.get());
            return (
                ExternalImageSource::NativeTexture(nothing),
                Size2D::new(1, 1),
            );
        };
        let (texture, size) = (texture.0.get(), Size2D::from(size));
        self.locked.insert(
            id,
            Locked {
                front,
                texture,
                size,
                upright,
                times: 1,
            },
        );
        (ExternalImageSource::NativeTexture(texture), size)
    }

    fn is_upright(&self, id: u64) -> bool {
        self.locked.get(&id).is_some_and(|locked| locked.upright)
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
