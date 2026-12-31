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

use std::cell::RefCell;
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Weak};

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
use servo_base::generic_channel::{GenericSharedMemory, GenericSharedMemoryPool, use_ipc};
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

/// Sanderling: bounded cross-element caches for parsed `usvg::Tree`s and rendered pixmaps.
/// Raise single-pixmap limit to 2 MiB so chart SVGs (e.g. 800x500) can hit `PixmapCache`.
const MAX_CACHED_TREES: usize = 256;
const MAX_CACHED_PIXMAPS: usize = 512;
const MAX_SINGLE_CACHED_PIXMAP: usize = 2 * 1024 * 1024;
const MAX_PIXMAP_CACHE_BYTES: usize = 16 * 1024 * 1024;
/// Sanderling: upper capacity cap for retaining the thread-local buffer used to inject
/// `width`/`height` into viewBox-less SVGs.
const MAX_POOLED_INJECTED_XML_CAP: usize = 512 * 1024;

thread_local! {
    /// Sanderling: reusable scratch buffer for injecting root `width`/`height` into
    /// `SvgFit::NoViewBox` SVGs without geometric `format!` reallocations.
    static INJECTED_XML_BUF: RefCell<Option<String>> = const { RefCell::new(None) };
}
/// Sanderling: flush queued `DeleteImage` IPCs once this many accumulate so GPU memory stays
/// bounded when a page removes `<svg>` elements without updating any others.
const MAX_PENDING_DELETES: usize = 256;
/// Sanderling: pool shared-memory upload buffers for inline SVGs at or above this byte size so
/// large chart SVGs reuse mapped OS memory across frames and remounts without small icon SVGs
/// evicting large buffers or serializing parallel `resvg::render` calls.
const MIN_POOLED_SVG_BYTES: usize = 16 * 1024;
const MAX_POOLED_SVG_SIZES: usize = 8;
const MAX_POOLS_PER_SIZE: usize = 2;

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
    /// Sanderling: per-byte-length upload buffer pools checked out unlocked during `resvg::render`.
    upload_pools: Mutex<FxHashMap<usize, Vec<GenericSharedMemoryPool>>>,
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
    xml: Arc<String>,
    injected_size: Option<(i32, i32, u32)>,
}

impl PartialEq for TreeCacheKey {
    fn eq(&self, other: &Self) -> bool {
        self.xml_hash == other.xml_hash
            && self.injected_size == other.injected_size
            && (Arc::ptr_eq(&self.xml, &other.xml) || *self.xml == *other.xml)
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
    xml: Arc<String>,
    fit: SvgFitKey,
    svg_box: InlineSvgBoxKey,
}

impl PartialEq for PixmapCacheKey {
    fn eq(&self, other: &Self) -> bool {
        self.xml_hash == other.xml_hash
            && self.fit == other.fit
            && self.svg_box == other.svg_box
            && (Arc::ptr_eq(&self.xml, &other.xml) || *self.xml == *other.xml)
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
pub(crate) struct InlineSvgPictures {
    map: Arc<Mutex<FxHashMap<String, Weak<Vec<u8>>>>>,
    /// Sanderling: fast-path flag so SVGs on pages without fetched `<image>` pictures skip
    /// scanning the entire serialized XML for `PICTURE_SCHEME`.
    has_any: Arc<AtomicBool>,
}

impl InlineSvgPictures {
    fn add(&self, picture: &Arc<Vec<u8>>) -> String {
        // Nobody can guess it, so only the elements that fetched a picture can show it.
        let address = format!("{PICTURE_SCHEME}{}", Uuid::new_v4());
        debug!("A picture for inline drawings is {address}");
        let mut pictures = self.map.lock();
        pictures.retain(|_, picture| picture.strong_count() > 0);
        pictures.insert(address.clone(), Arc::downgrade(picture));
        self.has_any.store(true, Ordering::Relaxed);
        address
    }

    #[inline]
    fn has_any(&self) -> bool {
        self.has_any.load(Ordering::Relaxed)
    }

    pub(crate) fn resolve(
        &self,
        address: &str,
        options: &usvg::Options,
    ) -> Option<usvg::ImageKind> {
        let picture = self.map.lock().get(address)?.upgrade()?;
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
    // Sanderling: `Arc<String>` moves the existing XML buffer in O(1) without allocating and
    // copying 100-250 KB on every frame as `Arc<str>::from(String)` did.
    xml: Arc<String>,
    xml_hash: u64,
    fit: SvgFit,
    has_pictures: bool,
}

impl StoredSource {
    fn from_source(source: InlineSvgSource, may_have_pictures: bool) -> Self {
        let has_pictures = may_have_pictures && source.xml.contains(PICTURE_SCHEME);
        let xml_hash = hash_xml(&source.xml);
        let xml = Arc::new(source.xml);
        Self {
            xml,
            xml_hash,
            fit: source.fit,
            has_pictures,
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
            upload_pools: Default::default(),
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

    pub(crate) fn update(&self, sources: Vec<InlineSvgSource>) -> Vec<InlineSvgUpdate> {
        // Drain queued deletions before sending new images.
        let mut image_updates = self.take_pending_deletes();
        let update = |source| self.update_one(source);
        let results: Vec<(InlineSvgUpdate, Option<ImageUpdate>)> = if sources.len() < 2 {
            sources.into_iter().map(update).collect()
        } else {
            sources.into_par_iter().map(update).collect()
        };
        let mut updates = Vec::with_capacity(results.len());
        let new_image_updates = results
            .iter()
            .filter(|(_, image_update)| image_update.is_some())
            .count();
        image_updates.reserve(new_image_updates);
        for (status, image_update) in results {
            updates.push(status);
            if let Some(image_update) = image_update {
                image_updates.push(image_update);
            }
        }
        self.send_image_updates(image_updates);
        updates
    }

    fn send_image_updates(&self, updates: SmallVec<[ImageUpdate; 1]>) {
        if updates.is_empty() {
            return;
        }
        // Each SVG add or replacement carries at most one shared memory descriptor.
        // Unix ipc-channel allows 64 per message and may add a channel for fragments.
        const MAX_UPLOADS: usize = 63;
        let paint = self.paint_api.lock();
        let painter = self.webview_id.into();
        if updates.len() <= MAX_UPLOADS || !use_ipc() {
            paint.update_images(painter, updates);
            return;
        }

        let mut batch = SmallVec::new();
        let mut uploads = 0;
        for update in updates {
            if matches!(update, ImageUpdate::AddImage(..) | ImageUpdate::UpdateImage(..)) {
                if uploads == MAX_UPLOADS {
                    paint.update_images(painter, std::mem::take(&mut batch));
                    uploads = 0;
                }
                uploads += 1;
            }
            batch.push(update);
        }
        paint.update_images(painter, batch);
    }

    fn update_one(&self, source: InlineSvgSource) -> (InlineSvgUpdate, Option<ImageUpdate>) {
        let id = source.id;
        let stored = StoredSource::from_source(source, self.pictures.has_any());
        let svg = {
            let mut svgs = self.svgs.lock();
            let Some(svg) = svgs.get(&id) else {
                svgs.insert(
                    id,
                    Arc::new(Mutex::new(InlineSvg {
                        source: Some(stored),
                        tree: None,
                        drawn: None,
                        is_current: false,
                        is_promised: false,
                    })),
                );
                return (InlineSvgUpdate::NeedsLayout, None);
            };
            svg.clone()
        };
        let mut svg = svg.lock();
        // Sanderling: skip re-parsing and re-rendering when the element is already drawn with
        // identical XML and fit.
        if svg.is_current &&
            svg.source.as_ref().is_some_and(|prev| {
                prev.xml_hash == stored.xml_hash &&
                    prev.fit == stored.fit &&
                    *prev.xml == *stored.xml
            })
        {
            return (InlineSvgUpdate::Redrawn, None);
        }
        svg.source = Some(stored);
        svg.tree = None;
        svg.is_current = false;
        let Some((svg_box, old)) = svg.drawn else {
            return (InlineSvgUpdate::NeedsLayout, None);
        };
        let (drawn, image_update) = self.draw(&mut svg, svg_box);
        let status = match drawn {
            Some(new) if new == old => InlineSvgUpdate::Redrawn,
            _ => InlineSvgUpdate::NeedsLayout,
        };
        (status, image_update)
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
                    self.send_image_updates(updates);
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
        let delete_update = svg.and_then(|svg| take_delete_image(&mut svg.lock()));
        if let Some(update) = delete_update {
            // Sanderling: queue `DeleteImage` for batched flush instead of sending one IPC per
            // removed `<svg>` element.
            self.enqueue_delete(update);
        }
    }

    pub(crate) fn clear(&self) {
        let svgs = std::mem::take(&mut *self.svgs.lock());
        self.tree_cache.lock().clear();
        self.pixmap_cache.lock().clear();
        self.upload_pools.lock().clear();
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
        let base_bytes = (size.width as usize)
            .saturating_mul(size.height as usize)
            .saturating_mul(4);
        // Sanderling: skip pixmap cache lookup when the base area already exceeds the cacheable
        // pixmap limit (e.g. 2000x1000 charts), avoiding an unnecessary lock and key clone.
        let pixmap_key = (!source.has_pictures && base_bytes <= MAX_SINGLE_CACHED_PIXMAP).then(|| {
            PixmapCacheKey {
                xml_hash: source.xml_hash,
                xml: source.xml.clone(),
                fit: fit.into(),
                svg_box: svg_box.into(),
            }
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
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let tree = self.resolve_tree(svg, svg_box)?;
            self.render(&tree, fit, svg_box, old)
        }));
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
                ImageUpdate::UpdateImage(image.key, descriptor, data, None),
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
        let tree_key = (!source.has_pictures).then(|| TreeCacheKey {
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
        let tree = if needs_size {
            // Sanderling: inject root `width`/`height` using a pre-sized thread-local buffer to
            // avoid `format!`'s repeated geometric reallocations on large chart SVGs.
            let mut buf = INJECTED_XML_BUF
                .with(|cell| cell.borrow_mut().take())
                .unwrap_or_default();
            buf.clear();
            buf.reserve(source.xml.len() + 64);
            let (start, rest) = source.xml.split_at("<svg".len());
            let width = svg_box.size.width as f32 / svg_box.scale;
            let height = svg_box.size.height as f32 / svg_box.scale;
            buf.push_str(start);
            _ = write!(buf, " width=\"{width}\" height=\"{height}\"");
            buf.push_str(rest);
            let tree = usvg::Tree::from_str(&buf, &self.options)
                .inspect_err(|error| warn!("Could not read an inline SVG: {error}"))
                .ok()
                .map(Arc::new);
            if buf.capacity() <= MAX_POOLED_INJECTED_XML_CAP {
                buf.clear();
                let _ = INJECTED_XML_BUF.try_with(|cell| {
                    if let Ok(mut slot) = cell.try_borrow_mut() {
                        *slot = Some(buf);
                    }
                });
            }
            tree
        } else {
            usvg::Tree::from_str(&source.xml, &self.options)
                .inspect_err(|error| warn!("Could not read an inline SVG: {error}"))
                .ok()
                .map(Arc::new)
        };
        svg.tree = Some((injected_size, tree.clone()));
        if let (Some(key), Some(tree)) = (tree_key, &tree) {
            self.tree_cache.lock().insert(key, tree.clone());
        }
        tree
    }

    fn render(
        &self,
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
        let pixels = if length >= MIN_POOLED_SVG_BYTES {
            // Sanderling: check out a per-size pool so parallel `resvg::render` calls run
            // unlocked. Fresh pools always allocate zero-initialized shared memory, so only
            // reused pools need `pixels.fill(0)`.
            let (mut pool, needs_zero) = {
                let mut pools = self.upload_pools.lock();
                match pools.get_mut(&length).and_then(Vec::pop) {
                    Some(pool) => (pool, true),
                    None => (GenericSharedMemoryPool::default(), false),
                }
            };
            let pixels = match pool.filled::<std::convert::Infallible>(length, |pixels| {
                if needs_zero {
                    pixels.fill(0);
                }
                let pixmap = PixmapMut::from_bytes(pixels, size.width(), size.height());
                resvg::render(tree, transform, &mut pixmap.expect("The length is right"));
                Ok(())
            }) {
                Ok(pixels) => pixels,
                Err(never) => match never {},
            };
            let mut pools = self.upload_pools.lock();
            if !pools.contains_key(&length) && pools.len() >= MAX_POOLED_SVG_SIZES {
                pools.clear();
            }
            let list = pools.entry(length).or_default();
            if list.len() < MAX_POOLS_PER_SIZE {
                list.push(pool);
            }
            pixels
        } else {
            GenericSharedMemory::filled(length, |pixels| {
                let pixmap = PixmapMut::from_bytes(pixels, size.width(), size.height());
                resvg::render(tree, transform, &mut pixmap.expect("The length is right"));
            })
        };
        Some((area, pixels))
    }
}

fn take_delete_image(svg: &mut InlineSvg) -> Option<ImageUpdate> {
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
