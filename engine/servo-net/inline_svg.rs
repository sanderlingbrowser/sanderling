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

use std::hash::{Hash, Hasher};
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use log::{debug, warn};
use net_traits::image_cache::{
    InlineSvgBox, InlineSvgImage, InlineSvgSource, InlineSvgUpdate, SvgFit,
};
use paint_api::{CrossProcessPaintApi, ImageUpdate, MAX_IMAGE_KEYS, SerializableImageData};
use parking_lot::Mutex;
use rayon::iter::{IntoParallelIterator, ParallelIterator};
use resvg::tiny_skia::{IntSize, PixmapMut, Transform};
use resvg::usvg;
use rustc_hash::{FxHashMap, FxHasher};
use servo_base::Epoch;
use servo_base::generic_channel::{GenericSharedMemory, use_ipc};
use servo_base::id::{PainterId, WebViewId};
use smallvec::SmallVec;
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

/// Drawings that take longer than this are made on another thread, while the page goes on. The
/// painter waits for them before it shows the next frame.
const LONG_TIME: Duration = Duration::from_micros(500);

/// As long as it is not known how long a drawing takes, those with more bytes count as such.
const LONG_XML: usize = 4096;

/// Sanderling: bounded cross-element caches for parsed `usvg::Tree`s and rendered pixmaps.
const MAX_CACHED_TREES: usize = 256;
const MAX_CACHED_PIXMAPS: usize = 512;
const MAX_SINGLE_CACHED_PIXMAP: usize = 256 * 1024;
const MAX_PIXMAP_CACHE_BYTES: usize = 8 * 1024 * 1024;
/// Sanderling: flush queued `DeleteImage` IPCs once this many accumulate so GPU memory stays
/// bounded when a page removes `<svg>` elements without updating any others.
const MAX_PENDING_DELETES: usize = 256;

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
    pictures: InlineSvgPictures,
    /// Sanderling: content-hashed cache of parsed `usvg::Tree`s shared across `<svg>` elements.
    tree_cache: Mutex<TreeCache>,
    /// Sanderling: content-hashed cache of rendered pixmaps shared across `<svg>` elements.
    pixmap_cache: Mutex<PixmapCache>,
    /// Sanderling: `DeleteImage` updates queued by [`Self::remove`] and flushed in batches.
    pending_deletes: Mutex<Vec<ImageUpdate>>,
}

fn hash_xml(xml: &str) -> u64 {
    let mut hasher = FxHasher::default();
    xml.hash(&mut hasher);
    hasher.finish()
}

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
enum SvgFitKey {
    NoViewBox,
    Stretch,
    Keep { x: u32, y: u32, covers: bool },
}

impl From<SvgFit> for SvgFitKey {
    fn from(fit: SvgFit) -> Self {
        match fit {
            SvgFit::NoViewBox => Self::NoViewBox,
            SvgFit::Stretch => Self::Stretch,
            SvgFit::Keep { x, y, covers } => Self::Keep {
                x: x.to_bits(),
                y: y.to_bits(),
                covers,
            },
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
struct InlineSvgBoxKey {
    width: i32,
    height: i32,
    scale_bits: u32,
    overflows: bool,
}

impl From<InlineSvgBox> for InlineSvgBoxKey {
    fn from(svg_box: InlineSvgBox) -> Self {
        Self {
            width: svg_box.size.width,
            height: svg_box.size.height,
            scale_bits: svg_box.scale.to_bits(),
            overflows: svg_box.overflows,
        }
    }
}

#[derive(Clone, Eq)]
struct TreeCacheKey {
    xml_hash: u64,
    xml: Arc<str>,
    injected_size: Option<(i32, i32, u32)>,
}

impl PartialEq for TreeCacheKey {
    fn eq(&self, other: &Self) -> bool {
        self.xml_hash == other.xml_hash
            && self.injected_size == other.injected_size
            && self.xml == other.xml
    }
}

impl Hash for TreeCacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.xml_hash.hash(state);
        self.injected_size.hash(state);
    }
}

#[derive(Clone, Eq)]
struct PixmapCacheKey {
    xml_hash: u64,
    xml: Arc<str>,
    fit: SvgFitKey,
    svg_box: InlineSvgBoxKey,
}

impl PartialEq for PixmapCacheKey {
    fn eq(&self, other: &Self) -> bool {
        self.xml_hash == other.xml_hash
            && self.fit == other.fit
            && self.svg_box == other.svg_box
            && self.xml == other.xml
    }
}

impl Hash for PixmapCacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.xml_hash.hash(state);
        self.fit.hash(state);
        self.svg_box.hash(state);
    }
}

#[derive(Default)]
struct TreeCache {
    entries: FxHashMap<TreeCacheKey, (Arc<usvg::Tree>, u64)>,
    access_counter: u64,
}

impl TreeCache {
    fn next_stamp(&mut self) -> u64 {
        self.access_counter = self.access_counter.wrapping_add(1);
        self.access_counter
    }

    fn get(&mut self, key: &TreeCacheKey) -> Option<Arc<usvg::Tree>> {
        let stamp = self.next_stamp();
        let (tree, last_used) = self.entries.get_mut(key)?;
        *last_used = stamp;
        Some(tree.clone())
    }

    fn insert(&mut self, key: TreeCacheKey, tree: Arc<usvg::Tree>) {
        let stamp = self.next_stamp();
        if let Some(entry) = self.entries.get_mut(&key) {
            *entry = (tree, stamp);
            return;
        }
        while self.entries.len() >= MAX_CACHED_TREES {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, last_used))| *last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.entries.insert(key, (tree, stamp));
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

#[derive(Default)]
struct PixmapCache {
    entries: FxHashMap<PixmapCacheKey, (DeviceIntRect, GenericSharedMemory, u64)>,
    total_bytes: usize,
    access_counter: u64,
}

impl PixmapCache {
    fn next_stamp(&mut self) -> u64 {
        self.access_counter = self.access_counter.wrapping_add(1);
        self.access_counter
    }

    fn get(&mut self, key: &PixmapCacheKey) -> Option<(DeviceIntRect, GenericSharedMemory)> {
        let stamp = self.next_stamp();
        let (area, pixels, last_used) = self.entries.get_mut(key)?;
        *last_used = stamp;
        Some((*area, pixels.clone()))
    }

    fn insert(&mut self, key: PixmapCacheKey, area: DeviceIntRect, pixels: GenericSharedMemory) {
        let bytes = pixels.len();
        if bytes > MAX_SINGLE_CACHED_PIXMAP {
            return;
        }
        let stamp = self.next_stamp();
        if let Some((_, old_pixels, _)) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old_pixels.len());
        }
        while self.entries.len() >= MAX_CACHED_PIXMAPS
            || self.total_bytes.saturating_add(bytes) > MAX_PIXMAP_CACHE_BYTES
        {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, _, last_used))| *last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some((_, evicted_pixels, _)) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted_pixels.len());
            }
        }
        self.total_bytes += bytes;
        self.entries.insert(key, (area, pixels, stamp));
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }
}

/// The addresses of pictures in [`InlineSvgPictures`] start with this.
const PICTURE_SCHEME: &str = "sanderling-picture:";

/// The files that `<image>` elements in inline `<svg>`s have fetched, by the addresses that stand
/// for them. The elements own them. They can come from other sites, so only inline drawings may use
/// them, whose pixels no script can read. SVG files must not: a script can draw those to a canvas.
#[derive(Clone, Default)]
pub(crate) struct InlineSvgPictures(Arc<Mutex<FxHashMap<String, Weak<Vec<u8>>>>>);

impl InlineSvgPictures {
    fn add(&self, picture: &Arc<Vec<u8>>) -> String {
        // Nobody can guess it, so only the elements that fetched a picture can show it.
        let address = format!("{PICTURE_SCHEME}{}", Uuid::new_v4());
        debug!("A picture for inline drawings is {address}");
        let mut pictures = self.0.lock();
        pictures.retain(|_, picture| picture.strong_count() > 0);
        pictures.insert(address.clone(), Arc::downgrade(picture));
        address
    }

    pub(crate) fn resolve(
        &self,
        address: &str,
        options: &usvg::Options,
    ) -> Option<usvg::ImageKind> {
        let picture = self.0.lock().get(address)?.upgrade()?;
        read_picture(picture, options)
    }
}

/// Finds out by the contents what kind of picture this is, as servers often get it wrong.
fn read_picture(picture: Arc<Vec<u8>>, options: &usvg::Options) -> Option<usvg::ImageKind> {
    (options.image_href_resolver.resolve_data)("text/plain", picture, options)
}

#[derive(Default)]
struct SpareKeys {
    keys: Vec<ImageKey>,
    next_count: usize,
}

struct StoredSource {
    xml: Arc<str>,
    xml_hash: u64,
    fit: SvgFit,
    /// Whether another element with the same source looks the same, now and later.
    is_shareable: bool,
}

impl From<InlineSvgSource> for StoredSource {
    fn from(source: InlineSvgSource) -> Self {
        // The same text looks different once its font has arrived.
        let is_shareable =
            !source.xml.contains(PICTURE_SCHEME) && !source.xml.contains("<text");
        let xml_hash = hash_xml(&source.xml);
        let xml: Arc<str> = Arc::from(source.xml);
        Self {
            xml,
            xml_hash,
            fit: source.fit,
            is_shareable,
        }
    }
}

struct InlineSvg {
    /// `None` until the script thread has written the element down.
    source: Option<StoredSource>,
    /// The parsed source, and the box size/scale if it was needed for that.
    tree: Option<(Option<(i32, i32, u32)>, Option<Arc<usvg::Tree>>)>,
    drawn: Option<(InlineSvgBox, InlineSvgImage)>,
    /// Whether `drawn` shows the current source.
    is_current: bool,
    /// Whether WebRender does not have the image in `drawn` yet.
    is_promised: bool,
    /// Set while another thread is about to draw this. The painter waits for the image in `drawn`
    /// with this epoch, so the next update of it has to say so, whoever sends it.
    awaited: Option<Epoch>,
    /// How long it took to draw this the last time.
    time: Option<Duration>,
}

impl InlineSvg {
    fn takes_long(&self) -> bool {
        match (self.time, &self.source) {
            (Some(time), _) => time > LONG_TIME,
            (None, Some(source)) => source.xml.len() > LONG_XML,
            (None, None) => false,
        }
    }

    /// Makes sure that the painter has an image that it can wait for.
    fn start_drawing(&mut self, epoch: Epoch, image: InlineSvgImage) -> Option<ImageUpdate> {
        self.awaited = Some(epoch);
        std::mem::take(&mut self.is_promised).then(|| {
            let pixels = GenericSharedMemory::filled(4, |_| {});
            ImageUpdate::AddImage(
                image.key,
                empty_image(),
                SerializableImageData::Raw(pixels),
                false,
            )
        })
    }
}

/// A drawing that another thread makes, see [`InlineSvgs::finish_drawing`].
struct LaterDrawing {
    svg: Arc<Mutex<InlineSvg>>,
    svg_box: InlineSvgBox,
    old: InlineSvgImage,
}

/// One transparent pixel.
fn empty_image() -> ImageDescriptor {
    ImageDescriptor::new(1, 1, ImageFormat::RGBA8, ImageDescriptorFlags::empty())
}

impl InlineSvgs {
    pub(crate) fn new(
        paint_api: CrossProcessPaintApi,
        webview_id: WebViewId,
        options: Arc<usvg::Options<'static>>,
        pictures: InlineSvgPictures,
    ) -> Self {
        Self {
            svgs: Default::default(),
            paint_api: Mutex::new(paint_api),
            keys: Default::default(),
            webview_id,
            options,
            pictures,
            tree_cache: Default::default(),
            pixmap_cache: Default::default(),
            pending_deletes: Default::default(),
        }
    }

    pub(crate) fn add_picture(&self, picture: &Arc<Vec<u8>>) -> Option<String> {
        SUPPRESS_ABORT_IN_PANIC_HOOK.set(true);
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            read_picture(picture.clone(), &self.options).is_some()
        }));
        SUPPRESS_ABORT_IN_PANIC_HOOK.set(false);
        result.unwrap_or(false).then(|| self.pictures.add(picture))
    }

    pub(crate) fn options(&self) -> Arc<usvg::Options<'static>> {
        self.options.clone()
    }

    pub(crate) fn update(
        this: &Arc<Self>,
        sources: Vec<InlineSvgSource>,
        epoch: Option<Epoch>,
    ) -> Vec<InlineSvgUpdate> {
        // Sanderling: drain deletions queued before this update so they precede any new image
        // additions in the batched IPC transaction.
        let mut image_updates = this.take_pending_deletes();
        let update = |source| Self::update_one(this, source, epoch);
        let results: Vec<_> = if sources.len() < 2 {
            sources.into_iter().map(update).collect()
        } else {
            sources.into_par_iter().map(update).collect()
        };
        // Sanderling: batch pending deletions and all image updates from this SVG batch into a
        // single IPC transaction.
        let mut updates = Vec::with_capacity(results.len());
        let new_image_updates = results
            .iter()
            .filter(|(_, image_update, _)| image_update.is_some())
            .count();
        image_updates.reserve(new_image_updates);
        let mut later_drawings = Vec::new();
        for (status, image_update, later_drawing) in results {
            updates.push(status);
            later_drawings.extend(later_drawing);
            if let Some(image_update) = image_update {
                image_updates.push(image_update);
            }
        }
        // A message can carry 64 file descriptors at most on Unix, and each larger picture has one.
        while !image_updates.is_empty() {
            let count = image_updates.len().min(32);
            let part = image_updates.drain(..count).collect();
            this.paint_api
                .lock()
                .update_images(this.webview_id.into(), part);
        }
        // Not before the painter has heard of their images: it ignores drawings for images that it
        // does not know, and would then show the empty ones for good.
        for LaterDrawing { svg, svg_box, old } in later_drawings {
            let this = this.clone();
            rayon::spawn(move || this.finish_drawing(&mut svg.lock(), svg_box, old));
        }
        updates
    }

    fn update_one(
        this: &Arc<Self>,
        source: InlineSvgSource,
        epoch: Option<Epoch>,
    ) -> (InlineSvgUpdate, Option<ImageUpdate>, Option<LaterDrawing>) {
        let id = source.id;
        let stored = StoredSource::from(source);
        let svg = {
            let mut svgs = this.svgs.lock();
            let Some(svg) = svgs.get(&id) else {
                svgs.insert(
                    id,
                    Arc::new(Mutex::new(InlineSvg {
                        source: Some(stored),
                        tree: None,
                        drawn: None,
                        is_current: false,
                        is_promised: false,
                        awaited: None,
                        time: None,
                    })),
                );
                return (InlineSvgUpdate::NeedsLayout, None, None);
            };
            svg.clone()
        };
        let shared_svg = svg;
        let mut svg = shared_svg.lock();
        svg.source = Some(stored);
        svg.tree = None;
        svg.is_current = false;
        let Some((svg_box, old)) = svg.drawn else {
            return (InlineSvgUpdate::NeedsLayout, None, None);
        };
        if let Some(epoch) = epoch &&
            svg.takes_long() &&
            !svg_box.overflows
        {
            let add_image = svg.start_drawing(epoch, old);
            drop(svg);
            let later_drawing = LaterDrawing {
                svg: shared_svg,
                svg_box,
                old,
            };
            return (
                InlineSvgUpdate::Drawing(old.key),
                add_image,
                Some(later_drawing),
            );
        }
        let (drawn, image_update) = this.draw(&mut svg, svg_box);
        let status = match drawn {
            Some(new) if new == old => InlineSvgUpdate::Redrawn,
            _ => InlineSvgUpdate::NeedsLayout,
        };
        (status, image_update, None)
    }

    /// See [`ImageCache::can_draw_inline_svg_later`](net_traits::image_cache::ImageCache).
    pub(crate) fn can_draw_later(&self, id: &Uuid) -> bool {
        let Some(svg) = self.svgs.lock().get(id).cloned() else {
            return false;
        };
        let svg = svg.lock();
        svg.is_promised && svg.drawn.is_some_and(|(svg_box, _)| !svg_box.overflows)
    }

    /// Draws what [`Self::update_one`] has left for later, unless somebody needed it before that.
    fn finish_drawing(&self, svg: &mut InlineSvg, svg_box: InlineSvgBox, old: InlineSvgImage) {
        let Some(epoch) = svg.awaited else {
            return;
        };
        // The page may have got another image since, which is for another box. It does not go on
        // with a new frame before this is done, so that is rare.
        let svg_box = svg.drawn.map_or(svg_box, |(svg_box, _)| svg_box);
        let (drawn, mut image_update) = self.draw(svg, svg_box);
        if drawn.is_none() {
            // The page shows this image already, and expects one of this size.
            svg.drawn = Some((svg_box, old));
            svg.is_current = true;
            image_update = Some(ImageUpdate::UpdateImage(
                old.key,
                empty_image(),
                SerializableImageData::Raw(GenericSharedMemory::filled(4, |_| {})),
                Some(epoch),
            ));
        }
        svg.awaited = None;
        // Still with the lock, so that a newer drawing cannot be sent before this one.
        if let Some(image_update) = image_update {
            self.paint_api
                .lock()
                .update_images(self.webview_id.into(), [image_update].into());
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
                    awaited: None,
                    time: None,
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
        let (image, image_update) = self.draw(&mut svg, svg_box);
        drop(svg);
        if let Some(image_update) = image_update {
            // Sanderling: queue deletions for batching; piggyback pending deletions onto any
            // immediate add/update IPC so GPU memory is reclaimed without extra messages.
            match image_update {
                ImageUpdate::DeleteImage(_) => self.enqueue_delete(image_update),
                _ => {
                    let mut updates = self.take_pending_deletes();
                    updates.push(image_update);
                    self.paint_api
                        .lock()
                        .update_images(self.webview_id.into(), updates);
                },
            }
        }
        image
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

    fn enqueue_delete(&self, update: ImageUpdate) {
        let flush = {
            let mut pending = self.pending_deletes.lock();
            pending.push(update);
            (pending.len() >= MAX_PENDING_DELETES).then(|| std::mem::take(&mut *pending))
        };
        if let Some(updates) = flush {
            self.paint_api
                .lock()
                .update_images(self.webview_id.into(), SmallVec::from_vec(updates));
        }
    }

    fn take_pending_deletes(&self) -> SmallVec<[ImageUpdate; 1]> {
        let mut pending = self.pending_deletes.lock();
        if pending.is_empty() {
            SmallVec::new()
        } else {
            SmallVec::from_vec(std::mem::take(&mut *pending))
        }
    }

    pub(crate) fn remove(&self, id: &Uuid) {
        let svg = self.svgs.lock().remove(id);
        let Some(svg) = svg else {
            return;
        };
        let mut svg = svg.lock();
        let was_awaited = svg.awaited.is_some();
        let delete_update = take_delete_image(&mut svg);
        drop(svg);
        if let Some(update) = delete_update {
            if was_awaited {
                // The painter does not show anything before it hears of this.
                let mut updates = self.take_pending_deletes();
                updates.push(update);
                self.paint_api
                    .lock()
                    .update_images(self.webview_id.into(), updates);
                return;
            }
            // Sanderling: queue `DeleteImage` for batched flush instead of sending one IPC per
            // removed `<svg>` element.
            self.enqueue_delete(update);
        }
    }

    pub(crate) fn clear(&self) {
        let svgs = std::mem::take(&mut *self.svgs.lock());
        self.tree_cache.lock().clear();
        self.pixmap_cache.lock().clear();
        // Sanderling: batch queued and remaining image deletions into one IPC transaction.
        let mut updates = self.take_pending_deletes();
        for svg in svgs.values() {
            if let Some(update) = take_delete_image(&mut svg.lock()) {
                updates.push(update);
            }
        }
        if !updates.is_empty() {
            self.paint_api
                .lock()
                .update_images(self.webview_id.into(), updates);
        }
    }

    fn draw(
        &self,
        svg: &mut InlineSvg,
        svg_box: InlineSvgBox,
    ) -> (Option<InlineSvgImage>, Option<ImageUpdate>) {
        let old = svg.drawn;
        let was_promised = svg.is_promised;
        let size = visible_size(svg_box);
        if size.is_empty() {
            return (None, take_delete_image(svg));
        }

        let Some(source) = svg.source.as_ref() else {
            return (None, take_delete_image(svg));
        };
        let fit = source.fit;
        let pixmap_key = (source.is_shareable).then(|| PixmapCacheKey {
            xml_hash: source.xml_hash,
            xml: source.xml.clone(),
            fit: fit.into(),
            svg_box: svg_box.into(),
        });

        // Sanderling: check rendered pixmap cache before parsing XML or rendering.
        if let Some(key) = &pixmap_key
            && let Some((cached_area, cached_pixels)) = self.pixmap_cache.lock().get(key)
        {
            let base_area = DeviceIntRect::from_size(size);
            let sticky_mismatch = svg_box.overflows
                && old.is_some_and(|(old_box, old_img)| {
                    old_box == svg_box
                        && old_img.area != cached_area
                        && old_img.area != base_area
                });
            if !sticky_mismatch {
                return self.commit_drawn(svg, svg_box, old, cached_area, cached_pixels);
            }
        }

        // As the drawing library fails on some documents that were made for that.
        SUPPRESS_ABORT_IN_PANIC_HOOK.set(true);
        let start = Instant::now();
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let tree = self.resolve_tree(svg, svg_box)?;
            render(&tree, fit, svg_box, old)
        }));
        svg.time = Some(start.elapsed());
        SUPPRESS_ABORT_IN_PANIC_HOOK.set(false);
        let Ok(result) = result else {
            warn!("Could not draw an inline SVG");
            let box_size = (
                svg_box.size.width,
                svg_box.size.height,
                svg_box.scale.to_bits(),
            );
            svg.tree = Some((Some(box_size), None));
            return (None, take_delete_image(svg));
        };
        let Some((area, pixels)) = result else {
            return (None, take_delete_image(svg));
        };

        // Sanderling: cache rendered pixels when not affected by sticky overflow bounds.
        if let Some(key) = pixmap_key
            && (old.is_none() || was_promised || !svg_box.overflows)
            && pixels.len() <= MAX_SINGLE_CACHED_PIXMAP
        {
            self.pixmap_cache.lock().insert(key, area, pixels.clone());
        }

        self.commit_drawn(svg, svg_box, old, area, pixels)
    }

    fn commit_drawn(
        &self,
        svg: &mut InlineSvg,
        svg_box: InlineSvgBox,
        old: Option<(InlineSvgBox, InlineSvgImage)>,
        area: DeviceIntRect,
        pixels: GenericSharedMemory,
    ) -> (Option<InlineSvgImage>, Option<ImageUpdate>) {
        let descriptor = ImageDescriptor::new(
            area.width(),
            area.height(),
            ImageFormat::RGBA8,
            ImageDescriptorFlags::empty(),
        );
        let data = SerializableImageData::Raw(pixels);
        let is_promised = std::mem::take(&mut svg.is_promised);
        let (key, image_update) = match old {
            Some((_, image)) if !is_promised => (
                image.key,
                ImageUpdate::UpdateImage(image.key, descriptor, data, svg.awaited.take()),
            ),
            _ => {
                let key = match old {
                    Some((_, image)) => image.key,
                    None => match self.new_key() {
                        Some(key) => key,
                        None => return (None, None),
                    },
                };
                (key, ImageUpdate::AddImage(key, descriptor, data, false))
            },
        };
        let image = InlineSvgImage { key, area };
        svg.drawn = Some((svg_box, image));
        svg.is_current = true;
        (Some(image), Some(image_update))
    }

    fn resolve_tree(
        &self,
        svg: &mut InlineSvg,
        svg_box: InlineSvgBox,
    ) -> Option<Arc<usvg::Tree>> {
        let source = svg.source.as_ref()?;
        let box_size = (
            svg_box.size.width,
            svg_box.size.height,
            svg_box.scale.to_bits(),
        );
        if let Some((size, tree)) = &svg.tree
            && (size.is_none() || *size == Some(box_size))
        {
            return tree.clone();
        }
        let needs_size = source.fit == SvgFit::NoViewBox;
        let injected_size = needs_size.then_some(box_size);
        let tree_key = (source.is_shareable).then(|| TreeCacheKey {
            xml_hash: source.xml_hash,
            xml: source.xml.clone(),
            injected_size,
        });
        if let Some(key) = &tree_key
            && let Some(tree) = self.tree_cache.lock().get(key)
        {
            svg.tree = Some((injected_size, Some(tree.clone())));
            return Some(tree);
        }
        let with_size = needs_size.then(|| {
            let (start, rest) = source.xml.split_at("<svg".len());
            let width = svg_box.size.width as f32 / svg_box.scale;
            let height = svg_box.size.height as f32 / svg_box.scale;
            format!("{start} width=\"{width}\" height=\"{height}\"{rest}")
        });
        let xml_str = with_size.as_deref().unwrap_or(&source.xml);
        let tree = usvg::Tree::from_str(xml_str, &self.options)
            .inspect_err(|error| warn!("Could not read an inline SVG: {error}"))
            .ok()
            .map(Arc::new);
        svg.tree = Some((injected_size, tree.clone()));
        if let (Some(key), Some(tree)) = (tree_key, &tree) {
            self.tree_cache.lock().insert(key, tree.clone());
        }
        tree
    }
}

fn take_delete_image(svg: &mut InlineSvg) -> Option<ImageUpdate> {
    svg.awaited = None;
    let is_promised = std::mem::take(&mut svg.is_promised);
    svg.drawn
        .take()
        .filter(|_| !is_promised)
        .map(|(_, image)| ImageUpdate::DeleteImage(image.key))
}

impl Drop for InlineSvgs {
    fn drop(&mut self) {
        self.clear();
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
