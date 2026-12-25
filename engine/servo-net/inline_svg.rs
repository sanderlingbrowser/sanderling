/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: draws the inline `<svg>` elements of a page.
//!
//! Servo treats an inline `<svg>` as an image with a `data:` URL, which is fetched, decoded and
//! drawn on other threads. A drawing that changes 60 times a second was never ready in time, so
//! animations flickered or did not show at all. Here it is drawn at once, and a change only
//! replaces the pixels of the image, without another layout or display list.
//!
//! The first layout of a page is no exception. It comes before the script thread has written an
//! element down, so it gets an image that is still to be drawn. That happens right after the layout,
//! before anything shows. Otherwise text would show without the icons next to it, until the page's
//! scripts leave time for another layout.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use log::warn;
use net_traits::image_cache::{
    InlineSvgBox, InlineSvgImage, InlineSvgSource, InlineSvgUpdate, SvgFit,
};
use paint_api::{CrossProcessPaintApi, MAX_IMAGE_KEYS, SerializableImageData};
use parking_lot::Mutex;
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use resvg::tiny_skia::{IntSize, PixmapMut, Transform};
use resvg::usvg;
use rustc_hash::FxHashMap;
use servo_base::generic_channel::{GenericSharedMemory, use_ipc};
use servo_base::id::{PainterId, WebViewId};
use uuid::Uuid;
use webrender_api::units::{DeviceIntPoint, DeviceIntRect, DeviceIntSize};
use webrender_api::{ImageDescriptor, ImageDescriptorFlags, ImageFormat, ImageKey};

use crate::image_cache::SUPPRESS_ABORT_IN_PANIC_HOOK;

/// Boxes larger than this in one direction are not drawn in full.
const MAX_SIZE: i32 = 5000;

/// What is outside of the box is shown up to this far from it, in device pixels.
const MAX_OVERFLOW: i32 = 1000;

/// A drawing that goes beyond its box gets some more space than it needs, so that it does not
/// need another layout for each step of an animation.
const SPARE: i32 = 16;

/// WebRender counts the keys that it gives out from 1 up. These start where it never gets, which
/// saves asking for them. Other processes would start at the same number, so they have to ask, see
/// [`InlineSvgs::keys`].
static NEXT_KEY: AtomicU32 = AtomicU32::new(1 << 31);

pub(crate) struct InlineSvgs {
    svgs: Mutex<FxHashMap<Uuid, Arc<Mutex<InlineSvg>>>>,
    /// In a lock as it can be sent to other threads, but not shared.
    paint_api: Mutex<CrossProcessPaintApi>,
    /// Keys that a page process has asked for in advance. Each time it asks for twice as many: most
    /// pages need few, and with thousands of drawings the waiting would add up.
    keys: Mutex<SpareKeys>,
    webview_id: WebViewId,
    options: Arc<usvg::Options<'static>>,
}

#[derive(Default)]
struct SpareKeys {
    keys: Vec<ImageKey>,
    next_count: usize,
}

struct InlineSvg {
    /// `None` until the script thread has written the element down.
    source: Option<InlineSvgSource>,
    /// The parsed source, and the size of the box if it was needed for that.
    tree: Option<(Option<DeviceIntSize>, Option<Arc<usvg::Tree>>)>,
    drawn: Option<(InlineSvgBox, InlineSvgImage)>,
    /// Whether `drawn` shows the current source.
    is_current: bool,
    /// Whether WebRender does not have the image in `drawn` yet.
    is_promised: bool,
}

impl InlineSvgs {
    pub(crate) fn new(
        paint_api: CrossProcessPaintApi,
        webview_id: WebViewId,
        options: Arc<usvg::Options<'static>>,
    ) -> Self {
        Self {
            svgs: Default::default(),
            paint_api: Mutex::new(paint_api),
            keys: Default::default(),
            webview_id,
            options,
        }
    }

    pub(crate) fn options(&self) -> Arc<usvg::Options<'static>> {
        self.options.clone()
    }

    pub(crate) fn update(&self, sources: Vec<InlineSvgSource>) -> Vec<InlineSvgUpdate> {
        let update = |source| self.update_one(source);
        if sources.len() < 2 {
            sources.into_iter().map(update).collect()
        } else {
            sources.into_par_iter().map(update).collect()
        }
    }

    fn update_one(&self, source: InlineSvgSource) -> InlineSvgUpdate {
        let svg = {
            let mut svgs = self.svgs.lock();
            let Some(svg) = svgs.get(&source.id) else {
                svgs.insert(
                    source.id,
                    Arc::new(Mutex::new(InlineSvg {
                        source: Some(source),
                        tree: None,
                        drawn: None,
                        is_current: false,
                        is_promised: false,
                    })),
                );
                return InlineSvgUpdate::NeedsLayout;
            };
            svg.clone()
        };
        let mut svg = svg.lock();
        svg.source = Some(source);
        svg.tree = None;
        svg.is_current = false;
        let Some((svg_box, old)) = svg.drawn else {
            return InlineSvgUpdate::NeedsLayout;
        };
        match self.draw(&mut svg, svg_box) {
            Some(new) if new == old => InlineSvgUpdate::Redrawn,
            _ => InlineSvgUpdate::NeedsLayout,
        }
    }

    pub(crate) fn image(&self, id: &Uuid, svg_box: InlineSvgBox) -> Option<InlineSvgImage> {
        let svg = self
            .svgs
            .lock()
            .entry(*id)
            .or_insert_with(|| {
                Arc::new(Mutex::new(InlineSvg {
                    source: None,
                    tree: None,
                    drawn: None,
                    is_current: false,
                    is_promised: false,
                }))
            })
            .clone();
        let mut svg = svg.lock();
        if svg.source.is_none() {
            return self.promise(&mut svg, svg_box);
        }
        if svg.is_current &&
            let Some((drawn_box, image)) = svg.drawn &&
            drawn_box == svg_box
        {
            return Some(image);
        }
        self.draw(&mut svg, svg_box)
    }

    /// Gives out an image that [`Self::update`] draws. If that takes up more space than the box,
    /// there is another layout.
    fn promise(&self, svg: &mut InlineSvg, svg_box: InlineSvgBox) -> Option<InlineSvgImage> {
        let size = visible_size(svg_box);
        if size.is_empty() {
            return None;
        }
        let key = match svg.drawn {
            Some((_, image)) => image.key,
            None => self.new_key()?,
        };
        let area = DeviceIntRect::from_size(size);
        let image = InlineSvgImage { key, area };
        svg.drawn = Some((svg_box, image));
        svg.is_promised = true;
        Some(image)
    }

    fn new_key(&self) -> Option<ImageKey> {
        if use_ipc() {
            let mut spare = self.keys.lock();
            if spare.keys.is_empty() {
                let count = spare.next_count.clamp(4, MAX_IMAGE_KEYS);
                spare.next_count = count * 2;
                spare.keys = self
                    .paint_api
                    .lock()
                    .generate_image_keys_blocking(self.webview_id, count);
            }
            return spare.keys.pop();
        }
        let painter = PainterId::from(self.webview_id);
        Some(ImageKey::new(
            painter.into(),
            NEXT_KEY.fetch_add(1, Ordering::Relaxed),
        ))
    }

    pub(crate) fn remove(&self, id: &Uuid) {
        let svg = self.svgs.lock().remove(id);
        if let Some(svg) = svg {
            self.delete_image(&mut svg.lock());
        }
    }

    pub(crate) fn clear(&self) {
        let svgs = std::mem::take(&mut *self.svgs.lock());
        for svg in svgs.values() {
            self.delete_image(&mut svg.lock());
        }
    }

    fn delete_image(&self, svg: &mut InlineSvg) {
        let is_promised = std::mem::take(&mut svg.is_promised);
        if let Some((_, image)) = svg.drawn.take() &&
            !is_promised
        {
            self.paint_api.lock().delete_image(image.key);
        }
    }

    fn draw(&self, svg: &mut InlineSvg, svg_box: InlineSvgBox) -> Option<InlineSvgImage> {
        let old = svg.drawn;
        // As the drawing library fails on some documents that were made for that.
        SUPPRESS_ABORT_IN_PANIC_HOOK.set(true);
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let tree = svg.tree(svg_box, &self.options)?;
            render(&tree, svg.source.as_ref()?.fit, svg_box, old)
        }));
        SUPPRESS_ABORT_IN_PANIC_HOOK.set(false);
        let Ok(result) = result else {
            warn!("Could not draw an inline SVG");
            svg.tree = Some((Some(svg_box.size), None));
            self.delete_image(svg);
            return None;
        };
        let Some((area, pixels)) = result else {
            self.delete_image(svg);
            return None;
        };

        let descriptor = ImageDescriptor::new(
            area.width(),
            area.height(),
            ImageFormat::RGBA8,
            ImageDescriptorFlags::empty(),
        );
        let data = SerializableImageData::Raw(pixels);
        let is_promised = std::mem::take(&mut svg.is_promised);
        let key = match old {
            Some((_, image)) if !is_promised => {
                self.paint_api
                    .lock()
                    .update_image(image.key, descriptor, data, None);
                image.key
            },
            _ => {
                let key = match old {
                    Some((_, image)) => image.key,
                    None => self.new_key()?,
                };
                self.paint_api
                    .lock()
                    .add_image(key, descriptor, data, false);
                key
            },
        };
        let image = InlineSvgImage { key, area };
        svg.drawn = Some((svg_box, image));
        svg.is_current = true;
        Some(image)
    }
}

impl Drop for InlineSvgs {
    fn drop(&mut self) {
        self.clear();
    }
}

impl InlineSvg {
    fn tree(
        &mut self,
        svg_box: InlineSvgBox,
        options: &usvg::Options<'static>,
    ) -> Option<Arc<usvg::Tree>> {
        let source = self.source.as_ref()?;
        let needs_size = source.fit == SvgFit::NoViewBox;
        if let Some((size, tree)) = &self.tree &&
            (size.is_none() || *size == Some(svg_box.size))
        {
            return tree.clone();
        }
        let with_size = needs_size.then(|| {
            let (start, rest) = source.xml.split_at("<svg".len());
            let width = svg_box.size.width as f32 / svg_box.scale;
            let height = svg_box.size.height as f32 / svg_box.scale;
            format!("{start} width=\"{width}\" height=\"{height}\"{rest}")
        });
        let xml = with_size.as_deref().unwrap_or(&source.xml);
        let tree = usvg::Tree::from_str(xml, options)
            .inspect_err(|error| warn!("Could not read an inline SVG: {error}"))
            .ok()
            .map(Arc::new);
        self.tree = Some((needs_size.then_some(svg_box.size), tree.clone()));
        tree
    }
}

/// From the units of the drawing to device pixels.
fn transform(tree: &usvg::Tree, fit: SvgFit, svg_box: InlineSvgBox) -> Transform {
    let (width, height) = (svg_box.size.width as f32, svg_box.size.height as f32);
    let scale_x = width / tree.size().width();
    let scale_y = height / tree.size().height();
    match fit {
        SvgFit::NoViewBox => Transform::from_scale(svg_box.scale, svg_box.scale),
        SvgFit::Stretch => Transform::from_scale(scale_x, scale_y),
        SvgFit::Keep { x, y, covers } => {
            let scale = if covers {
                scale_x.max(scale_y)
            } else {
                scale_x.min(scale_y)
            };
            Transform::from_scale(scale, scale).post_translate(
                (width - tree.size().width() * scale) * x,
                (height - tree.size().height() * scale) * y,
            )
        },
    }
}

fn visible_size(svg_box: InlineSvgBox) -> DeviceIntSize {
    svg_box.size.min(DeviceIntSize::new(MAX_SIZE, MAX_SIZE))
}

fn render(
    tree: &usvg::Tree,
    fit: SvgFit,
    svg_box: InlineSvgBox,
    old: Option<(InlineSvgBox, InlineSvgImage)>,
) -> Option<(DeviceIntRect, GenericSharedMemory)> {
    let size = visible_size(svg_box);
    if size.is_empty() {
        return None;
    }
    let transform = transform(tree, fit, svg_box);
    let mut area = DeviceIntRect::from_size(size);
    if svg_box.overflows {
        let limits = area.inflate(MAX_OVERFLOW, MAX_OVERFLOW);
        let drawn = tree
            .root()
            .abs_layer_bounding_box()
            .and_then(|bounds| bounds.transform(transform));
        if let Some(drawn) = drawn {
            let drawn = DeviceIntRect::new(
                DeviceIntPoint::new(drawn.left().floor() as i32, drawn.top().floor() as i32),
                DeviceIntPoint::new(drawn.right().ceil() as i32, drawn.bottom().ceil() as i32),
            );
            let previous = old
                .filter(|(old_box, _)| *old_box == svg_box)
                .map(|(_, image)| image.area);
            if previous.is_some_and(|previous| previous.contains_box(&drawn)) {
                area = previous.unwrap();
            } else if !area.contains_box(&drawn) {
                let spare = drawn.inflate(SPARE, SPARE);
                area = area.union(&spare).union(&previous.unwrap_or(area));
                area = area.intersection_unchecked(&limits);
            }
        }
    }
    let size = IntSize::from_wh(area.width() as u32, area.height() as u32)?;
    let transform = transform.post_translate(-area.min.x as f32, -area.min.y as f32);
    let length = size.width() as usize * size.height() as usize * 4;
    let pixels = GenericSharedMemory::filled(length, |pixels| {
        let pixmap = PixmapMut::from_bytes(pixels, size.width(), size.height());
        resvg::render(tree, transform, &mut pixmap.expect("The length is right"));
    });
    Some((area, pixels))
}
