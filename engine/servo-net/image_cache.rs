/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, OnceCell};
use std::cmp::min;
use std::collections::hash_map::Entry::{Occupied, Vacant};
use std::collections::{HashSet, VecDeque};
use std::ops::Range;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use std::{mem, thread_local};

use embedder_traits::resources::ResourceBytes;
use imsz::imsz_from_reader;
use log::{debug, error, warn};
use malloc_size_of::{MallocConditionalSizeOf, MallocSizeOf as MallocSizeOfTrait, MallocSizeOfOps};
use malloc_size_of_derive::MallocSizeOf;
use mime::Mime;
use net_traits::image_cache::{
    FontResolver, Image, ImageCache, ImageCacheFactory, ImageCacheResponseCallback,
    ImageCacheResponseMessage, ImageCacheResult, ImageLoadListener, ImageOrMetadataAvailable,
    ImageResponse, InlineSvgBox, InlineSvgImage, InlineSvgSource, InlineSvgUpdate, PendingImageId,
    RasterizationCompleteResponse, RasterizationResult, VectorImage,
};
use net_traits::request::CorsSettings;
use net_traits::{FetchResponseMsg, Metadata, NetworkError};
use paint_api::{CrossProcessPaintApi, ImageUpdate, SerializableImageData};
use parking_lot::Mutex;
use pixels::{CorsStatus, ImageFrame, ImageMetadata, PixelFormat, RasterImage, load_from_memory};
use profile_traits::mem::{Report, ReportKind};
use profile_traits::path;
use resvg::tiny_skia;
use resvg::usvg::{self, fontdb};
use rustc_hash::{FxHashMap, FxHashSet};
use servo_base::Epoch;
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_base::id::{PipelineId, WebViewId};
use servo_base::threadpool::ThreadPool;
use servo_url::{ImmutableOrigin, ServoUrl};
use uuid::Uuid;
use webrender_api::ImageKey as WebRenderImageKey;
use webrender_api::units::DeviceIntSize;

use crate::image_cache::KeyCacheState::PipelineClosed;
use crate::inline_svg::{InlineSvgPictures, InlineSvgs};

const MAX_SVG_DEPTH: u32 = 500;

thread_local! {
    pub static SUPPRESS_ABORT_IN_PANIC_HOOK: Cell<bool> = const { Cell::new(false) };
}

/// Returns `true` if embedder's custom panic hook handler should *not* treat the panic
/// as a fatal error that requires termination of the engine.
///
/// This is needed to catch and silence panics in `resvg` crate. `servoshell
/// registers a custom panic hook that aborts the process in `hard_fail` mode
/// even when using `catch_unwind`.
pub fn should_panic_hook_suppress_termination() -> bool {
    SUPPRESS_ABORT_IN_PANIC_HOOK.get()
}

// We bake in rippy.png as a fallback, in case the embedder does not provide a broken
// image icon resource. This version is 229 bytes, so don't exchange it against
// something of higher resolution.
const FALLBACK_RIPPY: &[u8] = include_bytes!("resources/rippy.png");

/// The current SVG stack relies on `resvg` to provide the natural dimensions of
/// the SVG, which it automatically infers from the width/height/viewBox properties
/// of the SVG. Since these can be arbitrarily large, this can cause us to allocate
/// a pixmap with very large dimensions leading to the process being killed due to
/// memory exhaustion. For example, the `/css/css-transforms/perspective-svg-001.html`
/// test uses very large values for viewBox. Hence, we just clamp the maximum
/// width/height of the pixmap allocated for rasterization.
const MAX_SVG_PIXMAP_DIMENSION: u32 = 5000;

//
// TODO(gw): Remaining work on image cache:
//     * Make use of the prefetch support in various parts of the code.
//     * Profile time in GetImageIfAvailable - might be worth caching these
//       results per paint / layout.
//
// MAYBE(Yoric):
//     * For faster lookups, it might be useful to store the LoadKey in the
//       DOM once we have performed a first load.

// ======================================================================
// Helper functions.
// ======================================================================

fn parse_svg_document_in_memory(
    bytes: &[u8],
    usvg_options: Arc<usvg::Options>,
) -> Result<usvg::Tree, &'static str> {
    usvg::Tree::from_data(bytes, &usvg_options)
        .inspect_err(|error| {
            warn!("Error when parsing SVG data: {error}");
        })
        .map_err(|_| "Not a valid SVG document")
}

/// Sanderling: the attributes of the tag whose name ends at `at`: their names, and where their values
/// are.
fn svg_attributes(text: &str, mut at: usize) -> impl Iterator<Item = (&str, Range<usize>)> {
    std::iter::from_fn(move || {
        let (name, after) = text[at..].split_once('=')?;
        if name.contains('>') {
            return None;
        }
        let after = after.trim_start();
        let quote = after.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let start = text.len() - after.len() + 1;
        let end = start + text[start..].find(quote)?;
        at = end + 1;
        Some((name.trim(), start..end))
    })
}

/// Sanderling: what the first tag of an SVG file says about the size of the drawing.
struct SvgSizes {
    /// Whether it says how wide and how high the drawing is. Percentages say nothing.
    has_width: bool,
    has_height: bool,
    /// Whether it has a width or height of nothing. The drawing library refuses such files, but for
    /// pages they are pictures that take no room.
    is_empty: (bool, bool),
    /// Whether it is nothing or negative. A negative one counts as not given.
    is_unusable: (bool, bool),
    view_box: Option<ViewBox>,
}

/// Sanderling: the size of an SVG file's `viewBox`, and where its `preserveAspectRatio` puts it.
#[derive(Clone, Copy, Debug, MallocSizeOf)]
struct ViewBox {
    width: f32,
    height: f32,
    /// Which part of the free space comes before the drawing. `None` if it fills all of its box,
    /// whatever that does to its shape.
    align: Option<(f32, f32)>,
    /// Whether the box is covered, and what is left over cut off.
    slice: bool,
}

impl ViewBox {
    /// How much larger the drawing gets in a box of this size, and where it begins.
    fn place(&self, (width, height): (f32, f32), align: (f32, f32)) -> (f32, f32, f32) {
        let (x, y) = (width / self.width, height / self.height);
        let scale = if self.slice { x.max(y) } else { x.min(y) };
        (
            scale,
            (width - self.width * scale) * align.0,
            (height - self.height * scale) * align.1,
        )
    }

    /// What takes the drawing from a box of the size `from`, for which it was made, to one of the
    /// size `to`.
    fn transform(&self, from: (f32, f32), to: (f32, f32)) -> Option<tiny_skia::Transform> {
        let align = self.align?;
        let (old_scale, old_x, old_y) = self.place(from, align);
        let (new_scale, new_x, new_y) = self.place(to, align);
        let scale = new_scale / old_scale;
        let transform = tiny_skia::Transform::from_row(
            scale,
            0.,
            0.,
            scale,
            new_x - old_x * scale,
            new_y - old_y * scale,
        );
        transform.is_valid().then_some(transform)
    }
}

fn svg_sizes(bytes: &[u8]) -> SvgSizes {
    let text = String::from_utf8_lossy(bytes);
    let mut sizes = SvgSizes {
        has_width: false,
        has_height: false,
        is_empty: (false, false),
        is_unusable: (false, false),
        view_box: None,
    };
    let Some(start) = text.find("<svg") else {
        // With a namespace prefix, or compressed.
        sizes.has_width = true;
        sizes.has_height = true;
        return sizes;
    };
    let mut preserve_aspect_ratio = "";
    // Whether it says how long a side is, whether that is nothing, and whether it is unusable.
    let side = |value: &str| {
        let number = value.trim_end_matches(|c: char| c == '%' || c.is_ascii_alphabetic());
        let number = number.trim_end().parse::<f32>().ok();
        let is_negative = number.is_some_and(|number| number < 0.);
        let has_length = !value.ends_with('%') && !is_negative;
        let is_empty = has_length && number == Some(0.);
        (has_length, is_empty, is_empty || is_negative)
    };
    let (mut width_side, mut height_side) = ((false, false, false), (false, false, false));
    for (name, value) in svg_attributes(&text, start + "<svg".len()) {
        let value = text[value].trim();
        match name {
            "width" => width_side = side(value),
            "height" => height_side = side(value),
            "viewBox" => {
                let numbers: Vec<f32> = value
                    .split([',', ' ', '\t', '\n', '\r'])
                    .filter(|number| !number.is_empty())
                    .map_while(|number| number.parse().ok())
                    .collect();
                if let [_, _, width, height] = numbers[..] &&
                    width > 0. &&
                    height > 0. &&
                    (width / height).is_normal()
                {
                    sizes.view_box = Some(ViewBox {
                        width,
                        height,
                        align: None,
                        slice: false,
                    });
                }
            },
            "preserveAspectRatio" => preserve_aspect_ratio = value,
            _ => {},
        }
    }
    (sizes.has_width, sizes.is_empty.0, sizes.is_unusable.0) = width_side;
    (sizes.has_height, sizes.is_empty.1, sizes.is_unusable.1) = height_side;
    if let Some(view_box) = &mut sizes.view_box {
        let mut words = preserve_aspect_ratio.split_ascii_whitespace();
        let align = words.next().unwrap_or_default();
        let part = |min: &str, max: &str| {
            if align.contains(min) {
                0.
            } else if align.contains(max) {
                1.
            } else {
                0.5
            }
        };
        view_box.align = (align != "none").then(|| (part("xMin", "xMax"), part("YMin", "YMax")));
        view_box.slice = words.next() == Some("slice");
    }
    sizes
}

/// Sanderling: an SVG file with another width and height. The drawing library has a setting for this,
/// but does not look at it when it finds out how large the file is. `None` stays as it is.
fn with_size(bytes: &[u8], width: Option<f32>, height: Option<f32>) -> Option<String> {
    let mut text = str::from_utf8(bytes).ok()?.to_owned();
    let root = text.find("<svg")? + "<svg".len();
    for (name, length) in [("width", width), ("height", height)] {
        let Some(length) = length else {
            continue;
        };
        let old = svg_attributes(&text, root).find(|(other, _)| *other == name);
        match old.map(|(_, value)| value) {
            Some(value) => text.replace_range(value, &length.to_string()),
            None => text.insert_str(root, &format!(" {name}=\"{length}\"")),
        }
    }
    Some(text)
}

/// Sanderling: an SVG file whose contents go by the size that it gets on the page, as it has no
/// `viewBox` and does not say how large it is. Dashed borders are often made in this way.
#[derive(Clone, MallocSizeOf)]
struct FlexibleSvg {
    #[conditional_malloc_size_of]
    bytes: Arc<Vec<u8>>,
    #[ignore_malloc_size_of = "Measured in the image cache"]
    options: Arc<usvg::Options<'static>>,
}

impl FlexibleSvg {
    fn tree(&self, width: f32, height: f32) -> Option<usvg::Tree> {
        let text = with_size(&self.bytes, Some(width), Some(height))?;
        let resolvers = self.options.clone();
        let fallback = self.options.clone();
        let options = usvg::Options {
            image_href_resolver: usvg::ImageHrefResolver {
                resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
                resolve_string: Box::new(|_, _| None),
            },
            font_resolver: usvg::FontResolver {
                select_font: Box::new(move |font, database| {
                    (resolvers.font_resolver.select_font)(font, database)
                }),
                select_fallback: Box::new(move |char, ids, database| {
                    (fallback.font_resolver.select_fallback)(char, ids, database)
                }),
            },
            fontdb: self.options.fontdb.clone(),
            max_depth: MAX_SVG_DEPTH,
            ..usvg::Options::default()
        };
        usvg::Tree::from_str(&text, &options).ok()
    }
}

/// Sanderling: the SVG file as its `<view>` with this ID shows it, if there is one. Files with several
/// icons are used in this way, as in `icons.svg#settings`.
/// <https://www.w3.org/TR/SVG2/linking.html#LinksIntoSVG>
fn svg_with_view(bytes: &[u8], id: &str) -> Option<String> {
    let text = str::from_utf8(bytes).ok()?;
    let view_box = text.match_indices("<view").find_map(|(start, tag)| {
        let attributes: Vec<_> = svg_attributes(text, start + tag.len()).collect();
        let value = |wanted: &str| {
            let (_, value) = attributes.iter().find(|(name, _)| *name == wanted)?;
            Some(&text[value.clone()])
        };
        value("viewBox").filter(|_| value("id") == Some(id))
    })?;
    let root = text.find("<svg")? + "<svg".len();
    let old = svg_attributes(text, root).find(|(name, _)| *name == "viewBox");
    Some(match old {
        Some((_, old)) => [&text[..old.start], view_box, &text[old.end..]].concat(),
        None if view_box.contains('"') => return None,
        None => format!("{} viewBox=\"{view_box}\"{}", &text[..root], &text[root..]),
    })
}

/// Sanderling: draws an SVG file in its own size, for copying it. Returns the width, the height and
/// the pixels with red, green, blue and alpha. None for files with text, which has no fonts here.
pub fn draw_svg_file(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if String::from_utf8_lossy(bytes).contains("<text") {
        return None;
    }
    SUPPRESS_ABORT_IN_PANIC_HOOK.set(true);
    let drawn = std::panic::catch_unwind(|| {
        // As for the SVG files of pages: no other files, and not too deep.
        let options = usvg::Options {
            image_href_resolver: usvg::ImageHrefResolver {
                resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
                resolve_string: Box::new(|_, _| None),
            },
            max_depth: MAX_SVG_DEPTH,
            ..Default::default()
        };
        let tree = parse_svg_document_in_memory(bytes, Arc::new(options)).ok()?;
        let size = tree.size();
        let most = MAX_SVG_PIXMAP_DIMENSION as f32;
        let scale = (most / size.width().max(size.height())).min(1.);
        let side = |length: f32| (length * scale).round().max(1.) as u32;
        let mut pixmap = tiny_skia::Pixmap::new(side(size.width()), side(size.height()))?;
        let transform = tiny_skia::Transform::from_scale(scale, scale);
        resvg::render(&tree, transform, &mut pixmap.as_mut());
        Some((pixmap.width(), pixmap.height(), pixmap.take_demultiplied()))
    });
    SUPPRESS_ABORT_IN_PANIC_HOOK.set(false);
    drawn.ok().flatten()
}

fn decode_bytes_sync(
    key: LoadKey,
    bytes: &[u8],
    fragment: Option<&str>,
    cors: CorsStatus,
    content_type: Option<Mime>,
    usvg_options: Arc<usvg::Options<'static>>,
) -> DecoderMsg {
    let is_svg_document = content_type.is_some_and(|content_type| {
        (
            content_type.type_(),
            content_type.subtype(),
            content_type.suffix(),
        ) == (mime::IMAGE, mime::SVG, Some(mime::XML))
    });

    let image = if is_svg_document {
        let view = fragment.and_then(|id| svg_with_view(bytes, id));
        let bytes = view.as_deref().map_or(bytes, str::as_bytes);
        let SvgSizes {
            has_width,
            has_height,
            is_empty,
            is_unusable,
            view_box,
        } = svg_sizes(bytes);
        // Any size does for what is not drawn, or is drawn again in the right one.
        let other_size = (is_unusable.0 || is_unusable.1)
            .then(|| {
                let (width, height) = view_box.map_or((300., 150.), |it| (it.width, it.height));
                let width = is_unusable.0.then_some(width);
                with_size(bytes, width, is_unusable.1.then_some(height))
            })
            .flatten();
        let bytes = other_size.as_deref().map_or(bytes, str::as_bytes);
        parse_svg_document_in_memory(bytes, usvg_options.clone())
            .ok()
            .map(|svg_tree| {
                let has_ratio = view_box.is_some() || has_width && has_height;
                DecodedImage::Vector(VectorImageData {
                    svg_tree: Arc::new(svg_tree),
                    cors_status: cors,
                    has_width,
                    has_height,
                    is_empty,
                    view_box,
                    flexible: (!has_ratio).then(|| FlexibleSvg {
                        bytes: Arc::new(bytes.to_vec()),
                        options: usvg_options,
                    }),
                })
            })
    } else {
        load_from_memory(bytes, cors).map(DecodedImage::Raster)
    };

    DecoderMsg { key, image }
}

/// Added for Sanderling: the most pixels and shapes of an SVG file that is drawn during layout.
const MAX_QUICK_PIXELS: i64 = 256 * 256;
const MAX_QUICK_SHAPES: usize = 64;

/// Whether an SVG file is so small and simple that drawing it takes well below a millisecond.
fn is_quick_to_draw(tree: &usvg::Tree, size: DeviceIntSize) -> bool {
    /// Takes the shapes in `group` off `left`, and returns `None` if there are too many or if one
    /// of them is slow to draw.
    fn count(group: &usvg::Group, mut left: usize) -> Option<usize> {
        if !group.filters().is_empty() || group.mask().is_some() {
            return None;
        }
        for node in group.children() {
            left = left.checked_sub(1)?;
            match node {
                usvg::Node::Group(group) => left = count(group, left)?,
                usvg::Node::Path(path) => {
                    let has_pattern = |paint: Option<&usvg::Paint>| {
                        matches!(paint, Some(usvg::Paint::Pattern(_)))
                    };
                    if has_pattern(path.fill().map(|fill| fill.paint())) ||
                        has_pattern(path.stroke().map(|stroke| stroke.paint())) ||
                        path.data().len() > 2000
                    {
                        return None;
                    }
                },
                usvg::Node::Image(_) | usvg::Node::Text(_) => return None,
            }
        }
        Some(left)
    }

    i64::from(size.width) * i64::from(size.height) <= MAX_QUICK_PIXELS &&
        count(tree.root(), MAX_QUICK_SHAPES).is_some()
}

fn set_webrender_image_key(
    paint_api: &CrossProcessPaintApi,
    image: &mut RasterImage,
    image_key: WebRenderImageKey,
) {
    if image.id.is_some() {
        return;
    }

    image.share_bytes();
    let (descriptor, ipc_shared_memory, should_be_cached) =
        image.webrender_image_descriptor_and_data_for_frame(0);
    let data = SerializableImageData::Raw(ipc_shared_memory);

    paint_api.add_image(image_key, descriptor, data, should_be_cached);
    image.id = Some(image_key);
}

// ======================================================================
// Aux structs and enums.
// ======================================================================

/// <https://html.spec.whatwg.org/multipage/#list-of-available-images>
type ImageKey = (ServoUrl, ImmutableOrigin, Option<CorsSettings>);

// Represents all the currently pending loads/decodings. For
// performance reasons, loads are indexed by a dedicated load key.
#[derive(Default, MallocSizeOf)]
struct AllPendingLoads {
    // The loads, indexed by a load key. Used during most operations,
    // for performance reasons.
    loads: FxHashMap<LoadKey, PendingLoad>,

    // Get a load key from its url and requesting origin. Used ony when starting and
    // finishing a load or when adding a new listener.
    url_to_load_key: FxHashMap<ImageKey, LoadKey>,

    // A counter used to generate instances of LoadKey
    keygen: LoadKeyGenerator,
}

impl AllPendingLoads {
    fn new() -> AllPendingLoads {
        AllPendingLoads {
            loads: FxHashMap::default(),
            url_to_load_key: FxHashMap::default(),
            keygen: LoadKeyGenerator::new(),
        }
    }

    // get a PendingLoad from its LoadKey.
    fn get_by_key_mut(&mut self, key: &LoadKey) -> Option<&mut PendingLoad> {
        self.loads.get_mut(key)
    }

    fn remove(&mut self, key: &LoadKey) -> Option<PendingLoad> {
        self.loads.remove(key).inspect(|pending_load| {
            self.url_to_load_key
                .remove(&(
                    pending_load.url.clone(),
                    pending_load.load_origin.clone(),
                    pending_load.cors_setting,
                ))
                .unwrap();
        })
    }

    fn get_cached(
        &mut self,
        url: ServoUrl,
        origin: &ImmutableOrigin,
        cors_status: Option<CorsSettings>,
    ) -> CacheResult<'_> {
        match self
            .url_to_load_key
            .entry((url.clone(), origin.clone(), cors_status))
        {
            Occupied(url_entry) => {
                let load_key = url_entry.get();
                CacheResult::Hit(*load_key, self.loads.get_mut(load_key).unwrap())
            },
            Vacant(url_entry) => {
                let load_key = self.keygen.next();
                url_entry.insert(load_key);

                let pending_load = PendingLoad::new(url, origin.clone(), cors_status);
                match self.loads.entry(load_key) {
                    Occupied(_) => unreachable!(),
                    Vacant(load_entry) => {
                        let mut_load = load_entry.insert(pending_load);
                        CacheResult::Miss(Some((load_key, mut_load)))
                    },
                }
            },
        }
    }
}

/// Result of accessing a cache.
enum CacheResult<'a> {
    /// The value was in the cache.
    Hit(LoadKey, &'a mut PendingLoad),
    /// The value was not in the cache and needed to be regenerated.
    Miss(Option<(LoadKey, &'a mut PendingLoad)>),
}

/// Represents an image that has completed loading.
/// Images that fail to load (due to network or decode
/// failure) are still stored here, so that they aren't
/// fetched again.
#[derive(MallocSizeOf)]
struct CompletedLoad {
    image_response: ImageResponse,
    id: PendingImageId,
    /// Added for Sanderling: since when nothing but this cache has the picture.
    unused_since: Option<Instant>,
}

impl CompletedLoad {
    fn new(image_response: ImageResponse, id: PendingImageId) -> CompletedLoad {
        CompletedLoad {
            image_response,
            id,
            unused_since: None,
        }
    }
}

#[derive(Clone, MallocSizeOf)]
struct VectorImageData {
    #[conditional_malloc_size_of]
    svg_tree: Arc<usvg::Tree>,
    cors_status: CorsStatus,
    has_width: bool,
    has_height: bool,
    is_empty: (bool, bool),
    view_box: Option<ViewBox>,
    /// Set if it has no aspect ratio.
    flexible: Option<FlexibleSvg>,
}

impl std::fmt::Debug for VectorImageData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VectorImageData").finish()
    }
}

enum DecodedImage {
    Raster(RasterImage),
    Vector(VectorImageData),
}

/// Message that the decoder worker threads send to the image cache.
struct DecoderMsg {
    key: LoadKey,
    image: Option<DecodedImage>,
}

#[derive(MallocSizeOf)]
enum ImageBytes {
    InProgress(Vec<u8>),
    Complete(#[conditional_malloc_size_of] Arc<Vec<u8>>),
}

impl ImageBytes {
    fn extend_from_slice(&mut self, data: &[u8]) {
        match *self {
            ImageBytes::InProgress(ref mut bytes) => bytes.extend_from_slice(data),
            ImageBytes::Complete(_) => panic!("attempted modification of complete image bytes"),
        }
    }

    fn mark_complete(&mut self) -> Arc<Vec<u8>> {
        let mut bytes = {
            let own_bytes = match *self {
                ImageBytes::InProgress(ref mut bytes) => bytes,
                ImageBytes::Complete(_) => panic!("attempted modification of complete image bytes"),
            };
            mem::take(own_bytes)
        };
        bytes.shrink_to_fit();
        let bytes = Arc::new(bytes);
        *self = ImageBytes::Complete(bytes.clone());
        bytes
    }

    fn as_slice(&self) -> &[u8] {
        match *self {
            ImageBytes::InProgress(ref bytes) => bytes,
            ImageBytes::Complete(ref bytes) => bytes,
        }
    }

    fn set_capacity(&mut self, size: usize) {
        match self {
            ImageBytes::InProgress(items) => items.reserve(size.saturating_sub(items.len())),
            ImageBytes::Complete(_) => error!("Want to set capacity on already completed image."),
        }
    }
}

// A key used to communicate during loading.
type LoadKey = PendingImageId;

#[derive(Default, MallocSizeOf)]
struct LoadKeyGenerator {
    counter: u64,
}

impl LoadKeyGenerator {
    fn new() -> LoadKeyGenerator {
        LoadKeyGenerator { counter: 0 }
    }

    fn next(&mut self) -> PendingImageId {
        self.counter += 1;
        PendingImageId(self.counter)
    }
}

#[derive(Debug)]
enum LoadResult {
    LoadedRasterImage(RasterImage),
    LoadedVectorImage(VectorImageData),
    FailedToLoadOrDecode,
}

/// Represents an image that is either being loaded
/// by the resource thread, or decoded by a worker thread.
#[derive(MallocSizeOf)]
struct PendingLoad {
    /// The bytes loaded so far. Reset to an empty vector once loading
    /// is complete and the buffer has been transmitted to the decoder.
    bytes: ImageBytes,

    /// Image metadata, if available.
    metadata: Option<ImageMetadata>,

    /// Once loading is complete, the result of the operation.
    result: Option<Result<(), NetworkError>>,

    /// The time when the response finished loading.
    response_end: Option<CrossProcessInstant>,

    /// The listeners that are waiting for this response to complete.
    listeners: Vec<ImageLoadListener>,

    /// The url being loaded. Do not forget that this may be several Mb
    /// if we are loading a data: url.
    url: ServoUrl,

    /// The origin that requested this load.
    load_origin: ImmutableOrigin,

    /// The CORS attribute setting for the requesting
    cors_setting: Option<CorsSettings>,

    /// The CORS status of this image response.
    cors_status: CorsStatus,

    /// The URL of the final response that contains a body.
    final_url: Option<ServoUrl>,

    /// The MIME type from the `Content-type` header of the HTTP response, if any.
    content_type: Option<Mime>,
}

impl PendingLoad {
    fn new(
        url: ServoUrl,
        load_origin: ImmutableOrigin,
        cors_setting: Option<CorsSettings>,
    ) -> PendingLoad {
        PendingLoad {
            bytes: ImageBytes::InProgress(vec![]),
            metadata: None,
            result: None,
            response_end: None,
            listeners: vec![],
            url,
            load_origin,
            final_url: None,
            cors_setting,
            cors_status: CorsStatus::Unsafe,
            content_type: None,
        }
    }

    fn add_listener(&mut self, listener: ImageLoadListener) {
        self.listeners.push(listener);
    }
}

#[derive(Default, MallocSizeOf)]
struct RasterizationTask {
    #[ignore_malloc_size_of = "Fn is difficult to measure"]
    listeners: Vec<(PipelineId, ImageCacheResponseCallback)>,
    result: Option<RasterImage>,
}

/// Used for storing images that do not have a `WebRenderImageKey` yet.
#[derive(Debug, MallocSizeOf)]
enum PendingKey {
    RasterImage((LoadKey, RasterImage)),
    Svg((LoadKey, RasterImage, DeviceIntSize)),
}

/// Added for Sanderling: how many bytes of decoded pictures a page may keep that nothing uses.
const MAX_UNUSED_BYTES: usize = 32 * 1024 * 1024;

/// Added for Sanderling: pictures that were in use this recently may still be on the screen, or
/// come back in the next step of a slide show.
const KEEP_UNUSED_FOR: Duration = Duration::from_secs(10);

/// Added for Sanderling: how many keys to fetch from `Paint` in one go.
const IMAGE_KEYS_AT_ONCE: usize = 64;

/// The state of the `WebRenderImageKey`` cache
#[derive(Debug, Default, MallocSizeOf)]
enum KeyCacheState {
    /// We already requested a batch of keys.
    PendingBatch,
    /// We have some keys in the cache.
    Ready(Vec<WebRenderImageKey>),
    /// Currently filling images from the KeyCache. No new keys will be requested.
    Processing,
    /// We will not process any images anymore because the pipeline is shut down.
    #[default]
    PipelineClosed,
}

impl KeyCacheState {
    fn size(&self) -> usize {
        match self {
            KeyCacheState::PendingBatch |
            KeyCacheState::Processing |
            KeyCacheState::PipelineClosed => 0,
            KeyCacheState::Ready(items) => items.len(),
        }
    }
}

/// As getting new keys takes a round trip over the constellation, we keep a small cache of them.
/// Additionally, this cache will store image resources that do not have a key yet because those
/// are needed to complete the load.
#[derive(Default, MallocSizeOf)]
struct KeyCache {
    /// A cache of `WebRenderImageKey`.
    cache: KeyCacheState,
    /// These images are loaded but have no key assigned to yet.
    images_pending_keys: VecDeque<PendingKey>,
    /// A set of `LoadKey` and image size pairs which have been evicted
    /// but are either being rasterized or are in images_pending_key
    evicted_images: HashSet<(LoadKey, DeviceIntSize)>,
}

impl KeyCache {
    fn new() -> Self {
        KeyCache {
            cache: KeyCacheState::Ready(Vec::new()),
            images_pending_keys: VecDeque::new(),
            evicted_images: HashSet::new(),
        }
    }
}

#[derive(Debug, Default, MallocSizeOf)]
/// A structure that stores if a current SVG element with a PendingImageId and a DeviceIntSize is already being rasterized.
struct SvgRasterizationTaskStore(FxHashSet<(PendingImageId, DeviceIntSize)>);

impl SvgRasterizationTaskStore {
    /// Returns true if it is already being rasterized, otherwise false and sets it.
    fn is_or_set_being_rasterized(
        &mut self,
        pending_image_id: PendingImageId,
        size: DeviceIntSize,
    ) -> bool {
        !self.0.insert((pending_image_id, size))
    }

    /// Removes the task
    fn remove_being_rasterized(&mut self, pending_image_id: PendingImageId, size: DeviceIntSize) {
        self.0.remove(&(pending_image_id, size));
    }

    fn remove_all_for_id(&mut self, pending_image_id: PendingImageId) {
        self.0.retain(|(id, _size)| *id != pending_image_id);
    }
}

/// ## Image cache implementation.
#[derive(MallocSizeOf)]
struct ImageCacheStore {
    /// Images that are loading over network, or decoding.
    pending_loads: AllPendingLoads,

    /// Images that have finished loading (successful or not)
    completed_loads: FxHashMap<ImageKey, CompletedLoad>,

    /// Vector (e.g. SVG) images that have been sucessfully loaded and parsed
    /// but are yet to be rasterized. Since the same SVG data can be used for
    /// rasterizing at different sizes, we use this hasmap to share the data.
    vector_images: FxHashMap<PendingImageId, VectorImageData>,

    /// Vector images for which rasterization at a particular size has started
    /// or completed. If completed, the `result` member of `RasterizationTask`
    /// contains the rasterized image.
    rasterized_vector_images: FxHashMap<(PendingImageId, DeviceIntSize), RasterizationTask>,

    /// Maps a pending image id to a set of sizes for which that image was requested
    svg_rasterization_task_store: SvgRasterizationTaskStore,

    /// The [`RasterImage`] used for the broken image icon, initialized lazily, only when necessary.
    #[conditional_malloc_size_of]
    broken_image_icon_image: OnceCell<Option<Arc<RasterImage>>>,

    /// Cross-process `Paint` API instance.
    paint_api: CrossProcessPaintApi,

    /// The [`WebView`] of the `Webview` associated with this [`ImageCache`].
    webview_id: WebViewId,

    /// The [`PipelineId`] of the `Pipeline` associated with this [`ImageCache`].
    pipeline_id: PipelineId,

    /// Main struct to handle the cache of `WebRenderImageKey` and
    /// images that do not have a key yet.
    key_cache: KeyCache,

    /// Added for Sanderling: this store, for the job that fetches keys.
    #[ignore_malloc_size_of = "Points to this store"]
    this: Weak<Mutex<ImageCacheStore>>,

    /// Added for Sanderling: runs the job that fetches keys.
    #[ignore_malloc_size_of = "Shared"]
    thread_pool: Arc<ThreadPool>,
}

impl ImageCacheStore {
    #[cfg(feature = "test-util")]
    fn number_of_rasterize_tasks(&self) -> usize {
        self.svg_rasterization_task_store.0.len()
    }

    /// Finishes loading the image by setting the WebRenderImageKey and calling `compete_load` or `complete_load_svg`.
    fn set_key_and_finish_load(&mut self, pending_image: PendingKey, image_key: WebRenderImageKey) {
        match pending_image {
            PendingKey::RasterImage((pending_id, mut raster_image)) => {
                // We can have concurrent sync and async loads for the same image, so if it's
                // not pending anymore we early return since the async result will be ignored in that case.
                if self.pending_loads.get_by_key_mut(&pending_id).is_none() {
                    return;
                }
                set_webrender_image_key(&self.paint_api, &mut raster_image, image_key);
                self.complete_load(pending_id, LoadResult::LoadedRasterImage(raster_image));
            },
            PendingKey::Svg((pending_id, mut raster_image, requested_size)) => {
                // We can have concurrent sync and async loads for the same image, so if it's
                // not pending anymore we early return since the async result will be ignored in that case.
                if !self
                    .rasterized_vector_images
                    .contains_key(&(pending_id, requested_size))
                {
                    return;
                }
                set_webrender_image_key(&self.paint_api, &mut raster_image, image_key);
                self.svg_rasterization_task_store
                    .remove_being_rasterized(pending_id, requested_size);
                self.complete_load_svg(raster_image, pending_id, requested_size);
            },
        }
    }

    /// If a key is available the image will be immediately loaded, otherwise it will load then the next batch of
    /// keys is received. Only call this if the image does not have a `LoadKey` yet.
    fn load_image_with_keycache(&mut self, pending_image: PendingKey) {
        if let PendingKey::Svg((pending_id, ref _raster_image, requested_size)) = pending_image &&
            self.key_cache
                .evicted_images
                .remove(&(pending_id, requested_size))
        {
            self.svg_rasterization_task_store
                .remove_being_rasterized(pending_id, requested_size);
            return;
        }
        match self.key_cache.cache {
            KeyCacheState::PendingBatch | KeyCacheState::Processing => {
                self.key_cache.images_pending_keys.push_back(pending_image);
            },
            KeyCacheState::Ready(ref mut cache) => match cache.pop() {
                Some(image_key) => {
                    self.set_key_and_finish_load(pending_image, image_key);
                },
                None => {
                    self.key_cache.images_pending_keys.push_back(pending_image);
                    self.fetch_more_image_keys();
                },
            },
            KeyCacheState::PipelineClosed => {},
        }
    }

    fn evict_image_from_keycache(
        &mut self,
        image_id: &PendingImageId,
        requested_size: &DeviceIntSize,
    ) {
        self.key_cache
            .evicted_images
            .insert((*image_id, *requested_size));
    }

    /// Changed for Sanderling: the keys come straight from `Paint`. In Servo they came as a message
    /// to the script thread, so finished images waited until the scripts of the page had time.
    fn fetch_more_image_keys(&mut self) {
        self.key_cache.cache = KeyCacheState::PendingBatch;
        let paint_api = self.paint_api.clone();
        let webview_id = self.webview_id;
        let this = self.this.clone();
        self.thread_pool.spawn(move || {
            let image_keys = paint_api.generate_image_keys_blocking(webview_id, IMAGE_KEYS_AT_ONCE);
            // Without keys the browser is closing.
            if image_keys.is_empty() {
                return;
            }
            let Some(store) = this.upgrade() else {
                return;
            };
            let mut store = store.lock();
            // The page may have been closed in the meantime.
            if matches!(store.key_cache.cache, KeyCacheState::PendingBatch) {
                store.key_cache.cache = KeyCacheState::Processing;
                store.insert_keys_and_load_images(image_keys);
            }
        });
    }

    /// Insert received keys into the cache and complete the loading of images.
    fn insert_keys_and_load_images(&mut self, image_keys: Vec<WebRenderImageKey>) {
        match &mut self.key_cache.cache {
            KeyCacheState::Processing => {
                // We can set this now to ready as we have the exclusive write access.
                self.key_cache.cache = KeyCacheState::Ready(image_keys);
                let len = min(
                    self.key_cache.cache.size(),
                    self.key_cache.images_pending_keys.len(),
                );
                let images = self
                    .key_cache
                    .images_pending_keys
                    .drain(0..len)
                    .collect::<Vec<PendingKey>>();
                for key in images {
                    self.load_image_with_keycache(key);
                }
                // It is important to fetch new image keys as we might have missed previous returns.
                if !self.key_cache.images_pending_keys.is_empty() {
                    self.fetch_more_image_keys();
                }
            },
            KeyCacheState::PendingBatch | KeyCacheState::Ready(_) => {
                unreachable!("A batch was received while we didn't request one")
            },
            PipelineClosed => {},
        }
    }

    /// Complete the loading the of the rasterized svg image. This needs the `RasterImage` to
    /// already have a `WebRenderImageKey`.
    fn complete_load_svg(
        &mut self,
        rasterized_image: RasterImage,
        pending_image_id: PendingImageId,
        requested_size: DeviceIntSize,
    ) {
        let listeners = {
            self.rasterized_vector_images
                .get_mut(&(pending_image_id, requested_size))
                .map(|task| {
                    task.result = Some(rasterized_image);
                    std::mem::take(&mut task.listeners)
                })
                .unwrap_or_default()
        };

        for (pipeline_id, callback) in listeners {
            callback(ImageCacheResponseMessage::VectorImageRasterizationComplete(
                RasterizationCompleteResponse {
                    pipeline_id,
                    image_id: pending_image_id,
                    requested_size,
                },
            ));
        }
    }

    /// The rest of complete load. This requires that images have a valid `WebRenderImageKey`.
    fn complete_load(&mut self, key: LoadKey, load_result: LoadResult) {
        debug!("Completed decoding for {:?}", load_result);
        let pending_load = match self.pending_loads.remove(&key) {
            Some(load) => load,
            None => return,
        };
        let url = pending_load.final_url;
        let image_response = match load_result {
            LoadResult::LoadedRasterImage(mut raster_image) => {
                assert!(raster_image.id.is_some());
                raster_image.load_time = pending_load.response_end;
                ImageResponse::Loaded(Image::Raster(Arc::new(raster_image)), url.unwrap())
            },
            LoadResult::LoadedVectorImage(vector_image) => {
                self.vector_images.insert(key, vector_image.clone());
                // Sanderling: a side about which the file says nothing follows from the other one.
                let size = vector_image.svg_tree.size();
                let is_empty = vector_image.is_empty;
                let (own_width, own_height) = (
                    if is_empty.0 { 0. } else { size.width() },
                    if is_empty.1 { 0. } else { size.height() },
                );
                let (has_width, has_height) = (vector_image.has_width, vector_image.has_height);
                let view_box = vector_image.view_box.map(|it| (it.width, it.height));
                let ((width, height), ratio) = match view_box {
                    Some((width, height)) if !(has_width && has_height) => {
                        let ratio = width / height;
                        let sizes = if has_width {
                            (own_width, own_width / ratio)
                        } else if has_height {
                            (own_height * ratio, own_height)
                        } else {
                            (width, height)
                        };
                        (sizes, Some(ratio))
                    },
                    _ => (
                        (own_width, own_height),
                        (vector_image.flexible.is_none() && is_empty == (false, false))
                            .then(|| own_width / own_height),
                    ),
                };
                // Sides of less than half a pixel still count as one.
                let whole = |side: f32| if side == 0. { 0 } else { (side.round() as u32).max(1) };
                let metadata = ImageMetadata {
                    width: whole(width),
                    height: whole(height),
                };

                let vector_image = VectorImage {
                    id: key,
                    svg_id: None,
                    metadata,
                    cors_status: vector_image.cors_status,
                    load_time: pending_load.response_end,
                    has_width: vector_image.has_width,
                    has_height: vector_image.has_height,
                    ratio,
                };
                ImageResponse::Loaded(Image::Vector(vector_image), url.unwrap())
            },
            LoadResult::FailedToLoadOrDecode => ImageResponse::FailedToLoadOrDecode,
        };

        let completed_load = CompletedLoad::new(image_response.clone(), key);
        self.completed_loads.insert(
            (
                pending_load.url,
                pending_load.load_origin,
                pending_load.cors_setting,
            ),
            completed_load,
        );

        for listener in pending_load.listeners {
            listener.respond(image_response.clone());
        }
    }

    fn remove_loaded_image(
        &mut self,
        url: &ServoUrl,
        origin: &ImmutableOrigin,
        cors_setting: &Option<CorsSettings>,
    ) {
        if let Some(loaded_image) =
            self.completed_loads
                .remove(&(url.clone(), origin.clone(), *cors_setting)) &&
            let ImageResponse::Loaded(Image::Raster(image), _) = loaded_image.image_response &&
            let Some(id) = image.id
        {
            self.paint_api.update_images(
                self.webview_id.into(),
                vec![ImageUpdate::DeleteImage(id)].into(),
            );
        }
    }

    /// Added for Sanderling, see [`ImageCache::release_unused_images`]. Pages that replace their
    /// pictures all the time, as advertisements do, otherwise keep every one of them.
    fn release_unused_images(&mut self) {
        let now = Instant::now();
        let mut unused_bytes = 0;
        let mut candidates = Vec::new();
        for (key, load) in &mut self.completed_loads {
            let ImageResponse::Loaded(Image::Raster(image), _) = &load.image_response else {
                continue;
            };
            // Elements, styles and video posters all hold on to the picture that they show.
            if Arc::strong_count(image) > 1 {
                load.unused_since = None;
                continue;
            }
            let since = *load.unused_since.get_or_insert(now);
            unused_bytes += image.bytes.len();
            if now.duration_since(since) >= KEEP_UNUSED_FOR {
                candidates.push((since, load.id.0, image.bytes.len(), key.clone()));
            }
        }
        if unused_bytes <= MAX_UNUSED_BYTES {
            return;
        }
        candidates.sort_unstable_by_key(|(since, id, ..)| (*since, *id));
        for (_, _, bytes, (url, origin, cors_setting)) in candidates {
            if unused_bytes <= MAX_UNUSED_BYTES {
                break;
            }
            unused_bytes -= bytes;
            self.remove_loaded_image(&url, &origin, &cors_setting);
        }
    }

    fn remove_rasterized_vector_image(
        &mut self,
        image_id: &PendingImageId,
        device_size: &DeviceIntSize,
    ) {
        if let Some(entry) = self
            .rasterized_vector_images
            .remove(&(*image_id, *device_size))
        {
            if let Some(result) = entry.result {
                if let Some(image_id) = result.id {
                    self.paint_api.update_images(
                        self.webview_id.into(),
                        vec![ImageUpdate::DeleteImage(image_id)].into(),
                    );
                }
            } else {
                // If there is no corresponding rasterized_vector_image result,
                // then the vector image is either being rasterized or is in
                // self.store.key_cache.pending_image_keys. Either way, we need to notify the
                // KeyCache that it was evicted.
                self.evict_image_from_keycache(image_id, device_size);
            }
        } else {
            // If there is no corresponding rasterized_vector_image result,
            // then the vector image is either being rasterized or is in
            // self.store.key_cache.pending_image_keys. Either way, we need to notify the
            // KeyCache that it was evicted.
            self.evict_image_from_keycache(image_id, device_size);
        }
    }

    /// Return a completed image if it exists, or None if there is no complete load
    /// or the complete load is not fully decoded or is unavailable.
    fn get_completed_image_if_available(
        &self,
        url: ServoUrl,
        origin: ImmutableOrigin,
        cors_setting: Option<CorsSettings>,
    ) -> Option<Result<(Image, ServoUrl), ()>> {
        self.completed_loads
            .get(&(url, origin, cors_setting))
            .map(|completed_load| match &completed_load.image_response {
                ImageResponse::Loaded(image, url) => Ok((image.clone(), url.clone())),
                ImageResponse::FailedToLoadOrDecode | ImageResponse::MetadataLoaded(_) => Err(()),
            })
    }

    /// Handle a message from one of the decoder worker threads or from a sync
    /// decoding operation.
    fn handle_decoder(&mut self, msg: DecoderMsg) {
        let image = match msg.image {
            None => LoadResult::FailedToLoadOrDecode,
            Some(DecodedImage::Raster(raster_image)) => {
                self.load_image_with_keycache(PendingKey::RasterImage((msg.key, raster_image)));
                return;
            },
            Some(DecodedImage::Vector(vector_image_data)) => {
                LoadResult::LoadedVectorImage(vector_image_data)
            },
        };
        self.complete_load(msg.key, image);
    }
}

pub struct ImageCacheFactoryImpl {
    /// The data to use for the broken image icon used when images cannot load.
    broken_image_icon_data: Arc<ResourceBytes>,
    /// Thread pool for image decoding
    thread_pool: Arc<ThreadPool>,
}

impl ImageCacheFactoryImpl {
    pub fn new(broken_image_icon_data: ResourceBytes) -> Self {
        debug!("Creating new ImageCacheFactoryImpl");

        Self {
            broken_image_icon_data: Arc::new(broken_image_icon_data),
            thread_pool: ThreadPool::global(),
        }
    }
}

impl ImageCacheFactory for ImageCacheFactoryImpl {
    fn create(
        &self,
        webview_id: WebViewId,
        pipeline_id: PipelineId,
        paint_api: &CrossProcessPaintApi,
        font_resolver: Arc<dyn FontResolver>,
    ) -> Arc<dyn ImageCache> {
        let fontdb = Arc::new(fontdb::Database::new());
        let options = |resolve_string: usvg::ImageHrefStringResolverFn<'static>| {
            let font_resolver2 = font_resolver.clone();
            let font_resolver3 = font_resolver.clone();
            Arc::new(usvg::Options {
                image_href_resolver: usvg::ImageHrefResolver {
                    resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
                    resolve_string,
                },
                font_resolver: usvg::FontResolver {
                    select_font: Box::new(move |font, database| {
                        font_resolver2.resolve(font, database)
                    }),
                    select_fallback: Box::new(move |char, ids, database| {
                        font_resolver3.resolve_fallback(char, ids, database)
                    }),
                },
                fontdb: fontdb.clone(),
                max_depth: MAX_SVG_DEPTH,
                ..usvg::Options::default()
            })
        };
        // For SVG files. Do not try to load `href` in <image> as local file path.
        let opt = options(Box::new(|_, _| None));
        // Sanderling: inline drawings have options of their own, as they alone may show the pictures
        // that the page has fetched for them.
        let pictures = InlineSvgPictures::default();
        let known_pictures = pictures.clone();
        let inline_options = options(Box::new(move |href, options| {
            known_pictures.resolve(href, options)
        }));

        Arc::new(ImageCacheImpl {
            store: Arc::new_cyclic(|this| {
                Mutex::new(ImageCacheStore {
                    pending_loads: AllPendingLoads::new(),
                    completed_loads: Default::default(),
                    vector_images: FxHashMap::default(),
                    rasterized_vector_images: FxHashMap::default(),
                    broken_image_icon_image: OnceCell::new(),
                    paint_api: paint_api.clone(),
                    pipeline_id,
                    webview_id,
                    key_cache: KeyCache::new(),
                    svg_rasterization_task_store: SvgRasterizationTaskStore::default(),
                    this: this.clone(),
                    thread_pool: self.thread_pool.clone(),
                })
            }),
            svg_id_image_id_map: Arc::new(Mutex::new(FxHashMap::default())),
            broken_image_icon_data: self.broken_image_icon_data.clone(),
            thread_pool: self.thread_pool.clone(),
            inline_svgs: Arc::new(InlineSvgs::new(
                paint_api.clone(),
                webview_id,
                inline_options,
                pictures,
            )),
            usvg_options: opt,
            usvg_font_resolver: font_resolver.clone(),
        })
    }
}

pub struct ImageCacheImpl {
    /// Per-[`ImageCache`] data.
    store: Arc<Mutex<ImageCacheStore>>,
    /// Maps an SVGElement uuid to a pending image id in the store
    svg_id_image_id_map: Arc<Mutex<FxHashMap<Uuid, PendingImageId>>>,
    /// The data to use for the broken image icon used when images cannot load.
    broken_image_icon_data: Arc<ResourceBytes>,
    /// Thread pool for image decoding. This is shared with other [`ImageCache`]s in the
    /// same process.
    thread_pool: Arc<ThreadPool>,
    /// Sanderling: the inline `<svg>` elements of the page.
    inline_svgs: Arc<InlineSvgs>,
    /// The options for usvg. Contains a fontdb::Database and fontresolver.
    usvg_options: Arc<usvg::Options<'static>>,
    /// A font resolve used for resolving fonts when rasterizing SVGs.
    ///
    /// This is only used inside `usvg::Options` but is here so we can measure it.
    usvg_font_resolver: Arc<dyn FontResolver>,
}

impl ImageCache for ImageCacheImpl {
    fn memory_reports(&self, prefix: &str, ops: &mut MallocSizeOfOps) -> Vec<Report> {
        let store_size = self.store.lock().size_of(ops);
        let fontdb_size = self.usvg_options.conditional_size_of(ops);
        let broken_image_size = self.broken_image_icon_data.conditional_size_of(ops);
        let svg_id_map = self.svg_id_image_id_map.conditional_size_of(ops);
        let svg_font_resolver = self.usvg_font_resolver.size_of(ops);
        vec![
            Report {
                path: path![prefix, "image-cache", "cache"],
                kind: ReportKind::ExplicitSystemHeapSize,
                size: store_size,
            },
            Report {
                path: path![prefix, "image-cache", "svg_id_map"],
                kind: ReportKind::ExplicitSystemHeapSize,
                size: svg_id_map,
            },
            Report {
                path: path![prefix, "image-cache", "broken_image_icon"],
                kind: ReportKind::ExplicitSystemHeapSize,
                size: broken_image_size,
            },
            Report {
                path: path![prefix, "image-cache", "svg_font_resolver"],
                kind: ReportKind::ExplicitSystemHeapSize,
                size: svg_font_resolver,
            },
            Report {
                path: path![prefix, "image-cache", "usvg_options"],
                kind: ReportKind::ExplicitSystemHeapSize,
                size: fontdb_size,
            },
        ]
    }

    #[cfg(feature = "test-util")]
    fn number_of_rasterize_tasks(&self) -> usize {
        self.store.lock().number_of_rasterize_tasks()
    }

    fn get_image_key(&self) -> Option<WebRenderImageKey> {
        let mut store = self.store.lock();
        if let KeyCacheState::Ready(ref mut cache) = store.key_cache.cache {
            if let Some(image_key) = cache.pop() {
                return Some(image_key);
            }

            store.fetch_more_image_keys();
        }

        store
            .paint_api
            .generate_image_key_blocking(store.webview_id)
    }

    fn get_image(
        &self,
        url: ServoUrl,
        origin: ImmutableOrigin,
        cors_setting: Option<CorsSettings>,
    ) -> Option<Image> {
        let store = self.store.lock();
        let result = store.get_completed_image_if_available(url, origin, cors_setting);
        match result {
            Some(Ok((img, _))) => Some(img),
            _ => None,
        }
    }

    fn get_cached_image_status(
        &self,
        url: ServoUrl,
        origin: &ImmutableOrigin,
        cors_setting: Option<CorsSettings>,
    ) -> ImageCacheResult {
        let mut store = self.store.lock();
        if let Some(result) =
            store.get_completed_image_if_available(url.clone(), origin.clone(), cors_setting)
        {
            match result {
                Ok((image, image_url)) => {
                    debug!("{} is available", url);
                    return ImageCacheResult::Available(ImageOrMetadataAvailable::ImageAvailable {
                        image,
                        url: image_url,
                    });
                },
                Err(()) => {
                    debug!("{} is not available", url);
                    return ImageCacheResult::FailedToLoadOrDecode;
                },
            }
        }

        let result = store
            .pending_loads
            .get_cached(url.clone(), origin, cors_setting);
        match result {
            CacheResult::Hit(key, pl) => match (&pl.result, &pl.metadata) {
                (&Some(Ok(_)), _) => ImageCacheResult::Pending(key),
                (&None, Some(meta)) => {
                    debug!("Metadata available for {} ({:?})", url, key);
                    ImageCacheResult::Available(ImageOrMetadataAvailable::MetadataAvailable(
                        *meta, key,
                    ))
                },
                (&Some(Err(_)), _) | (&None, &None) => {
                    debug!("{} ({:?}) is still pending", url, key);
                    ImageCacheResult::Pending(key)
                },
            },
            CacheResult::Miss(Some((key, _pl))) => {
                debug!("Should be requesting {} ({:?})", url, key);
                // Changed for Sanderling: have the keys ready when the image arrives.
                if matches!(&store.key_cache.cache, KeyCacheState::Ready(keys) if keys.is_empty()) {
                    store.fetch_more_image_keys();
                }
                ImageCacheResult::ReadyForRequest(key)
            },
            CacheResult::Miss(None) => {
                debug!("Couldn't find an entry for {}", url);
                ImageCacheResult::FailedToLoadOrDecode
            },
        }
    }

    fn add_rasterization_complete_listener(
        &self,
        pipeline_id: PipelineId,
        image_id: PendingImageId,
        requested_size: DeviceIntSize,
        callback: ImageCacheResponseCallback,
    ) {
        {
            let mut store = self.store.lock();
            let key = (image_id, requested_size);
            if !store.vector_images.contains_key(&image_id) {
                warn!("Unknown image requested for rasterization for key {key:?}");
                return;
            };

            let Some(task) = store.rasterized_vector_images.get_mut(&key) else {
                warn!("Image rasterization task not found in the cache for key {key:?}");
                return;
            };

            // If `result` is `None`, the task is still pending.
            if task.result.is_none() {
                task.listeners.push((pipeline_id, callback));
                return;
            }
        }

        callback(ImageCacheResponseMessage::VectorImageRasterizationComplete(
            RasterizationCompleteResponse {
                pipeline_id,
                image_id,
                requested_size,
            },
        ));
    }

    fn rasterize_vector_image(
        &self,
        image_id: PendingImageId,
        requested_size: DeviceIntSize,
        scale: f32,
        svg_id: Option<Uuid>,
    ) -> RasterizationResult {
        let mut store = self.store.lock();
        let Some(mut vector_image) = store.vector_images.get(&image_id).cloned() else {
            warn!("Unknown image id {image_id:?} requested for rasterization");
            return RasterizationResult::InvalidSvgParameters;
        };

        // This early return relies on the fact that the result of image rasterization cannot
        // ever be `None`. If that were the case we would need to check whether the entry
        // in the `HashMap` was `Occupied` or not.
        let entry = store
            .rasterized_vector_images
            .entry((image_id, requested_size))
            .or_default();
        if let Some(result) = entry.result.as_ref() {
            return RasterizationResult::Image(result.clone());
        }

        if let Some(svg_id) = svg_id &&
            let Some(old_mapped_image_id) =
                self.svg_id_image_id_map.lock().insert(svg_id, image_id) &&
            old_mapped_image_id != image_id
        {
            store.vector_images.remove(&old_mapped_image_id);
            store
                .rasterized_vector_images
                .remove(&(old_mapped_image_id, requested_size));
            store
                .svg_rasterization_task_store
                .remove_all_for_id(old_mapped_image_id);
        }

        // Sanderling: a drawing without an aspect ratio takes the size that it is shown in.
        if let Some(flexible) = &vector_image.flexible &&
            let Some(tree) = flexible.tree(
                requested_size.width as f32 / scale,
                requested_size.height as f32 / scale,
            )
        {
            vector_image.svg_tree = Arc::new(tree);
        }

        let natural_size = vector_image.svg_tree.size().to_int_size();
        let natural_tinyskia_size = {
            let width = natural_size.width().min(MAX_SVG_PIXMAP_DIMENSION);
            let height = natural_size.height().min(MAX_SVG_PIXMAP_DIMENSION);
            tiny_skia::IntSize::from_wh(width, height)
        };
        let tinyskia_requested_size = {
            let width = requested_size
                .width
                .try_into()
                .unwrap_or(0)
                .min(MAX_SVG_PIXMAP_DIMENSION);
            let height = requested_size
                .height
                .try_into()
                .unwrap_or(0)
                .min(MAX_SVG_PIXMAP_DIMENSION);
            tiny_skia::IntSize::from_wh(width, height).or(natural_tinyskia_size)
        };
        let Some(tinyskia_requested_size) = tinyskia_requested_size else {
            debug!(
                "Asked for requested size {:?} which has zero size, and natural size {:?} has zero dimension. Not returning image",
                requested_size, natural_size
            );
            return RasterizationResult::InvalidSvgParameters;
        };

        if natural_tinyskia_size.is_none() {
            debug!("SVG natural size has zero dimension. Not returning image");
            return RasterizationResult::InvalidSvgParameters;
        }

        if store
            .svg_rasterization_task_store
            .is_or_set_being_rasterized(image_id, requested_size)
        {
            return RasterizationResult::PendingRasterization;
        }

        let is_quick = is_quick_to_draw(&vector_image.svg_tree, requested_size);
        let shared_store = self.store.clone();
        let rasterize = move || {
            let to = (
                tinyskia_requested_size.width() as f32,
                tinyskia_requested_size.height() as f32,
            );
            // Sanderling: a drawing keeps its shape in a box of another shape, unless its file says
            // otherwise. Drawings in the page itself were already made for their box.
            let kept = vector_image
                .view_box
                .filter(|_| svg_id.is_none() && vector_image.flexible.is_none())
                .and_then(|view_box| {
                    // The size that was asked for, which may be larger than a picture can be.
                    let asked = (requested_size.width as f32, requested_size.height as f32);
                    let size = vector_image.svg_tree.size();
                    let (width, height) = (size.width(), size.height());
                    // The box is a whole number of pixels, so it is never exactly of its shape.
                    let differs = (asked.0 / width * height - asked.1).abs() > 1. &&
                        (asked.1 / height * width - asked.0).abs() > 1.;
                    let transform = differs.then(|| view_box.transform((width, height), asked))??;
                    Some(transform.post_scale(to.0 / asked.0, to.1 / asked.1))
                });
            let transform = kept.unwrap_or_else(|| {
                tiny_skia::Transform::from_scale(
                    to.0 / natural_size.width() as f32,
                    to.1 / natural_size.height() as f32,
                )
            });
            let mut pixmap = tiny_skia::Pixmap::new(
                tinyskia_requested_size.width(),
                tinyskia_requested_size.height(),
            )
            .unwrap();

            // Some SVG documents, primarily ones created by fuzzers, can cause resvg to fail
            // assertions and panic. We catch any panics in `resvg::render` here so that we don't
            // crash the whole engine for such cases. In case of a panic, the completion listeners
            // added for this request will never get called.
            //
            // We also need to set `SUPPRESS_ABORT_IN_PANIC_HOOK` for the duration of the call
            // because servoshell registers a custom hook that intercepts the panic and crashes
            // the process when run in hard_fail mode.
            //
            // `AssertUnwindSafe` should be safe here since we will remove the `vector_image`
            // from `store.vector_images` and won't use it again. This assumes `resvg::render`
            // doesn't use internal global state that could become invalid after the panic.
            SUPPRESS_ABORT_IN_PANIC_HOOK.set(true);
            let resvg_result = std::panic::catch_unwind(AssertUnwindSafe(|| {
                resvg::render(&vector_image.svg_tree, transform, &mut pixmap.as_mut());

                let bytes = pixmap.take();
                let frame = ImageFrame {
                    delay: None,
                    byte_range: 0..bytes.len(),
                    width: tinyskia_requested_size.width(),
                    height: tinyskia_requested_size.height(),
                };

                RasterImage {
                    metadata: ImageMetadata {
                        width: tinyskia_requested_size.width(),
                        height: tinyskia_requested_size.height(),
                    },
                    format: PixelFormat::RGBA8,
                    frames: vec![frame],
                    bytes: bytes.into(),
                    id: None,
                    cors_status: vector_image.cors_status,
                    load_time: None,
                    is_opaque: false,
                    loop_count: None,
                }
            }));
            SUPPRESS_ABORT_IN_PANIC_HOOK.set(false);

            match resvg_result {
                Ok(rasterized_image) => {
                    let mut store = shared_store.lock();
                    store.load_image_with_keycache(PendingKey::Svg((
                        image_id,
                        rasterized_image,
                        requested_size,
                    )));
                },
                Err(_) => {
                    warn!("resvg panicked while rasterizing SVG image {image_id:?} at {requested_size:?}");
                    let mut store = shared_store.lock();
                    // Clean up data for this rasterization request.
                    store
                        .svg_rasterization_task_store
                        .remove_being_rasterized(image_id, requested_size);
                    store
                        .rasterized_vector_images
                        .remove(&(image_id, requested_size));

                    // Remove the `image_id` from `vector_images` so the check at the top of this
                    // method will fail for subsequent calls and won't trigger rasterization
                    // again. Note, however, this means subsequent rasterization requests for
                    // a different `requested_size` will also fail, but the panics in resvg so far
                    // seem indepenent of the size, so this should be good enough.
                    store.vector_images.remove(&image_id);
                },
            }
        };

        // Changed for Sanderling: a logo or an icon takes less time than the layout which would
        // show it later. That one had to wait until the scripts of the page paused twice more.
        if is_quick {
            drop(store);
            rasterize();
            return match self
                .store
                .lock()
                .rasterized_vector_images
                .get(&(image_id, requested_size))
                .map(|task| task.result.clone())
            {
                Some(Some(image)) => RasterizationResult::Image(image),
                // It has no key yet.
                Some(None) => RasterizationResult::PendingRasterization,
                None => RasterizationResult::InvalidSvgParameters,
            };
        }

        self.thread_pool.spawn(rasterize);
        RasterizationResult::PendingRasterization
    }

    /// Add a new listener for the given pending image id. If the image is already present,
    /// the responder will still receive the expected response.
    fn add_listener(&self, listener: ImageLoadListener) {
        let mut store = self.store.lock();
        self.add_listener_with_store(&mut store, listener);
    }

    fn evict_completed_image(
        &self,
        url: &ServoUrl,
        origin: &ImmutableOrigin,
        cors_setting: &Option<CorsSettings>,
    ) {
        let mut store = self.store.lock();
        store.remove_loaded_image(url, origin, cors_setting);
    }

    fn evict_rasterized_image(&self, svg_id: &Uuid) {
        let mut store = self.store.lock();
        if let Some(mapped_image_id) = self.svg_id_image_id_map.lock().remove(svg_id) {
            store.pending_loads.remove(&mapped_image_id);
            store.vector_images.remove(&mapped_image_id);
            let images_to_remove = store
                .rasterized_vector_images
                .keys()
                .filter(|(id, _size)| *id == mapped_image_id)
                .cloned()
                .collect::<Vec<_>>();
            for (id, requested_size) in images_to_remove {
                store.remove_rasterized_vector_image(&id, &requested_size);
            }
        }
    }

    /// Inform the image cache about a response for a pending request.
    fn notify_pending_response(&self, id: PendingImageId, action: FetchResponseMsg) {
        match (action, id) {
            (FetchResponseMsg::ProcessRequestBody(..), _) |
            (FetchResponseMsg::ProcessCspViolations(..), _) => (),
            (FetchResponseMsg::ProcessResponse(_, response), _) => {
                debug!("Received {:?} for {:?}", response.as_ref().map(|_| ()), id);
                let mut store = self.store.lock();
                if let Some(pending_load) = store.pending_loads.get_by_key_mut(&id) {
                    let (cors_status, metadata): (_, Option<Metadata>) = match response {
                        Ok(fetch_metadata) => {
                            (fetch_metadata.cors_status(), Some(fetch_metadata.into()))
                        },
                        Err(_) => (CorsStatus::Unsafe, None),
                    };
                    let (final_url, content_type) = metadata.map_or((None, None), |metadata| {
                        (
                            Some(metadata.final_url),
                            metadata
                                .content_type
                                .map(|content_type| content_type.into_inner().into()),
                        )
                    });
                    pending_load.final_url = final_url;
                    pending_load.content_type = content_type;
                    pending_load.cors_status = cors_status;
                } else {
                    debug!("Pending load for id {:?} already evicted from cache", id);
                }
            },
            (FetchResponseMsg::ProcessResponseChunk(_, data), _) => {
                debug!("Got some data for {:?}", id);
                let mut store = self.store.lock();
                if let Some(pending_load) = store.pending_loads.get_by_key_mut(&id) {
                    pending_load.bytes.extend_from_slice(&data);

                    // jmr0 TODO: possibly move to another task?
                    if pending_load.metadata.is_none() {
                        let mut reader = std::io::Cursor::new(pending_load.bytes.as_slice());
                        if let Ok(info) = imsz_from_reader(&mut reader) {
                            let img_metadata = ImageMetadata {
                                width: info.width as u32,
                                height: info.height as u32,
                            };
                            for listener in &pending_load.listeners {
                                listener.respond(ImageResponse::MetadataLoaded(img_metadata));
                            }
                            pending_load.metadata = Some(img_metadata);
                        }
                    }
                } else {
                    debug!("Pending load for id {:?} already evicted from cache", id);
                }
            },
            (FetchResponseMsg::ProcessResponseEOF(_, result, timing), key) => {
                debug!("Received EOF for {:?}", key);
                match result {
                    Ok(_) => {
                        let (bytes, url, cors_status, content_type) = {
                            let mut store = self.store.lock();
                            if let Some(pending_load) = store.pending_loads.get_by_key_mut(&id) {
                                pending_load.result = Some(Ok(()));
                                pending_load.response_end = Some(
                                    timing.response_end.unwrap_or_else(CrossProcessInstant::now),
                                );
                                debug!("Async decoding {} ({:?})", pending_load.url, key);
                                (
                                    pending_load.bytes.mark_complete(),
                                    pending_load.url.clone(),
                                    pending_load.cors_status,
                                    pending_load.content_type.clone(),
                                )
                            } else {
                                debug!("Pending load for id {:?} already evicted from cache", id);
                                return;
                            }
                        };

                        let local_store = self.store.clone();
                        let usvg_options = self.usvg_options.clone();
                        self.thread_pool.spawn(move || {
                            let msg = decode_bytes_sync(
                                key,
                                &bytes,
                                url.as_url().fragment(),
                                cors_status,
                                content_type,
                                usvg_options,
                            );
                            local_store.lock().handle_decoder(msg);
                        });
                    },
                    Err(error) => {
                        debug!("Processing error for {key:?}: {error:?}");
                        let mut store = self.store.lock();
                        store.complete_load(id, LoadResult::FailedToLoadOrDecode)
                    },
                }
            },
            (FetchResponseMsg::ProcessContentLength(_response_id, size), _key) => {
                let mut store = self.store.lock();
                if let Some(pending_load) = store.pending_loads.get_by_key_mut(&id) {
                    pending_load.bytes.set_capacity(size);
                }
            },
        }
    }

    /// This method does not block
    fn dispatch_fill_key_cache_with_batch_of_keys(&self, image_keys: Vec<WebRenderImageKey>) {
        // This is safe to do because of the following reason.
        // The only way this can be in a unwelcome state is the following chain of events
        // dispatch_fill_key -> get_image_key -> fetch_image_keys -> insert_keys_and_load_images.
        // However, we ignore all calls for this when the state is set to processing. Returning
        // the state to anything else enforces that we have the exclusive write access to the KeyCache.
        self.store.lock().key_cache.cache = KeyCacheState::Processing;

        let store = self.store.clone();
        self.thread_pool.spawn(move || {
            store.lock().insert_keys_and_load_images(image_keys);
        });
    }

    fn release_unused_images(&self) {
        self.store.lock().release_unused_images();
    }

    fn clear(&self) {
        self.store.lock().clear();
        *self.svg_id_image_id_map.lock() = Default::default();
        self.inline_svgs.clear();
    }

    fn update_inline_svgs(
        &self,
        sources: Vec<InlineSvgSource>,
        epoch: Option<Epoch>,
    ) -> Vec<InlineSvgUpdate> {
        InlineSvgs::update(&self.inline_svgs, sources, epoch)
    }

    fn can_draw_inline_svg_later(&self, id: &Uuid) -> bool {
        self.inline_svgs.can_draw_later(id)
    }

    fn inline_svg_image(&self, id: &Uuid, svg_box: InlineSvgBox) -> Option<InlineSvgImage> {
        self.inline_svgs.image(id, svg_box)
    }

    fn draw_vector_image(
        &self,
        image_id: PendingImageId,
        box_size: (f32, f32),
        size: DeviceIntSize,
    ) -> Option<Vec<u8>> {
        if box_size.0 <= 0. || box_size.1 <= 0. {
            return None;
        }
        let mut vector_image = self.store.lock().vector_images.get(&image_id).cloned()?;
        if let Some(flexible) = &vector_image.flexible &&
            let Some(tree) = flexible.tree(box_size.0, box_size.1)
        {
            vector_image.svg_tree = Arc::new(tree);
        }
        let natural = vector_image.svg_tree.size();
        let natural = (natural.width(), natural.height());
        // As in `rasterize_vector_image`: a drawing keeps its shape in a box of another shape.
        let transform = vector_image
            .view_box
            .filter(|_| {
                vector_image.flexible.is_none() &&
                    (box_size.0 / natural.0 * natural.1 - box_size.1).abs() > 0.01
            })
            .and_then(|view_box| view_box.transform(natural, box_size))
            .unwrap_or_else(|| {
                tiny_skia::Transform::from_scale(box_size.0 / natural.0, box_size.1 / natural.1)
            })
            .post_scale(
                size.width as f32 / box_size.0,
                size.height as f32 / box_size.1,
            );
        let mut pixmap = tiny_skia::Pixmap::new(
            size.width.try_into().ok()?,
            size.height.try_into().ok()?,
        )?;
        SUPPRESS_ABORT_IN_PANIC_HOOK.set(true);
        let drawn = std::panic::catch_unwind(AssertUnwindSafe(|| {
            resvg::render(&vector_image.svg_tree, transform, &mut pixmap.as_mut());
            pixmap.take()
        }));
        SUPPRESS_ABORT_IN_PANIC_HOOK.set(false);
        drawn.ok()
    }

    fn inline_svg_options(&self) -> Arc<usvg::Options<'static>> {
        self.inline_svgs.options()
    }

    fn add_inline_svg_picture(&self, picture: &Arc<Vec<u8>>) -> Option<String> {
        self.inline_svgs.add_picture(picture)
    }

    fn remove_inline_svg(&self, id: &Uuid) {
        self.inline_svgs.remove(id);
    }

    fn get_broken_image_icon(&self) -> Option<Arc<RasterImage>> {
        let store = self.store.lock();
        store
            .broken_image_icon_image
            .get_or_init(|| {
                let mut image = load_from_memory(
                    self.broken_image_icon_data.as_ref().as_ref(),
                    CorsStatus::Unsafe,
                )
                .or_else(|| load_from_memory(FALLBACK_RIPPY, CorsStatus::Unsafe))?;
                let image_key = store
                    .paint_api
                    .generate_image_key_blocking(store.webview_id)
                    .expect("Could not generate image key for broken image icon");
                set_webrender_image_key(&store.paint_api, &mut image, image_key);
                Some(Arc::new(image))
            })
            .clone()
    }
}

impl ImageCacheStore {
    /// Clear the image cache.
    // Webrender currently does not care about keys that are loaded but do not have an image attached to it.
    fn clear(&mut self) {
        let deletions: smallvec::SmallVec<_> = self
            .completed_loads
            .values()
            .filter_map(|load| match &load.image_response {
                ImageResponse::Loaded(Image::Raster(image), _) => {
                    image.id.map(ImageUpdate::DeleteImage)
                },
                _ => None,
            })
            .chain(
                self.rasterized_vector_images
                    .values()
                    .filter_map(|task| task.result.as_ref()?.id.map(ImageUpdate::DeleteImage)),
            )
            .chain(
                self.broken_image_icon_image
                    .get()
                    .and_then(|icon| icon.as_ref())
                    .and_then(|icon| icon.id)
                    .map(ImageUpdate::DeleteImage),
            )
            .collect();
        if !deletions.is_empty() {
            self.paint_api
                .update_images(self.webview_id.into(), deletions);
        }
        // Clear these fields, since `clear()` will be called multiple times,
        // explicitly on pipeline close, and again on Drop (as a safeguard,
        // since we could forget to explicitly clear).
        self.completed_loads = Default::default();
        self.vector_images = Default::default();
        self.rasterized_vector_images = Default::default();
        self.svg_rasterization_task_store = Default::default();
        self.pending_loads = Default::default();
        self.key_cache = Default::default();

        let _ = self.broken_image_icon_image.take();
    }
}

impl Drop for ImageCacheStore {
    fn drop(&mut self) {
        self.clear();
    }
}

impl ImageCacheImpl {
    /// Require self.store.lock() before calling.
    fn add_listener_with_store(&self, store: &mut ImageCacheStore, listener: ImageLoadListener) {
        let id = listener.id;
        if let Some(load) = store.pending_loads.get_by_key_mut(&id) {
            if let Some(ref metadata) = load.metadata {
                listener.respond(ImageResponse::MetadataLoaded(*metadata));
            }
            load.add_listener(listener);
            return;
        }
        if let Some(load) = store.completed_loads.values().find(|l| l.id == id) {
            listener.respond(load.image_response.clone());
            return;
        }
        warn!("Couldn't find cached entry for listener {:?}", id);
    }
}
