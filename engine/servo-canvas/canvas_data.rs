/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use euclid::default::{Rect, Size2D, Transform2D, Vector2D};
use malloc_size_of::MallocSizeOfOps;
use paint_api::{CrossProcessPaintApi, ImageUpdate};
use pixels::{Snapshot, SnapshotAlphaMode, SnapshotPixelFormat};
use profile_traits::mem::Report;
use servo_base::Epoch;
use servo_canvas_traits::canvas::*;
use webrender_api::ImageKey;

use crate::backend::GenericDrawTarget;
use crate::filter;
use crate::shadow::{Blur, shadow_pixels};

// Asserts on WR texture cache update for zero sized image with raw data.
// https://github.com/servo/webrender/blob/main/webrender/src/texture_cache.rs#L1475
const MIN_WR_IMAGE_SIZE: Size2D<u64> = Size2D::new(1, 1);

#[derive(Clone, Copy)]
pub(crate) enum Filter {
    Bilinear,
    Nearest,
}

pub(crate) struct CanvasData<DrawTarget: GenericDrawTarget> {
    draw_target: DrawTarget,
    paint_api: CrossProcessPaintApi,
    image_key: Option<ImageKey>,
    /// Added for Sanderling: the image of someone else that this was shown as last.
    taken_over: Option<ImageKey>,
}

impl<DrawTarget: GenericDrawTarget> CanvasData<DrawTarget> {
    pub(crate) fn new(
        size: Size2D<u64>,
        paint_api: CrossProcessPaintApi,
    ) -> CanvasData<DrawTarget> {
        CanvasData {
            draw_target: DrawTarget::new(size.max(MIN_WR_IMAGE_SIZE).cast()),
            paint_api,
            image_key: None,
            taken_over: None,
        }
    }

    pub(crate) fn set_image_key(&mut self, image_key: ImageKey) {
        let (descriptor, data) = self.draw_target.image_descriptor_and_serializable_data();
        self.paint_api.add_image(image_key, descriptor, data, false);

        if let Some(old_image_key) = self.image_key.replace(image_key) {
            self.paint_api.delete_image(old_image_key);
        }
    }

    /// Returns memory-usage reports for a canvas.
    ///
    /// Called once for each canvas during memory reporting.
    pub(crate) fn collect_memory_report(
        &self,
        canvas_id: CanvasId,
        ops: &mut MallocSizeOfOps,
    ) -> Vec<Report> {
        let dimensions = self.draw_target.get_size();
        let canvas_info_string = format!(
            "canvas(id={}, {}x{})",
            canvas_id.0, dimensions.width, dimensions.height
        );
        self.draw_target
            .canvas_store_sizes(ops)
            .unwrap_or_default()
            .into_iter()
            .map(|canvas_store_type| Report {
                path: profile_traits::path!["canvas", canvas_info_string, canvas_store_type.name],
                kind: canvas_store_type.kind,
                size: canvas_store_type.size,
            })
            .collect()
    }

    #[expect(clippy::too_many_arguments)]
    pub(crate) fn draw_image(
        &mut self,
        snapshot: Snapshot,
        dest_rect: Rect<f64>,
        source_rect: Rect<f64>,
        smoothing_enabled: bool,
        shadow_options: ShadowOptions,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    ) {
        // It discards the extra pixels (if any) that won't be painted
        let whole_pixels = source_rect
            .round_out()
            .intersection(&Rect::from_size(snapshot.size().to_f64()));
        let Some(whole_pixels) = whole_pixels.filter(|rect| !rect.is_empty()) else {
            return;
        };
        let snapshot = if whole_pixels.size == snapshot.size().to_f64() {
            snapshot
        } else {
            snapshot.get_rect(whole_pixels.to_u32())
        };
        // Sanderling: parts of pixels count. Servo rounded them up.
        let source_rect = source_rect.translate(-whole_pixels.origin.to_vector());

        if !shadow_options.filters.is_empty() {
            self.draw_filtered(
                &dest_rect,
                &shadow_options,
                composition_options,
                transform,
                |draw_target, composition_options, transform| {
                    write_image::<DrawTarget>(
                        draw_target,
                        snapshot,
                        dest_rect,
                        source_rect,
                        smoothing_enabled,
                        composition_options,
                        transform,
                    );
                },
            );
            return;
        }

        self.draw_shadow(
            &dest_rect,
            &shadow_options,
            composition_options,
            transform,
            |draw_target, composition_options, transform| {
                write_image::<DrawTarget>(
                    draw_target,
                    snapshot.clone(),
                    dest_rect,
                    source_rect,
                    smoothing_enabled,
                    composition_options,
                    transform,
                );
            },
        );
        write_image::<DrawTarget>(
            &mut self.draw_target,
            snapshot,
            dest_rect,
            source_rect,
            smoothing_enabled,
            composition_options,
            transform,
        );
    }

    #[expect(clippy::too_many_arguments)]
    pub(crate) fn fill_text(
        &mut self,
        text_bounds: Rect<f64>,
        text_runs: Vec<TextRun>,
        style: FillOrStrokeStyle,
        shadow_options: ShadowOptions,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    ) {
        if style.is_zero_size_gradient() {
            return; // Paint nothing if gradient size is zero.
        }

        self.draw_shape(
            style,
            shadow_options,
            composition_options,
            text_bounds,
            transform,
            |draw_target, style, composition_options, transform| {
                draw_target.fill_text(&text_runs, style, composition_options, transform);
            },
        );
    }

    /// Text can reach out of its bounds by half the width of the line.
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn stroke_text(
        &mut self,
        text_bounds: Rect<f64>,
        text_runs: Vec<TextRun>,
        style: FillOrStrokeStyle,
        line_options: LineOptions,
        shadow_options: ShadowOptions,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    ) {
        if style.is_zero_size_gradient() {
            return; // Paint nothing if gradient size is zero.
        }

        self.draw_shape(
            style,
            shadow_options,
            composition_options,
            text_bounds.inflate(line_options.width, line_options.width),
            transform,
            |draw_target, style, composition_options, transform| {
                draw_target.stroke_text(
                    &text_runs,
                    style,
                    line_options.clone(),
                    composition_options,
                    transform,
                );
            },
        );
    }

    pub(crate) fn fill_rect(
        &mut self,
        rect: &Rect<f32>,
        style: FillOrStrokeStyle,
        shadow_options: ShadowOptions,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    ) {
        if style.is_zero_size_gradient() {
            return; // Paint nothing if gradient size is zero.
        }

        self.draw_shape(
            style,
            shadow_options,
            composition_options,
            rect.cast(),
            transform,
            |draw_target, style, composition_options, transform| {
                draw_target.fill_rect(rect, style, composition_options, transform);
            },
        );
    }

    pub(crate) fn clear_rect(&mut self, rect: &Rect<f32>, transform: Transform2D<f64>) {
        self.draw_target.clear_rect(rect, transform);
    }

    #[expect(clippy::too_many_arguments)]
    pub(crate) fn stroke_rect(
        &mut self,
        rect: &Rect<f32>,
        style: FillOrStrokeStyle,
        line_options: LineOptions,
        shadow_options: ShadowOptions,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    ) {
        if style.is_zero_size_gradient() {
            return; // Paint nothing if gradient size is zero.
        }

        self.draw_shape(
            style,
            shadow_options,
            composition_options,
            line_options.reach_around(&rect.cast()),
            transform,
            |draw_target, style, composition_options, transform| {
                draw_target.stroke_rect(
                    rect,
                    style,
                    line_options.clone(),
                    composition_options,
                    transform,
                );
            },
        );
    }

    #[expect(clippy::too_many_arguments)]
    pub(crate) fn fill_path(
        &mut self,
        path: &Path,
        fill_rule: FillRule,
        style: FillOrStrokeStyle,
        shadow_options: ShadowOptions,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    ) {
        if style.is_zero_size_gradient() {
            return; // Paint nothing if gradient size is zero.
        }

        self.draw_shape(
            style,
            shadow_options,
            composition_options,
            path.bounding_box(),
            transform,
            |draw_target, style, composition_options, transform| {
                draw_target.fill(path, fill_rule, style, composition_options, transform);
            },
        );
    }

    #[expect(clippy::too_many_arguments)]
    pub(crate) fn stroke_path(
        &mut self,
        path: &Path,
        style: FillOrStrokeStyle,
        line_options: LineOptions,
        shadow_options: ShadowOptions,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    ) {
        if style.is_zero_size_gradient() {
            return; // Paint nothing if gradient size is zero.
        }

        self.draw_shape(
            style,
            shadow_options,
            composition_options,
            line_options.reach_around(&path.bounding_box()),
            transform,
            |draw_target, style, composition_options, transform| {
                draw_target.stroke(
                    path,
                    style,
                    line_options.clone(),
                    composition_options,
                    transform,
                );
            },
        );
    }

    pub(crate) fn clip_path(
        &mut self,
        path: &Path,
        fill_rule: FillRule,
        transform: Transform2D<f64>,
    ) {
        self.draw_target.push_clip(path, fill_rule, transform);
    }

    /// <https://html.spec.whatwg.org/multipage/#reset-the-rendering-context-to-its-default-state>
    pub(crate) fn recreate(&mut self, size: Option<Size2D<u64>>) {
        let size = size
            .unwrap_or_else(|| self.draw_target.get_size().to_u64())
            .max(MIN_WR_IMAGE_SIZE);

        // Step 1. Clear canvas's bitmap to transparent black.
        // Sanderling: when the size is unchanged, reset in place instead of recreating the target
        // (and tearing down/respawning its worker thread pool).
        if size == self.draw_target.get_size().to_u64() && size.width > 0 && size.height > 0 {
            self.draw_target.reset();
        } else {
            self.draw_target = self
                .draw_target
                .create_similar_draw_target(&Size2D::new(size.width, size.height).cast());
        }

        self.update_image_rendering(None);
    }

    /// Update image in WebRender
    pub(crate) fn update_image_rendering(&mut self, canvas_epoch: Option<Epoch>) {
        let Some(image_key) = self.image_key else {
            return;
        };

        let (descriptor, data) = {
            let _span =
                profile_traits::trace_span!("image_descriptor_and_serializable_data").entered();
            self.draw_target.image_descriptor_and_serializable_data()
        };

        self.paint_api
            .update_image(image_key, descriptor, data, canvas_epoch);
    }

    /// Added for Sanderling: see [`CanvasCommand::Present`]. No page waits for this picture, so the
    /// painter is asked to draw.
    pub(crate) fn present(&mut self, image_key: ImageKey, proof: u64) {
        // The page can be in another process, whose images are not for this one.
        if self.taken_over.replace(image_key) != Some(image_key) {
            self.paint_api.take_over_image(image_key, proof);
        }
        let (descriptor, data) = self.draw_target.image_descriptor_and_serializable_data();
        self.paint_api.update_images(
            image_key.into(),
            [
                ImageUpdate::UpdateImage(image_key, descriptor, data, None),
                ImageUpdate::Redraw,
            ]
            .into_iter()
            .collect(),
        );
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-putimagedata>
    pub(crate) fn put_image_data(&mut self, snapshot: Snapshot, rect: Rect<u32>) {
        assert_eq!(rect.size, snapshot.size());
        let source_surface = self
            .draw_target
            .create_source_surface_from_data(snapshot)
            .unwrap();
        self.draw_target.copy_surface(
            source_surface,
            Rect::from_size(rect.size.to_i32()),
            rect.origin.to_i32(),
        );
    }

    /// Added for Sanderling: draws a shape, with its shadow below it.
    fn draw_shape(
        &mut self,
        style: FillOrStrokeStyle,
        shadow_options: ShadowOptions,
        composition_options: CompositionOptions,
        bounds: Rect<f64>,
        transform: Transform2D<f64>,
        draw: impl Fn(&mut DrawTarget, FillOrStrokeStyle, CompositionOptions, Transform2D<f64>),
    ) {
        if !shadow_options.filters.is_empty() {
            self.draw_filtered(
                &bounds,
                &shadow_options,
                composition_options,
                transform,
                |draw_target, composition_options, transform| {
                    bound_shape_with_pattern(
                        draw_target,
                        style,
                        composition_options,
                        &bounds,
                        transform,
                        &draw,
                    );
                },
            );
            return;
        }
        if shadow_options.need_to_draw_shadow() {
            let style = style.clone();
            self.draw_shadow(
                &bounds,
                &shadow_options,
                composition_options,
                transform,
                |draw_target, composition_options, transform| {
                    bound_shape_with_pattern(
                        draw_target,
                        style,
                        composition_options,
                        &bounds,
                        transform,
                        &draw,
                    );
                },
            );
        }
        bound_shape_with_pattern(
            &mut self.draw_target,
            style,
            composition_options,
            &bounds,
            transform,
            &draw,
        );
    }

    /// Added for Sanderling: draws a shape into a picture of its own, applies the filters to it, and
    /// draws the result with its shadow. <https://html.spec.whatwg.org/multipage/#drawing-model>
    fn draw_filtered(
        &mut self,
        bounds: &Rect<f64>,
        shadow_options: &ShadowOptions,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
        draw: impl FnOnce(&mut DrawTarget, CompositionOptions, Transform2D<f64>),
    ) {
        let reach = filter::reach(&shadow_options.filters);
        // What is outside of the canvas counts as well if it, or its shadow, is moved into it.
        let around = reach +
            Blur::new(shadow_options.blur / 2.).reach() as f64 +
            shadow_options
                .offset_x
                .abs()
                .max(shadow_options.offset_y.abs())
                .ceil();
        let canvas = Rect::from_size(self.draw_target.get_size().to_f64());
        let area = transform
            .outer_transformed_rect(bounds)
            .inflate(reach + 1., reach + 1.)
            .intersection(&canvas.inflate(around, around))
            .map(|rect| rect.round_out())
            .filter(|rect| !rect.is_empty())
            // Nothing to draw, but some ways of drawing remove what is around it.
            .unwrap_or(Rect::new(canvas.origin, Size2D::new(1., 1.)));
        let mut shape = self
            .draw_target
            .create_similar_draw_target(&area.size.to_i32());
        draw(
            &mut shape,
            CompositionOptions {
                alpha: 1.,
                composition_operation: CompositionOrBlending::default(),
            },
            transform.then_translate(-area.origin.to_vector()),
        );
        let mut pixels = shape.snapshot().as_raw_bytes().to_vec();
        filter::apply(&shadow_options.filters, &mut pixels, area.size.to_usize());
        let snapshot = Snapshot::from_vec(
            area.size.to_u32(),
            SnapshotPixelFormat::RGBA,
            SnapshotAlphaMode::Transparent {
                premultiplied: true,
            },
            pixels,
        );
        let draw = |draw_target: &mut DrawTarget, snapshot, composition_options, transform| {
            if let Some(surface) = draw_target.create_source_surface_from_data(snapshot) {
                draw_target.draw_surface(
                    surface,
                    area,
                    Rect::from_size(area.size),
                    Filter::Nearest,
                    composition_options,
                    transform,
                );
            }
        };
        if shadow_options.need_to_draw_shadow() {
            let snapshot = snapshot.clone();
            self.draw_shadow(
                &area,
                shadow_options,
                composition_options,
                Transform2D::identity(),
                |draw_target, composition_options, transform| {
                    draw(draw_target, snapshot, composition_options, transform)
                },
            );
        }
        draw(
            &mut self.draw_target,
            snapshot,
            composition_options,
            Transform2D::identity(),
        );
    }

    /// Changed for Sanderling, as Servo drew neither a shadow nor the shape that had one: draws the
    /// shape into a picture of its own, blurs how opaque that is, and draws the result in the
    /// shadow's color. <https://html.spec.whatwg.org/multipage/#when-shadows-are-drawn>
    fn draw_shadow(
        &mut self,
        bounds: &Rect<f64>,
        shadow_options: &ShadowOptions,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
        draw: impl FnOnce(&mut DrawTarget, CompositionOptions, Transform2D<f64>),
    ) {
        // The shape itself removes the shadow with these.
        let is_removed = matches!(
            composition_options.composition_operation,
            CompositionOrBlending::Composition(CompositionStyle::Clear | CompositionStyle::Copy)
        );
        if is_removed || !shadow_options.need_to_draw_shadow() {
            return;
        }
        let blur = Blur::new(shadow_options.blur / 2.);
        let reach = blur.reach() as f64;
        let transform = transform.then_translate(Vector2D::new(
            shadow_options.offset_x,
            shadow_options.offset_y,
        ));
        let canvas = Rect::from_size(self.draw_target.get_size().to_f64());
        let Some(drawn) = transform
            .outer_transformed_rect(bounds)
            .inflate(1., 1.)
            .intersection(&canvas.inflate(reach, reach))
            .map(|rect| rect.round_out())
            .filter(|rect| !rect.is_empty())
        else {
            return;
        };
        let mut shape = self
            .draw_target
            .create_similar_draw_target(&drawn.size.to_i32());
        draw(
            &mut shape,
            CompositionOptions {
                alpha: composition_options.alpha,
                composition_operation: CompositionOrBlending::default(),
            },
            transform.then_translate(-drawn.origin.to_vector()),
        );
        let shape = shape.snapshot();
        let Some(dest) = drawn.inflate(reach, reach).intersection(&canvas) else {
            return;
        };
        let pixels = shadow_pixels(
            shape.as_raw_bytes(),
            drawn.size.to_usize(),
            &blur,
            Rect::new(
                (dest.origin - drawn.origin.to_vector() + Vector2D::new(reach, reach)).to_usize(),
                dest.size.to_usize(),
            ),
            &shadow_options.color,
        );
        let snapshot = Snapshot::from_vec(
            dest.size.to_u32(),
            SnapshotPixelFormat::RGBA,
            SnapshotAlphaMode::Transparent {
                premultiplied: true,
            },
            pixels,
        );
        let Some(surface) = self.draw_target.create_source_surface_from_data(snapshot) else {
            return;
        };
        self.draw_target.draw_surface(
            surface,
            dest,
            Rect::from_size(dest.size),
            Filter::Nearest,
            CompositionOptions {
                alpha: 1.,
                composition_operation: composition_options.composition_operation,
            },
            Transform2D::identity(),
        );
    }

    /// It reads image data from the canvas
    /// canvas_size: The size of the canvas we're reading from
    /// read_rect: The area of the canvas we want to read from
    #[servo_tracing::instrument(skip_all)]
    pub(crate) fn read_pixels(&mut self, read_rect: Option<Rect<u32>>) -> Snapshot {
        let canvas_size = self.draw_target.get_size().cast();

        if let Some(read_rect) = read_rect {
            let canvas_rect = Rect::from_size(canvas_size);
            if canvas_rect
                .intersection(&read_rect)
                .is_none_or(|rect| rect.is_empty())
            {
                Snapshot::empty()
            } else {
                self.draw_target.snapshot_of(read_rect)
            }
        } else {
            self.draw_target.snapshot()
        }
    }

    pub(crate) fn pop_clips(&mut self, clips: usize) {
        for _ in 0..clips {
            self.draw_target.pop_clip();
        }
    }
}

impl<D: GenericDrawTarget> Drop for CanvasData<D> {
    fn drop(&mut self) {
        if let Some(image_key) = self.image_key {
            self.paint_api.delete_image(image_key);
        }
    }
}

/// Push a clip to the draw target to respect the non-repeating bound (either x, y, or both)
/// of the given pattern.
fn bound_shape_with_pattern<DrawTarget: GenericDrawTarget>(
    draw_target: &mut DrawTarget,
    style: FillOrStrokeStyle,
    composition_options: CompositionOptions,
    path_bound_box: &Rect<f64>,
    transform: Transform2D<f64>,
    draw_shape: impl Fn(&mut DrawTarget, FillOrStrokeStyle, CompositionOptions, Transform2D<f64>),
) {
    let x_bound = style.x_bound();
    let y_bound = style.y_bound();
    // Clear operations are also unbounded.
    if matches!(
        composition_options.composition_operation,
        CompositionOrBlending::Composition(CompositionStyle::Clear)
    ) || (x_bound.is_none() && y_bound.is_none())
    {
        draw_shape(draw_target, style, composition_options, transform);
        return;
    }
    let rect = Rect::from_size(Size2D::new(
        x_bound.unwrap_or(path_bound_box.size.width.ceil() as u32),
        y_bound.unwrap_or(path_bound_box.size.height.ceil() as u32),
    ))
    .cast();
    let rect = transform.outer_transformed_rect(&rect);
    draw_target.push_clip_rect(&rect.cast());
    draw_shape(draw_target, style, composition_options, transform);
    draw_target.pop_clip();
}

/// It writes an image to the destination target
/// draw_target: the destination target where the image_data will be copied
/// image_data: Pixel information of the image to be written. It takes RGBA8
/// image_size: The size of the image to be written
/// dest_rect: Area of the destination target where the pixels will be copied
/// smoothing_enabled: It determines if smoothing is applied to the image result
/// premultiply: Determines whenever the image data should be premultiplied or not
fn write_image<DrawTarget: GenericDrawTarget>(
    draw_target: &mut DrawTarget,
    snapshot: Snapshot,
    dest_rect: Rect<f64>,
    source_rect: Rect<f64>,
    smoothing_enabled: bool,
    composition_options: CompositionOptions,
    transform: Transform2D<f64>,
) {
    if snapshot.size().is_empty() {
        return;
    }

    // Sanderling: pages draw a picture into a new canvas only to read its pixels.
    let is_whole = source_rect == Rect::from_size(snapshot.size().to_f64());
    if is_whole && draw_target.copy_snapshot(&snapshot, dest_rect, composition_options, transform) {
        return;
    }

    // From spec https://html.spec.whatwg.org/multipage/#dom-context-2d-drawimage
    // When scaling up, if the imageSmoothingEnabled attribute is set to true, the user agent should attempt
    // to apply a smoothing algorithm to the image data when it is scaled.
    // Otherwise, the image must be rendered using nearest-neighbor interpolation.
    let filter = if smoothing_enabled {
        Filter::Bilinear
    } else {
        Filter::Nearest
    };

    let source_surface = draw_target
        .create_source_surface_from_data(snapshot)
        .unwrap();

    draw_target.draw_surface(
        source_surface,
        dest_rect,
        source_rect,
        filter,
        composition_options,
        transform,
    );
}
