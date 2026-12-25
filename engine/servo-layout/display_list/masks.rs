/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: `mask-image` and the other properties of masks, and `background-clip: text`.
//!
//! WebRender can clip a stacking context with an image, so each mask is drawn into one here, as
//! large as the box on the screen. This is done on the processor. Most masks are icons, and larger
//! ones are mostly gradients, which are quick to draw. The result is kept for as long as a display
//! list uses it, so that only masks that change are drawn again.

use std::sync::Arc;

use app_units::Au;
use fonts::{FontRef, PathSink};
use malloc_size_of_derive::MallocSizeOf;
use paint_api::{CrossProcessPaintApi, SerializableImageData};
use pixels::{PixelFormat, RasterImage};
use servo_base::generic_channel::GenericSharedMemory;
use smallvec::{SmallVec, smallvec};
use style::computed_values::visibility::T as Visibility;
use style::properties::longhands::background_clip::single_value::computed_value::T as Clip;
use style::properties::longhands::background_origin::single_value::computed_value::T as Origin;
use style::values::computed::Image;
use style::values::computed::url::ComputedUrl;
use style::values::specified::svg::{MaskComposite, MaskMode};
use tiny_skia::{Mask, PathBuilder, Transform};
use webrender_api::units::{DeviceIntSize, LayoutPoint, LayoutRect, LayoutVector2D};
use webrender_api::{
    ClipChainId, ClipId, ClipMode, ColorF, ComplexClipRegion, ExtendMode, FillRule, GlyphInstance,
    ImageDescriptor, ImageDescriptorFlags, ImageFormat, ImageKey, ImageMask, SpatialId,
};

use super::background::{TileProperties, Tiles, get_cyclic, layout_tiles};
use super::gradient::{self, GradientShape, SizedGradient};
use super::{BuilderForBoxFragment, DisplayListBuilder, TraversalState, collect_glyphs, rgba};
use crate::context::{ResolveImageError, ResolvedImage};
use crate::fragment_tree::{BoxFragment, Fragment, Tag};
use crate::geom::PhysicalPoint;
use crate::replaced::NaturalSizes;

/// The largest width and height of a mask in pixels. Larger ones are stretched, which does not show
/// in gradients.
const MAX_SIZE: f32 = 2048.;

/// The same for text that a background shows through.
const MAX_TEXT_SIZE: f32 = 8192.;

/// How many pixels of the image each change in a gradient spreads over at least. Up to there, the
/// image is made smaller and WebRender stretches it.
const MIN_RAMP: f32 = 16.;

/// The most pixels of the screen, across and down, that one pixel of such an image stands for.
const MAX_REDUCTION: f32 = 8.;

/// The number of steps in which the colors of a gradient are looked up.
const GRADIENT_STEPS: usize = 2048;

/// A box that has a mask, with the origin of its containing block.
#[derive(Clone, MallocSizeOf)]
pub(crate) struct MaskedBox {
    #[ignore_malloc_size_of = "Measured in the fragment tree"]
    fragment: Arc<BoxFragment>,
    containing_block_origin: PhysicalPoint<Au>,
}

impl MaskedBox {
    pub(super) fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.fragment, &other.fragment) &&
            self.containing_block_origin == other.containing_block_origin
    }

    pub(super) fn new(
        fragment: Arc<BoxFragment>,
        containing_block_origin: PhysicalPoint<Au>,
    ) -> Self {
        Self {
            fragment,
            containing_block_origin,
        }
    }
}

/// One of the images in a mask.
#[derive(Clone, PartialEq)]
struct Layer {
    /// Without a picture, the layer hides everything.
    picture: Option<LayerPicture>,
    composite: MaskComposite,
}

/// All places are relative to the box that the mask covers.
#[derive(Clone, PartialEq)]
struct LayerPicture {
    source: Source,
    /// Whether light places are let through, rather than opaque ones.
    by_luminance: bool,
    clip: LayoutRect,
    tiles: Tiles,
}

#[derive(Clone)]
enum Source {
    Color(ColorF),
    Gradient(SizedGradient),
    Image(Arc<RasterImage>),
}

impl PartialEq for Source {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Source::Color(one), Source::Color(other)) => one == other,
            (Source::Gradient(one), Source::Gradient(other)) => one == other,
            (Source::Image(one), Source::Image(other)) => {
                std::ptr::eq(&*one.bytes, &*other.bytes)
            },
            _ => false,
        }
    }
}

/// What a mask is drawn from.
#[derive(PartialEq)]
enum Content {
    Layers(SmallVec<[Layer; 1]>),
    /// The text of a box with `background-clip: text`.
    Text(Vec<TextRun>),
}

/// Glyphs of one font. Their places are in pixels of the image.
#[derive(PartialEq)]
struct TextRun {
    font: FontRef,
    glyphs: Vec<GlyphInstance>,
}

/// A mask that is drawn already.
struct DrawnMask {
    size: DeviceIntSize,
    content: Content,
    key: ImageKey,
    /// The boxes that use it in the display list that is being built, and in the one before.
    users: Vec<Tag>,
    previous_users: Vec<Tag>,
}

/// All masks of a document.
pub(crate) struct Masks {
    paint_api: CrossProcessPaintApi,
    drawn: Vec<DrawnMask>,
}

impl Masks {
    pub(crate) fn new(paint_api: CrossProcessPaintApi) -> Self {
        Self {
            paint_api,
            drawn: Vec::new(),
        }
    }

    /// Forgets the masks that were not in the last display list. It has to be sent before.
    pub(crate) fn remove_unused(&mut self) {
        let paint_api = &self.paint_api;
        self.drawn.retain_mut(|mask| {
            let is_used = !mask.users.is_empty();
            if !is_used {
                paint_api.delete_image(mask.key);
            }
            mask.previous_users = std::mem::take(&mut mask.users);
            is_used
        });
    }
}

impl Drop for Masks {
    fn drop(&mut self) {
        for mask in &self.drawn {
            self.paint_api.delete_image(mask.key);
        }
    }
}

/// What came of the images of a mask.
enum Layers {
    /// There is nothing that this could draw, so the box is shown as it is.
    Unsupported,
    /// An image is still on its way, or being drawn.
    Pending,
    Ready(SmallVec<[Layer; 1]>),
}

/// Whether an address means an element such as `<mask>`, and not a file. Computed addresses do not
/// say that they were only `#name`, so this takes it from what is before the name.
fn names_element(url: &ComputedUrl) -> bool {
    url.url().is_some_and(|url| {
        url.fragment().is_some_and(|name| !name.is_empty()) &&
            matches!(url.scheme(), "http" | "https" | "file") &&
            !url.path().ends_with(".svg")
    })
}

impl DisplayListBuilder<'_> {
    /// Defines the clips that do what the mask of a box asks for.
    pub(super) fn define_mask_clips(
        &mut self,
        masked_box: &MaskedBox,
        spatial_id: SpatialId,
    ) -> SmallVec<[ClipId; 2]> {
        let fragment = &masked_box.fragment.with_style();
        let shape = BuilderForBoxFragment::new(fragment, masked_box.containing_block_origin);
        let border_rect = shape.border_rect;
        let Some(tag) = fragment.base.tag else {
            return smallvec![];
        };
        let scale = self.device_pixel_ratio.get();
        let size = (border_rect.size() * scale).ceil();
        let nothing = LayoutRect::from_origin_and_size(border_rect.min, Default::default());
        if size.is_empty() {
            return smallvec![self.wr().define_clip_rect(spatial_id, nothing)];
        }
        let size = DeviceIntSize::new(
            size.width.min(MAX_SIZE) as i32,
            size.height.min(MAX_SIZE) as i32,
        );

        let key = match self.mask_layers(&shape, tag) {
            Layers::Unsupported => return smallvec![],
            // Rather the mask from before than a flash of nothing.
            Layers::Pending => self
                .masks
                .drawn
                .iter_mut()
                .find(|mask| mask.previous_users.contains(&tag))
                .map(|mask| {
                    mask.users.push(tag);
                    mask.key
                }),
            Layers::Ready(layers) if layers.iter().all(|layer| layer.picture.is_none()) => None,
            Layers::Ready(layers) => {
                let reduction = reduction_of(&layers, border_rect, scale);
                let size = (size.to_f32() / reduction).ceil().to_i32();
                self.draw_mask(size, border_rect, layers, tag)
            },
        };
        let Some(image) = key else {
            return smallvec![self.wr().define_clip_rect(spatial_id, nothing)];
        };
        let mask = ImageMask {
            image,
            rect: border_rect,
        };
        let mut clips =
            smallvec![
                self.wr()
                    .define_clip_image_mask(spatial_id, mask, &[], FillRule::Nonzero)
            ];
        // The mask ends at the edge of the box that `mask-clip` names, which may be round. This
        // takes the most usual case, that of the border.
        let radii = shape.border_radius();
        let clip_boxes = &fragment.style().get_svg().mask_clip.0;
        if !radii.is_zero() && clip_boxes.iter().all(|clip| *clip == Clip::BorderBox) {
            clips.push(self.wr().define_clip_rounded_rect(
                spatial_id,
                ComplexClipRegion {
                    rect: border_rect,
                    radii,
                    mode: ClipMode::Clip,
                },
            ));
        }
        clips
    }

    fn mask_layers(&self, shape: &BuilderForBoxFragment, tag: Tag) -> Layers {
        let style = shape.fragment.style();
        let properties = style.get_svg();
        let origin = shape.border_rect.min.to_vector();
        let scale = self.device_pixel_ratio.get();
        let mut layers = SmallVec::new();
        let mut is_pending = false;
        for (index, image) in properties.mask_image.0.iter().enumerate() {
            // TODO: Support the element `<mask>`.
            if let Image::Url(url) = image &&
                names_element(url)
            {
                return Layers::Unsupported;
            }
            let composite = *get_cyclic(&properties.mask_composite.0, index);
            let empty = Layer {
                picture: None,
                composite,
            };
            let image = match self.image_resolver.resolve_image(Some(tag.node), image) {
                Ok(image) => image,
                Err(ResolveImageError::ImagePending | ResolveImageError::OnlyMetadata) => {
                    is_pending = true;
                    continue;
                },
                Err(ResolveImageError::NotImplementedYet) => return Layers::Unsupported,
                Err(_) => {
                    layers.push(empty);
                    continue;
                },
            };
            let clip = match get_cyclic(&properties.mask_clip.0, index) {
                Clip::ContentBox => *shape.content_rect(),
                Clip::PaddingBox => *shape.padding_rect(),
                _ => shape.border_rect,
            };
            let positioning_area = match get_cyclic(&properties.mask_origin.0, index) {
                Origin::ContentBox => *shape.content_rect(),
                Origin::PaddingBox => *shape.padding_rect(),
                Origin::BorderBox => shape.border_rect,
            };
            let natural_sizes = match &image {
                ResolvedImage::Image { image, size, .. } => {
                    NaturalSizes::of_image(image, size.width, size.height)
                },
                _ => NaturalSizes::empty(),
            };
            let tiles = layout_tiles(
                TileProperties {
                    size: get_cyclic(&properties.mask_size.0, index),
                    repeat: get_cyclic(&properties.mask_repeat.0, index),
                    position_x: get_cyclic(&properties.mask_position_x.0, index),
                    position_y: get_cyclic(&properties.mask_position_y.0, index),
                },
                clip.translate(-origin),
                positioning_area.translate(-origin),
                natural_sizes,
            );
            let Some(tiles) = tiles else {
                layers.push(empty);
                continue;
            };
            let source = match image {
                ResolvedImage::Color(color) => Source::Color(rgba(style.resolve_color(color))),
                ResolvedImage::Gradient(gradient) => {
                    Source::Gradient(gradient::resolve(style, gradient, tiles.tile_size))
                },
                ResolvedImage::Image { image, .. } => {
                    let image = match image.as_raster_image() {
                        Some(image) => Some(image),
                        None => {
                            let size = (tiles.tile_size * scale).ceil().to_i32().cast_unit();
                            self.image_resolver.raster_image_from_cached_image(
                                &image,
                                size,
                                Some(tag.node),
                            )
                        },
                    };
                    let Some(image) = image else {
                        is_pending = true;
                        continue;
                    };
                    Source::Image(image)
                },
            };
            let by_luminance = *get_cyclic(&properties.mask_mode.0, index) == MaskMode::Luminance;
            layers.push(Layer {
                picture: Some(LayerPicture {
                    source,
                    by_luminance,
                    clip: clip.translate(-origin),
                    tiles,
                }),
                composite,
            });
        }
        if is_pending {
            Layers::Pending
        } else {
            Layers::Ready(layers)
        }
    }

    /// Draws a mask, unless there is one like it already.
    fn draw_mask(
        &mut self,
        size: DeviceIntSize,
        rect: LayoutRect,
        layers: SmallVec<[Layer; 1]>,
        tag: Tag,
    ) -> Option<ImageKey> {
        self.draw_mask_content(size, Content::Layers(layers), tag, |content| {
            let (width, height) = (size.width as usize, size.height as usize);
            let step = LayoutVector2D::new(
                rect.width() / size.width as f32,
                rect.height() / size.height as f32,
            );
            match content {
                Content::Layers(layers) => combine(layers, width, height, step),
                Content::Text(_) => unreachable!("These are layers"),
            }
        })
    }

    fn draw_mask_content(
        &mut self,
        size: DeviceIntSize,
        content: Content,
        tag: Tag,
        draw: impl FnOnce(&Content) -> Vec<u8>,
    ) -> Option<ImageKey> {
        let same = |mask: &&mut DrawnMask| mask.size == size && mask.content == content;
        if let Some(mask) = self.masks.drawn.iter_mut().find(same) {
            mask.users.push(tag);
            return Some(mask.key);
        }

        // WebRender multiplies all four channels of what is masked by those of the image.
        let pixels = draw(&content)
            .into_iter()
            .flat_map(|value| [value; 4])
            .collect();
        let key = self.image_resolver.image_cache.get_image_key()?;
        self.masks.paint_api.add_image(
            key,
            ImageDescriptor {
                format: ImageFormat::BGRA8,
                size,
                stride: None,
                offset: 0,
                flags: ImageDescriptorFlags::empty(),
            },
            SerializableImageData::Raw(GenericSharedMemory::from_vec(pixels)),
            false,
        );
        self.masks.drawn.push(DrawnMask {
            size,
            content,
            key,
            users: vec![tag],
            previous_users: Vec::new(),
        });
        Some(key)
    }

    /// The clip for `background-clip: text`: the shapes of the glyphs in the box.
    pub(super) fn text_clip(
        &mut self,
        shape: &BuilderForBoxFragment,
        state: &TraversalState,
    ) -> Option<ClipChainId> {
        let spatial_id = self.spatial_id(state.spatial_id);
        let clip = match self.draw_text_mask(shape) {
            Some(mask) => {
                self.wr()
                    .define_clip_image_mask(spatial_id, mask, &[], FillRule::Nonzero)
            },
            None => {
                let nothing =
                    LayoutRect::from_origin_and_size(shape.border_rect.min, Default::default());
                self.wr().define_clip_rect(spatial_id, nothing)
            },
        };
        let parent = match self.clip_chain_id(state.clip_id) {
            ClipChainId::INVALID => None,
            parent => Some(parent),
        };
        Some(self.wr().define_clip_chain(parent, [clip]))
    }

    fn draw_text_mask(&mut self, shape: &BuilderForBoxFragment) -> Option<ImageMask> {
        let tag = shape.fragment.base.tag?;
        // The image covers whole pixels, so that the text is as sharp as other text.
        let mut scale = self.device_pixel_ratio.get();
        let largest = shape.border_rect.width().max(shape.border_rect.height());
        if largest * scale > MAX_TEXT_SIZE {
            scale = MAX_TEXT_SIZE / largest;
        }
        let area = (shape.border_rect * scale).round_out();
        if area.is_empty() {
            return None;
        }

        let mut runs = Vec::new();
        let origin =
            shape.containing_block_origin + shape.fragment.content_rect().origin.to_vector();
        for child in &shape.fragment.children {
            collect_text(child, origin, &mut runs);
        }
        for run in &mut runs {
            for glyph in &mut run.glyphs {
                glyph.point = glyph.point * scale - area.min.to_vector();
            }
        }
        if runs.is_empty() {
            return None;
        }

        let size = DeviceIntSize::new(area.width() as i32, area.height() as i32);
        let image = self.draw_mask_content(size, Content::Text(runs), tag, |content| {
            let mut mask = Mask::new(size.width as u32, size.height as u32)
                .expect("The size is neither zero nor very large");
            if let Content::Text(runs) = content {
                for run in runs {
                    run.draw(&mut mask, scale);
                }
            }
            mask.take()
        })?;
        Some(ImageMask {
            image,
            rect: area / scale,
        })
    }
}

/// Finds the text in the flow of a box. `origin` is that of the fragment's containing block.
fn collect_text(fragment: &Fragment, origin: PhysicalPoint<Au>, runs: &mut Vec<TextRun>) {
    let (children, origin) = match fragment {
        Fragment::LayoutRoot(root) => return collect_text(&root.inner(), origin, runs),
        Fragment::Box(fragment) | Fragment::Float(fragment) => (
            &fragment.children,
            origin + fragment.content_rect().origin.to_vector(),
        ),
        Fragment::Positioning(fragment) => (
            &fragment.children,
            origin + fragment.base.rect().origin.to_vector(),
        ),
        Fragment::Text(text) => {
            if text.style().get_inherited_box().visibility != Visibility::Visible {
                return;
            }
            let mut baseline = origin + text.base.rect().origin.to_vector();
            baseline.y += text.font_metrics.ascent;
            let mut glyphs = Vec::new();
            collect_glyphs(
                &mut glyphs,
                &text.glyphs,
                baseline,
                text.justification_adjustment,
            );
            if !glyphs.is_empty() {
                runs.push(TextRun {
                    font: text.font.clone(),
                    glyphs,
                });
            }
            return;
        },
        Fragment::AbsoluteOrFixedPositionedPlaceholder(..) |
        Fragment::Image(..) |
        Fragment::IFrame(..) => return,
    };
    for child in children {
        collect_text(child, origin, runs);
    }
}

impl TextRun {
    fn draw(&self, mask: &mut Mask, scale: f32) {
        let (width, height) = (mask.width() as f32, mask.height() as f32);
        for glyph in &self.glyphs {
            let mut outline = Outline(PathBuilder::new());
            self.font.draw_outline(glyph.index, &mut outline);
            // Outlines have their y axis up.
            let transform =
                Transform::from_row(scale, 0., 0., -scale, glyph.point.x, glyph.point.y);
            let Some(path) = outline
                .0
                .finish()
                .and_then(|path| path.transform(transform))
            else {
                continue;
            };
            let bounds = path.bounds();
            let is_outside = bounds.right() <= 0. ||
                bounds.bottom() <= 0. ||
                bounds.left() >= width ||
                bounds.top() >= height;
            if !is_outside {
                mask.fill_path(
                    &path,
                    tiny_skia::FillRule::Winding,
                    true,
                    Transform::identity(),
                );
            }
        }
    }
}

struct Outline(PathBuilder);

impl PathSink for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.0.quad_to(cx0, cy0, x, y);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.0.cubic_to(cx0, cy0, cx1, cy1, x, y);
    }

    fn close(&mut self) {
        self.0.close();
    }
}

/// By how much an image of these layers can be smaller than the box `rect` on the screen without
/// looking different. Large soft gradients are common behind the top of a page. They would be drawn
/// again each time that the page grows while it loads.
fn reduction_of(layers: &[Layer], rect: LayoutRect, scale: f32) -> f32 {
    // Places are not exact, and a tenth of a pixel does not show.
    let whole = LayoutRect::from_size(rect.size()).inflate(-0.1, -0.1);
    layers
        .iter()
        .filter_map(|layer| layer.picture.as_ref())
        .map(|picture| {
            let tiles = &picture.tiles;
            let covers_box = picture.clip.contains_box(&whole) &&
                tiles.bounds.contains_box(&whole) &&
                (!tiles.repeat ||
                    tiles.bounds.min.x + tiles.tile_size.width >= whole.max.x &&
                        tiles.bounds.min.y + tiles.tile_size.height >= whole.max.y);
            match &picture.source {
                // An edge inside of the box has to be sharp.
                _ if !covers_box => 1.,
                Source::Color(_) => MAX_REDUCTION,
                Source::Gradient(gradient) => shortest_ramp(gradient) * scale / MIN_RAMP,
                Source::Image(_) => 1.,
            }
        })
        .fold(MAX_REDUCTION, f32::min)
        .max(1.)
}

/// The shortest distance, in units of the layout, over which the color of a gradient changes.
fn shortest_ramp(gradient: &SizedGradient) -> f32 {
    let length = match gradient.shape {
        GradientShape::Linear { start, end } => (end - start).length(),
        GradientShape::Radial { radii, .. } => radii.width.min(radii.height),
        GradientShape::Conic { .. } => return 0.,
    };
    let stops = &gradient.stops;
    let repeats = gradient.extend_mode == ExtendMode::Repeat;
    if repeats && stops.first().map(|stop| stop.color) != stops.last().map(|stop| stop.color) {
        return 0.;
    }
    stops
        .windows(2)
        .filter(|pair| pair[0].color != pair[1].color)
        .map(|pair| (pair[1].offset - pair[0].offset) * length)
        .fold(f32::INFINITY, f32::min)
}

/// Draws the layers, which are in the order of the property, with the topmost first, and combines
/// them. `step` is the size of a pixel.
fn combine(layers: &[Layer], width: usize, height: usize, step: LayoutVector2D) -> Vec<u8> {
    let draw = |layer: &Layer| {
        let mut pixels = vec![0; width * height];
        if let Some(picture) = &layer.picture {
            picture.draw(&mut pixels, width, step);
        }
        pixels
    };
    let mut layers = layers.iter().rev();
    let mut result = layers.next().map(draw).unwrap_or_default();
    for layer in layers {
        // The operator is that of the upper layer.
        for (below, above) in result.iter_mut().zip(draw(layer)) {
            let (a, b) = (u32::from(above), u32::from(*below));
            let inverse = |value: u32| 255 - value;
            let value = match layer.composite {
                MaskComposite::Add => a * 255 + b * inverse(a),
                MaskComposite::Subtract => a * inverse(b),
                MaskComposite::Intersect => a * b,
                MaskComposite::Exclude => a * inverse(b) + b * inverse(a),
            };
            *below = ((value + 127) / 255) as u8;
        }
    }
    result
}

impl LayerPicture {
    fn draw(&self, pixels: &mut [u8], width: usize, step: LayoutVector2D) {
        let area = self.tiles.bounds.intersection_unchecked(&self.clip);
        // Where the center of each pixel is in its tile, if it is in one.
        let place = |index: usize, step: f32, min: f32, max: f32, start: f32, size, spacing| {
            let position = (index as f32 + 0.5) * step;
            if position < min || position >= max {
                return None;
            }
            let position = if self.tiles.repeat {
                (position - start) % (size + spacing)
            } else {
                position - start
            };
            (position < size).then_some(position)
        };
        let columns: Vec<_> = (0..width)
            .map(|x| {
                place(
                    x,
                    step.x,
                    area.min.x,
                    area.max.x,
                    self.tiles.bounds.min.x,
                    self.tiles.tile_size.width,
                    self.tiles.tile_spacing.width,
                )
            })
            .collect();
        let sampler = Sampler::new(&self.source, self.by_luminance, &self.tiles, step);
        for (y, row) in pixels.chunks_exact_mut(width).enumerate() {
            let Some(tile_y) = place(
                y,
                step.y,
                area.min.y,
                area.max.y,
                self.tiles.bounds.min.y,
                self.tiles.tile_size.height,
                self.tiles.tile_spacing.height,
            ) else {
                continue;
            };
            let same_in_row = sampler.is_same_in_row().then(|| sampler.at(0., tile_y));
            for (pixel, tile_x) in row.iter_mut().zip(&columns) {
                if let Some(tile_x) = tile_x {
                    *pixel = same_in_row.unwrap_or_else(|| sampler.at(*tile_x, tile_y));
                }
            }
        }
    }
}

/// Says how much of the masked box is let through at a place in a tile.
enum Sampler {
    Same(u8),
    Gradient {
        shape: GradientShape,
        /// The first and last stop.
        range: (f32, f32),
        repeats: bool,
        steps: Vec<u8>,
    },
    Picture {
        picture: Picture,
        /// The number of pixels for a unit of the layout.
        scale: LayoutVector2D,
    },
}

/// How much a color lets through. The color is premultiplied, with components from 0 to 1.
fn value_of(red: f32, green: f32, blue: f32, alpha: f32, by_luminance: bool) -> u8 {
    let value = if by_luminance {
        0.2125 * red + 0.7154 * green + 0.0721 * blue
    } else {
        alpha
    };
    (value * 255.).round() as u8
}

impl Sampler {
    fn new(source: &Source, by_luminance: bool, tiles: &Tiles, step: LayoutVector2D) -> Self {
        match source {
            Source::Color(color) => Self::Same(value_of(
                color.r * color.a,
                color.g * color.a,
                color.b * color.a,
                color.a,
                by_luminance,
            )),
            Source::Gradient(gradient) => Self::for_gradient(gradient, by_luminance),
            Source::Image(image) => {
                let size = tiles.tile_size;
                let picture = Picture::new(image, by_luminance).shrink_to(
                    (size.width / step.x).round().max(1.) as usize,
                    (size.height / step.y).round().max(1.) as usize,
                );
                let scale = LayoutVector2D::new(
                    picture.width as f32 / size.width,
                    picture.height as f32 / size.height,
                );
                Self::Picture { picture, scale }
            },
        }
    }

    fn for_gradient(gradient: &SizedGradient, by_luminance: bool) -> Self {
        let value = |color: &ColorF, next: &ColorF, amount: f32| {
            let mix = |a: f32, b: f32| a + (b - a) * amount;
            value_of(
                mix(color.r * color.a, next.r * next.a),
                mix(color.g * color.a, next.g * next.a),
                mix(color.b * color.a, next.b * next.a),
                mix(color.a, next.a),
                by_luminance,
            )
        };
        let stops = &gradient.stops;
        let (Some(first), Some(last)) = (stops.first(), stops.last()) else {
            return Self::Same(0);
        };
        let has_no_extent = match gradient.shape {
            GradientShape::Linear { start, end } => start == end,
            GradientShape::Radial { radii, .. } => radii.is_empty(),
            GradientShape::Conic { .. } => false,
        };
        let length = last.offset - first.offset;
        let repeats = gradient.extend_mode == ExtendMode::Repeat;
        if has_no_extent || (repeats && length <= 0.) {
            return Self::Same(value(&last.color, &last.color, 0.));
        }
        let mut next = 0;
        let steps = (0..=GRADIENT_STEPS)
            .map(|step| {
                if step == 0 {
                    // Also if all stops are at the same place.
                    return value(&first.color, &first.color, 0.);
                }
                let offset = first.offset + length * step as f32 / GRADIENT_STEPS as f32;
                while next < stops.len() && stops[next].offset <= offset {
                    next += 1;
                }
                let before = &stops[next.saturating_sub(1)];
                let after = &stops[next.min(stops.len() - 1)];
                let distance = after.offset - before.offset;
                let amount = if distance > 0. {
                    (offset - before.offset) / distance
                } else {
                    0.
                };
                value(&before.color, &after.color, amount)
            })
            .collect();
        Self::Gradient {
            shape: gradient.shape,
            range: (first.offset, last.offset),
            repeats,
            steps,
        }
    }

    fn is_same_in_row(&self) -> bool {
        match self {
            Self::Same(_) => true,
            Self::Gradient {
                shape: GradientShape::Linear { start, end },
                ..
            } => (end.x - start.x).abs() < 1e-3,
            _ => false,
        }
    }

    fn at(&self, x: f32, y: f32) -> u8 {
        match self {
            Self::Same(value) => *value,
            Self::Gradient {
                shape,
                range: (first, last),
                repeats,
                steps,
            } => {
                let point = LayoutPoint::new(x, y);
                let offset = match shape {
                    GradientShape::Linear { start, end } => {
                        let line = *end - *start;
                        (point - *start).dot(line) / line.square_length()
                    },
                    GradientShape::Radial { center, radii } => {
                        let distance = point - *center;
                        let (x, y) = (distance.x / radii.width, distance.y / radii.height);
                        (x * x + y * y).sqrt()
                    },
                    GradientShape::Conic { center, angle } => {
                        let direction = point - *center;
                        let turned = direction.x.atan2(-direction.y) - angle;
                        (turned / std::f32::consts::TAU).rem_euclid(1.)
                    },
                };
                let length = last - first;
                let place = if length > 0. {
                    let place = (offset - first) / length;
                    if *repeats {
                        place.rem_euclid(1.)
                    } else {
                        place
                    }
                } else if offset < *first {
                    // All stops are at the same place, with the first color on one side of it and
                    // the last one on the other.
                    return steps[0];
                } else {
                    1.
                };
                steps[(place.clamp(0., 1.) * GRADIENT_STEPS as f32).round() as usize]
            },
            Self::Picture { picture, scale } => picture.at(x * scale.x, y * scale.y),
        }
    }
}

/// An image of which only the part that matters for the mask is left.
struct Picture {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl Picture {
    fn new(image: &RasterImage, by_luminance: bool) -> Self {
        let (width, height) = image
            .frames
            .first()
            .map_or((image.metadata.width, image.metadata.height), |frame| {
                (frame.width, frame.height)
            });
        let bytes = image
            .frames
            .first()
            .and_then(|frame| image.bytes.get(frame.byte_range.clone()))
            .unwrap_or(&image.bytes);
        let unit = |byte: u8| f32::from(byte) / 255.;
        // Those with an alpha channel are premultiplied.
        let value = |red: u8, green: u8, blue: u8, alpha: u8| {
            value_of(
                unit(red),
                unit(green),
                unit(blue),
                unit(alpha),
                by_luminance,
            )
        };
        let mut pixels: Vec<u8> = match image.format {
            PixelFormat::K8 => bytes.iter().map(|k| value(*k, *k, *k, 255)).collect(),
            PixelFormat::KA8 => bytes
                .chunks_exact(2)
                .map(|p| value(p[0], p[0], p[0], p[1]))
                .collect(),
            PixelFormat::RGB8 => bytes
                .chunks_exact(3)
                .map(|p| value(p[0], p[1], p[2], 255))
                .collect(),
            _ if !by_luminance => bytes.chunks_exact(4).map(|p| p[3]).collect(),
            PixelFormat::RGBA8 => bytes
                .chunks_exact(4)
                .map(|p| value(p[0], p[1], p[2], p[3]))
                .collect(),
            PixelFormat::BGRA8 => bytes
                .chunks_exact(4)
                .map(|p| value(p[2], p[1], p[0], p[3]))
                .collect(),
        };
        let (width, height) = (width.max(1) as usize, height.max(1) as usize);
        pixels.resize(width * height, 0);
        Self {
            width,
            height,
            pixels,
        }
    }

    /// Makes the picture smaller by taking averages, if it is larger than this.
    fn shrink_to(self, width: usize, height: usize) -> Self {
        let (width, height) = (width.min(self.width), height.min(self.height));
        if (width, height) == (self.width, self.height) {
            return self;
        }
        let range = |index: usize, count: usize, old_count: usize| {
            let start = index * old_count / count;
            start..((index + 1) * old_count / count).max(start + 1)
        };
        let mut pixels = Vec::with_capacity(width * height);
        for y in 0..height {
            let rows = range(y, height, self.height);
            for x in 0..width {
                let columns = range(x, width, self.width);
                let count = rows.len() * columns.len();
                let sum: usize = rows
                    .clone()
                    .flat_map(|row| &self.pixels[row * self.width..][columns.clone()])
                    .map(|pixel| usize::from(*pixel))
                    .sum();
                pixels.push(((sum + count / 2) / count) as u8);
            }
        }
        Self {
            width,
            height,
            pixels,
        }
    }

    /// The value at a place that may be between pixels.
    fn at(&self, x: f32, y: f32) -> u8 {
        let place = |position: f32, count: usize| {
            let position = (position - 0.5).clamp(0., (count - 1) as f32);
            let index = position as usize;
            (index, (index + 1).min(count - 1), position.fract())
        };
        let (left, right, across) = place(x, self.width);
        let (top, bottom, down) = place(y, self.height);
        let pixel = |x: usize, y: usize| f32::from(self.pixels[y * self.width + x]);
        let mix = |a: f32, b: f32, amount: f32| a + (b - a) * amount;
        mix(
            mix(pixel(left, top), pixel(right, top), across),
            mix(pixel(left, bottom), pixel(right, bottom), across),
            down,
        )
        .round() as u8
    }
}
