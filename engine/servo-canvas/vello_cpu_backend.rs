/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::sync::Arc;

use euclid::default::{Point2D, Rect, Size2D, Transform2D, Vector2D};
use fonts::FontIdentifier;
use kurbo::Shape;
use malloc_size_of::MallocSizeOf;
use paint_api::SerializableImageData;
use pixels::{Snapshot, SnapshotAlphaMode, SnapshotPixelFormat};
use profile_traits::mem::ReportKind;
use rustc_hash::FxHashMap;
use servo_base::generic_channel::{GenericSharedMemory, GenericSharedMemoryPool};
use servo_canvas_traits::canvas::{
    CompositionOptions, CompositionOrBlending, CompositionStyle, FillOrStrokeStyle, FillRule,
    LineOptions, Path, TextRun,
};
use servo_config::pref;
use vello_cpu::{CompositeMode, RasterizerSettings, RenderSettings, kurbo, peniko};
use webrender_api::{ImageDescriptor, ImageDescriptorFlags};

use crate::backend::{CanvasStoreSizesPerType, Convert, GenericDrawTarget};
use crate::canvas_data::Filter;

thread_local! {
    /// The shared font cache used by all canvases that render on a thread.
    /// Sanderling: use FxHashMap for faster per-text-run font lookups.
    static SHARED_FONT_CACHE: RefCell<FxHashMap<FontIdentifier, peniko::FontData>> = RefCell::default();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Scene is already rendered in `pixmap` (or `picture`, or blank if `is_blank`).
    /// Before next draw, call [`VelloCPUDrawTarget::ensure_drawing`].
    Rendered,
    /// `ctx` holds the full scene and overwrites `pixmap` with `CompositeMode::Replace` on flush.
    DrawingReplace,
    /// Sanderling: `ctx` holds only `SourceOver` draws on top of `pixmap` and composites with
    /// `CompositeMode::SrcOver` on flush, avoiding cloning and re-sampling `pixmap`.
    DrawingOverlay,
}

pub(crate) struct VelloCPUDrawTarget {
    /// Because this is stateful context
    /// caller cannot assume anything about transform, paint, stroke,
    /// so it should provide it's own used by each command
    /// but it can assume paint_transform to be identity
    /// and fill rule to be `peniko::Fill::NonZero`
    ///
    /// This is because paint_transform is rarely set,
    /// so it's cheaper to always reset it after use.
    ctx: vello_cpu::RenderContext,
    resources: vello_cpu::Resources,
    /// Sanderling: empty until something is rendered into it. Use [`VelloCPUDrawTarget::settle`].
    pixmap: vello_cpu::Pixmap,
    /// Sanderling: the canvas holds exactly this picture, which is not in `pixmap` yet. Pages draw
    /// pictures into new canvases only to read them, and then nothing has to be copied here.
    picture: Option<Snapshot>,
    /// Sanderling: with the fill rule, which has to be there when clips are set again.
    clips: Vec<(Path, peniko::Fill, kurbo::Affine)>,
    state: State,
    /// Sanderling: nothing was drawn since the canvas was made or cleared.
    is_blank: bool,
    /// Sanderling: pooled upload buffers to avoid per-frame shared memory allocation/mapping.
    upload_pool: GenericSharedMemoryPool,
    /// Sanderling: cached last upload buffer, reused when no pixels changed since last upload.
    last_upload: Option<GenericSharedMemory>,
    /// Sanderling: whether canvas pixels have changed since `last_upload` was populated.
    dirty_since_upload: bool,
}

impl VelloCPUDrawTarget {
    fn with_composition(
        &mut self,
        composition_operation: CompositionOrBlending,
        f: impl FnOnce(&mut Self),
    ) {
        // Fast-path for default and most common composition operation
        if composition_operation == CompositionOrBlending::Composition(CompositionStyle::SourceOver)
        {
            f(self);
            return;
        }
        // Sanderling: with a path, or operations such as `copy` also change what is outside of the
        // clips.
        let all = kurbo::Rect::from_origin_size((0., 0.), self.size().cast()).to_path(0.1);
        self.ctx.set_transform(kurbo::Affine::IDENTITY);
        self.ctx.push_layer(
            Some(&all),
            Some(composition_operation.convert()),
            None,
            None,
            None,
        );
        f(self);
        self.ctx.pop_layer();
    }

    /// Sanderling: clips are paths, not layers. What is drawn in a layer replaces or clears only
    /// what the same layer has, not what earlier frames have drawn below it.
    fn ignore_clips(&mut self, f: impl FnOnce(&mut Self)) {
        // pop all clips
        for _ in &self.clips {
            self.ctx.pop_clip_path();
        }
        f(self);
        // push all clips back
        for (path, fill_rule, affine) in &self.clips {
            self.ctx.set_transform(*affine);
            self.ctx.set_fill_rule(*fill_rule);
            self.ctx.push_clip_path(&path.0);
        }
        self.ctx.set_fill_rule(peniko::Fill::NonZero);
    }

    /// Sanderling: makes sure that `pixmap` has its size, and the picture if there is one.
    fn settle(&mut self) {
        let (width, height) = (self.ctx.width(), self.ctx.height());
        if let Some(mut picture) = self.picture.take() {
            picture.transform(
                SnapshotAlphaMode::Transparent {
                    premultiplied: true,
                },
                SnapshotPixelFormat::RGBA,
            );
            self.pixmap =
                vello_cpu::Pixmap::from_parts(bytemuck::cast_vec(picture.into()), width, height);
        } else if (self.pixmap.width(), self.pixmap.height()) != (width, height) {
            self.pixmap = vello_cpu::Pixmap::new(width, height);
        }
    }

    fn materialize_pixmap_into_ctx(&mut self) {
        self.ignore_clips(|self_| {
            self_.ctx.set_transform(kurbo::Affine::IDENTITY);
            self_.ctx.set_paint(vello_cpu::Image {
                image: vello_cpu::ImageSource::Pixmap(Arc::new(self_.pixmap.clone())),
                sampler: peniko::ImageSampler {
                    x_extend: peniko::Extend::Pad,
                    y_extend: peniko::Extend::Pad,
                    quality: peniko::ImageQuality::Low,
                    alpha: 1.0,
                },
            });
            self_.ctx.fill_rect(&kurbo::Rect::from_origin_size(
                (0., 0.),
                self_.size().cast(),
            ));
        });
    }

    fn ensure_drawing(&mut self, composition_operation: CompositionOrBlending) {
        let is_source_over = composition_operation
            == CompositionOrBlending::Composition(CompositionStyle::SourceOver);
        let was_blank = std::mem::replace(&mut self.is_blank, false);
        self.dirty_since_upload = true;
        match self.state {
            State::DrawingReplace => {},
            State::DrawingOverlay if is_source_over => {},
            State::DrawingOverlay => {
                // Sanderling: a non-SourceOver op needs the full background in `ctx`.
                self.flush_to_pixmap();
                self.materialize_pixmap_into_ctx();
                self.state = State::DrawingReplace;
            },
            State::Rendered if was_blank => {
                self.state = State::DrawingReplace;
            },
            State::Rendered if is_source_over => {
                // Sanderling: enter overlay mode so flush composites with `CompositeMode::SrcOver`
                // directly over `pixmap` without cloning `pixmap` or painting it as an image.
                self.settle();
                self.state = State::DrawingOverlay;
            },
            State::Rendered => {
                self.settle();
                self.materialize_pixmap_into_ctx();
                self.state = State::DrawingReplace;
            },
        }
    }

    fn flush_to_pixmap(&mut self) {
        // Sanderling: fast-clear `pixmap` directly if a full-viewport clear had no subsequent draws.
        if self.state == State::DrawingReplace && self.is_blank {
            let (width, height) = (self.ctx.width(), self.ctx.height());
            self.picture = None;
            if (self.pixmap.width(), self.pixmap.height()) != (width, height) {
                self.pixmap = vello_cpu::Pixmap::new(width, height);
            } else {
                self.pixmap.data_as_u8_slice_mut().fill(0);
                self.pixmap.set_may_have_transparency(true);
            }
            self.state = State::Rendered;
            return;
        }
        self.settle();
        let composite_mode = match self.state {
            State::Rendered => return,
            State::DrawingReplace => CompositeMode::Replace,
            State::DrawingOverlay => CompositeMode::SrcOver,
        };
        let settings = RasterizerSettings {
            composite_mode,
            ..Default::default()
        };
        self.ignore_clips(|self_| {
            self_.ctx.flush();
            self_
                .ctx
                .render_with(&mut self_.pixmap, &mut self_.resources, settings);
            self_.ctx.reset();
            self_.state = State::Rendered;
        });
    }

    fn pixmap(&mut self) -> &[u8] {
        self.flush_to_pixmap();
        self.pixmap.data_as_u8_slice()
    }

    fn size(&self) -> Size2D<u32> {
        Size2D::new(self.ctx.width(), self.ctx.height()).cast()
    }

    fn is_viewport_cleared(&self, rect: &Rect<f32>, transform: Transform2D<f64>) -> bool {
        // Sanderling: fast-path only when unclipped and axis-aligned so we never discard active
        // clips or falsely treat a curved clip's / rotated rect's AABB as covering the viewport.
        if !self.clips.is_empty() || transform.m12 != 0.0 || transform.m21 != 0.0 {
            return false;
        }
        let transformed_rect = transform.outer_transformed_rect(&rect.cast());
        if transformed_rect.is_empty() {
            return false;
        }
        let viewport: Rect<f64> = Rect::from_size(self.size().cast());
        transformed_rect.contains_rect(&viewport)
    }
}

fn worker_thread_count(size: &Size2D<u16>) -> u16 {
    // TODO: Somewhat arbitrary chosen, should be based on a benchmark,
    // measuring where we start to benefit from multithreading
    const SMALL_CANVAS_SIZE: u32 = 512 * 512;
    // For small sizes single-threaded is better.
    if u32::from(size.width) * u32::from(size.height) < SMALL_CANVAS_SIZE {
        0
    } else {
        // The fallback `3` is the default value from `prefs.rs`
        pref!(thread_pool_canvas_workers).try_into().unwrap_or(3)
    }
}

impl GenericDrawTarget for VelloCPUDrawTarget {
    type SourceSurface = Arc<vello_cpu::Pixmap>;

    fn new(size: Size2D<u32>) -> Self {
        let size = size.cast();
        let settings = RenderSettings {
            num_threads: worker_thread_count(&size),
            ..Default::default()
        };
        let ctx = vello_cpu::RenderContext::new_with(size.width, size.height, settings);
        Self {
            ctx,
            resources: vello_cpu::Resources::new(),
            pixmap: vello_cpu::Pixmap::new(0, 0),
            picture: None,
            clips: Vec::new(),
            state: State::Rendered,
            is_blank: true,
            upload_pool: GenericSharedMemoryPool::default(),
            last_upload: None,
            dirty_since_upload: true,
        }
    }

    fn reset(&mut self) {
        // Sanderling: reset in place without destroying and respawning worker threads.
        self.ctx.reset();
        self.clips.clear();
        self.picture = None;
        let already_clean = self.is_blank && self.state == State::Rendered;
        if !already_clean && !self.pixmap.data().is_empty() {
            self.pixmap.data_as_u8_slice_mut().fill(0);
            self.pixmap.set_may_have_transparency(true);
        }
        self.is_blank = true;
        self.state = State::Rendered;
        self.dirty_since_upload = true;
    }

    fn canvas_store_sizes(
        &self,
        ops: &mut malloc_size_of::MallocSizeOfOps,
    ) -> Option<Vec<CanvasStoreSizesPerType>> {
        Some(vec![CanvasStoreSizesPerType {
            name: "backing-buffer",
            size: self.pixmap.size_of(ops),
            kind: ReportKind::ExplicitJemallocHeapSize,
        }])
    }

    fn clear_rect(&mut self, rect: &Rect<f32>, transform: Transform2D<f64>) {
        // vello_cpu RenderingContext only ever grows,
        // so we need to use every opportunity to shrink it
        if self.is_viewport_cleared(rect, transform) {
            if self.state == State::Rendered && self.is_blank {
                return;
            }
            self.ctx.reset();
            self.state = State::DrawingReplace;
            self.is_blank = true;
            self.picture = None;
            self.dirty_since_upload = true;
            return;
        }
        self.ensure_drawing(CompositionOrBlending::Composition(CompositionStyle::Clear));
        let rect: kurbo::Rect = rect.cast().into();
        let mut clip_path = rect.to_path(0.1);
        clip_path.apply_affine(transform.cast().into());
        // Sanderling: the path is transformed already, and the last transform is still set.
        self.ctx.set_transform(kurbo::Affine::IDENTITY);
        self.ctx.push_layer(
            Some(&clip_path),
            Some(peniko::Compose::Clear.into()),
            None,
            None,
            None,
        );
        self.ctx.pop_layer();
    }

    fn copy_surface(
        &mut self,
        surface: Self::SourceSurface,
        source: Rect<i32>,
        destination: Point2D<i32>,
    ) {
        let canvas = Rect::from_size(self.size().to_i32());
        let Some(dest) = Rect::new(destination, source.size).intersection(&canvas) else {
            return;
        };
        let source_origin = source.origin + (dest.origin - destination);
        self.pixmap(); // sync pixmap
        self.is_blank = false;
        self.dirty_since_upload = true;
        pixels::copy_rgba8_image(
            Size2D::new(surface.width(), surface.height()).cast(),
            Rect::new(source_origin, dest.size).to_u32(),
            surface.data_as_u8_slice(),
            self.size(),
            dest.to_u32(),
            self.pixmap.data_as_u8_slice_mut(),
        );
        self.pixmap.set_may_have_transparency(true);
    }

    fn copy_snapshot(
        &mut self,
        snapshot: &Snapshot,
        dest: Rect<f64>,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    ) -> bool {
        let is_plain = composition_options.alpha == 1.0 &&
            composition_options.composition_operation ==
                CompositionOrBlending::Composition(CompositionStyle::SourceOver) &&
            self.clips.is_empty();
        let is_moved_only = (transform.m11, transform.m12, transform.m21, transform.m22) ==
            (1.0, 0.0, 0.0, 1.0) &&
            dest.size == snapshot.size().cast();
        let origin = dest.origin + Vector2D::new(transform.m31, transform.m32);
        if !is_plain || !is_moved_only || origin != origin.round() {
            return false;
        }

        let canvas = Rect::from_size(self.size().cast::<f64>());
        let Some(dest) = Rect::new(origin, dest.size).intersection(&canvas) else {
            return true;
        };
        // What was drawn before would have to be rendered first.
        if self.state != State::Rendered && !self.is_blank {
            return false;
        }
        // Transparent pixels show what is below them.
        if !self.is_blank && !snapshot.is_opaque() {
            return false;
        }

        if dest == canvas && snapshot.size() == self.size() {
            let mut picture = snapshot.clone();
            // An opaque one can stay as it is. Who reads it wants another format anyway.
            if !picture.is_opaque() {
                picture.transform(
                    SnapshotAlphaMode::Transparent {
                        premultiplied: true,
                    },
                    SnapshotPixelFormat::RGBA,
                );
            }
            self.ctx.reset();
            self.state = State::Rendered;
            self.is_blank = false;
            self.picture = Some(picture);
            self.dirty_since_upload = true;
            return true;
        }

        self.pixmap(); // sync pixmap
        self.is_blank = false;
        self.dirty_since_upload = true;
        let source = Rect::new(
            (dest.origin - origin.to_vector()).to_u32(),
            dest.size.cast(),
        );
        let dest: Rect<u32> = dest.cast();
        let row_length = self.pixmap.width() as usize * 4;
        pixels::copy_rgba8_image(
            snapshot.size(),
            source,
            snapshot.as_raw_bytes(),
            self.size(),
            dest,
            self.pixmap.data_as_u8_slice_mut(),
        );
        let swap = snapshot.format() == SnapshotPixelFormat::BGRA;
        let multiply = if snapshot.alpha_mode().alpha().needs_alpha_multiplication() {
            pixels::Multiply::PreMultiply
        } else {
            pixels::Multiply::None
        };
        if swap || multiply != pixels::Multiply::None {
            let start = dest.origin.x as usize * 4;
            let rows = self
                .pixmap
                .data_as_u8_slice_mut()
                .chunks_exact_mut(row_length);
            for row in rows
                .skip(dest.origin.y as usize)
                .take(dest.size.height as usize)
            {
                let row = &mut row[start..start + dest.size.width as usize * 4];
                pixels::transform_inplace(row, multiply, swap, false);
            }
        }
        self.pixmap.set_may_have_transparency(true);
        true
    }

    fn create_similar_draw_target(&self, size: &Size2D<i32>) -> Self {
        Self::new(size.cast())
    }

    fn draw_surface(
        &mut self,
        mut surface: Self::SourceSurface,
        dest: Rect<f64>,
        source: Rect<f64>,
        filter: Filter,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    ) {
        self.ensure_drawing(composition_options.composition_operation);
        // Sanderling: with the transform, and not only for larger pictures, which left small ones
        // jagged. Pictures that are only moved take the nearest pixels, also between two places:
        // smoothing takes half as long again, and games move hundreds of pictures in each frame.
        let is_moved_only = transform.m12 == 0. &&
            transform.m21 == 0. &&
            dest.size.width * transform.m11 == source.size.width &&
            dest.size.height * transform.m22 == source.size.height &&
            source.origin.x.fract() == 0. &&
            source.origin.y.fract() == 0.;
        if composition_options.alpha != 1.0 {
            Arc::get_mut(&mut surface)
                .expect("surface should be owned")
                .multiply_alpha((composition_options.alpha * 255.0) as u8);
        }
        self.with_composition(composition_options.composition_operation, move |self_| {
            self_.ctx.set_transform(transform.cast().into());
            self_.ctx.set_paint(vello_cpu::Image {
                image: vello_cpu::ImageSource::Pixmap(surface),
                sampler: peniko::ImageSampler {
                    x_extend: peniko::Extend::Pad,
                    y_extend: peniko::Extend::Pad,
                    quality: if is_moved_only {
                        peniko::ImageQuality::Low
                    } else {
                        filter.convert()
                    },
                    alpha: 1.0,
                },
            });
            self_.ctx.set_paint_transform(
                kurbo::Affine::translate((dest.origin.x, dest.origin.y)).pre_scale_non_uniform(
                    dest.size.width / source.size.width,
                    dest.size.height / source.size.height,
                ) * kurbo::Affine::translate((-source.origin.x, -source.origin.y)),
            );
            self_.ctx.fill_rect(&dest.into());
            self_.ctx.reset_paint_transform();
        })
    }

    fn fill(
        &mut self,
        path: &Path,
        fill_rule: FillRule,
        style: FillOrStrokeStyle,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    ) {
        self.ensure_drawing(composition_options.composition_operation);
        self.with_composition(composition_options.composition_operation, |self_| {
            self_.ctx.set_transform(transform.cast().into());
            self_.ctx.set_fill_rule(fill_rule.convert());
            self_.ctx.set_paint(paint(style, composition_options.alpha));
            self_.ctx.fill_path(&path.0);
        });
        self.ctx.set_fill_rule(peniko::Fill::NonZero);
    }

    fn fill_text(
        &mut self,
        text_runs: &[TextRun],
        style: FillOrStrokeStyle,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    ) {
        self.ensure_drawing(composition_options.composition_operation);
        self.ctx.set_paint(paint(style, composition_options.alpha));
        self.with_composition(composition_options.composition_operation, |self_| {
            self_.ctx.set_transform(transform.cast().into());
            // Sanderling: hoist thread-local font cache borrow outside the run loop
            // and use a single `entry()` lookup per run.
            SHARED_FONT_CACHE.with(|font_cache| {
                let mut font_cache = font_cache.borrow_mut();
                for text_run in text_runs.iter() {
                    let font = match font_cache.entry(text_run.font.identifier.clone()) {
                        Entry::Occupied(entry) => entry.into_mut(),
                        Entry::Vacant(entry) => {
                            let Some(font_data_and_index) = text_run.font.font_data_and_index()
                            else {
                                continue;
                            };
                            entry.insert(font_data_and_index.convert())
                        },
                    };
                    self_
                        .ctx
                        .glyph_run(&mut self_.resources, font)
                        .font_size(text_run.pt_size)
                        .fill_glyphs(text_run.glyphs_and_positions.iter().map(
                            |glyph_and_position| vello_cpu::Glyph {
                                id: glyph_and_position.id,
                                x: glyph_and_position.point.x,
                                y: glyph_and_position.point.y,
                            },
                        ));
                }
            });
        })
    }

    fn fill_rect(
        &mut self,
        rect: &Rect<f32>,
        style: FillOrStrokeStyle,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    ) {
        self.ensure_drawing(composition_options.composition_operation);
        self.with_composition(composition_options.composition_operation, |self_| {
            self_.ctx.set_transform(transform.cast().into());
            self_.ctx.set_paint(paint(style, composition_options.alpha));
            self_.ctx.fill_rect(&rect.cast().into());
        })
    }

    fn get_size(&self) -> Size2D<i32> {
        self.size().cast()
    }

    fn pop_clip(&mut self) {
        if self.clips.pop().is_some() {
            self.ctx.pop_clip_path();
        }
    }

    fn push_clip(&mut self, path: &Path, fill_rule: FillRule, transform: Transform2D<f64>) {
        let affine = transform.cast().into();
        self.ctx.set_transform(affine);
        let fill_rule = fill_rule.convert();
        self.ctx.set_fill_rule(fill_rule);
        self.ctx.push_clip_path(&path.0);
        self.clips.push((path.clone(), fill_rule, affine));
        self.ctx.set_fill_rule(peniko::Fill::NonZero);
    }

    fn push_clip_rect(&mut self, rect: &Rect<i32>) {
        let mut path = Path::new();
        let rect = rect.cast();
        path.rect(
            rect.origin.x,
            rect.origin.y,
            rect.size.width,
            rect.size.height,
        );
        self.push_clip(&path, FillRule::Nonzero, Transform2D::identity());
    }

    fn stroke(
        &mut self,
        path: &Path,
        style: FillOrStrokeStyle,
        line_options: LineOptions,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    ) {
        self.ensure_drawing(composition_options.composition_operation);
        self.with_composition(composition_options.composition_operation, |self_| {
            self_.ctx.set_transform(transform.cast().into());
            self_.ctx.set_paint(paint(style, composition_options.alpha));
            self_.ctx.set_stroke(line_options.convert());
            self_.ctx.stroke_path(&path.0);
        })
    }

    fn stroke_text(
        &mut self,
        text_runs: &[TextRun],
        style: FillOrStrokeStyle,
        line_options: LineOptions,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    ) {
        self.ensure_drawing(composition_options.composition_operation);
        self.ctx.set_paint(paint(style, composition_options.alpha));
        self.ctx.set_stroke(line_options.convert());
        self.with_composition(composition_options.composition_operation, |self_| {
            self_.ctx.set_transform(transform.cast().into());
            // Sanderling: hoist thread-local font cache borrow outside the run loop
            // and use a single `entry()` lookup per run.
            SHARED_FONT_CACHE.with(|font_cache| {
                let mut font_cache = font_cache.borrow_mut();
                for text_run in text_runs.iter() {
                    let font = match font_cache.entry(text_run.font.identifier.clone()) {
                        Entry::Occupied(entry) => entry.into_mut(),
                        Entry::Vacant(entry) => {
                            let Some(font_data_and_index) = text_run.font.font_data_and_index()
                            else {
                                continue;
                            };
                            entry.insert(font_data_and_index.convert())
                        },
                    };
                    self_
                        .ctx
                        .glyph_run(&mut self_.resources, font)
                        .font_size(text_run.pt_size)
                        .stroke_glyphs(text_run.glyphs_and_positions.iter().map(
                            |glyph_and_position| vello_cpu::Glyph {
                                id: glyph_and_position.id,
                                x: glyph_and_position.point.x,
                                y: glyph_and_position.point.y,
                            },
                        ));
                }
            });
        })
    }

    fn stroke_rect(
        &mut self,
        rect: &Rect<f32>,
        style: FillOrStrokeStyle,
        line_options: LineOptions,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    ) {
        self.ensure_drawing(composition_options.composition_operation);
        self.with_composition(composition_options.composition_operation, |self_| {
            self_.ctx.set_transform(transform.cast().into());
            self_.ctx.set_paint(paint(style, composition_options.alpha));
            self_.ctx.set_stroke(line_options.convert());
            self_.ctx.stroke_rect(&rect.cast().into());
        })
    }

    fn image_descriptor_and_serializable_data(
        &mut self,
    ) -> (ImageDescriptor, SerializableImageData) {
        let image_desc = ImageDescriptor {
            format: webrender_api::ImageFormat::RGBA8,
            size: self.size().cast().cast_unit(),
            stride: None,
            offset: 0,
            flags: ImageDescriptorFlags::empty(),
        };
        // Sanderling: reuse the last uploaded buffer directly when no pixels changed.
        if !self.dirty_since_upload
            && let Some(last) = &self.last_upload
        {
            return (image_desc, SerializableImageData::Raw(last.clone()));
        }
        self.flush_to_pixmap();
        // Release our reference before asking the pool so an idle buffer can be reused immediately.
        self.last_upload = None;
        let bytes = self.pixmap.data_as_u8_slice();
        let shared_memory = match self
            .upload_pool
            .filled::<std::convert::Infallible>(bytes.len(), |dst| {
                dst.copy_from_slice(bytes);
                Ok(())
            }) {
            Ok(mem) => mem,
            Err(never) => match never {},
        };
        self.last_upload = Some(shared_memory.clone());
        self.dirty_since_upload = false;
        (image_desc, SerializableImageData::Raw(shared_memory))
    }

    fn snapshot(&mut self) -> pixels::Snapshot {
        if self.state == State::Rendered
            && let Some(picture) = &self.picture
        {
            return picture.clone();
        }
        Snapshot::from_vec(
            self.size().cast(),
            SnapshotPixelFormat::RGBA,
            SnapshotAlphaMode::Transparent {
                premultiplied: true,
            },
            self.pixmap().to_vec(),
        )
    }

    // Sanderling: copies only what was asked for, not the whole canvas first.
    fn snapshot_of(&mut self, rect: Rect<u32>) -> Snapshot {
        if self.state == State::Rendered
            && let Some(picture) = &self.picture
        {
            return picture.get_rect(rect);
        }
        let size = self.size().cast();
        Snapshot::from_vec(
            rect.size,
            SnapshotPixelFormat::RGBA,
            SnapshotAlphaMode::Transparent {
                premultiplied: true,
            },
            pixels::rgba8_get_rect(self.pixmap(), size, rect).into_owned(),
        )
    }

    fn surface(&mut self) -> Self::SourceSurface {
        self.pixmap(); // sync pixmap
        Arc::new(vello_cpu::Pixmap::from_parts(
            self.pixmap.clone().take(),
            self.pixmap.width(),
            self.pixmap.height(),
        ))
    }

    fn create_source_surface_from_data(&self, data: Snapshot) -> Option<Self::SourceSurface> {
        Some(snapshot_as_pixmap(data))
    }
}

fn snapshot_as_pixmap(mut snapshot: Snapshot) -> Arc<vello_cpu::Pixmap> {
    let size = snapshot.size().cast();
    snapshot.transform(
        SnapshotAlphaMode::Transparent {
            premultiplied: true,
        },
        SnapshotPixelFormat::RGBA,
    );

    Arc::new(vello_cpu::Pixmap::from_parts(
        bytemuck::cast_vec(snapshot.into()),
        size.width,
        size.height,
    ))
}

impl Convert<vello_cpu::PaintType> for FillOrStrokeStyle {
    fn convert(self) -> vello_cpu::PaintType {
        use servo_canvas_traits::canvas::FillOrStrokeStyle::*;
        match self {
            Color(absolute_color) => vello_cpu::PaintType::Solid(absolute_color.convert()),
            LinearGradient(style) => {
                let start = kurbo::Point::new(style.x0, style.y0);
                let end = kurbo::Point::new(style.x1, style.y1);
                let mut gradient = peniko::Gradient::new_linear(start, end);
                gradient.stops = style.stops.convert();
                // Unlike in stylesheets.
                gradient.interpolation_alpha_space =
                    peniko::InterpolationAlphaSpace::Unpremultiplied;
                vello_cpu::PaintType::Gradient(gradient)
            },
            ConicGradient(style) => {
                let center = kurbo::Point::new(style.x, style.y);
                let start = style.angle.rem_euclid(std::f64::consts::TAU) as f32;
                let mut gradient =
                    peniko::Gradient::new_sweep(center, start, start + std::f32::consts::TAU);
                // Directions before the first one belong to the end of the turn.
                gradient.extend = peniko::Extend::Repeat;
                gradient.stops = style.stops.convert();
                // Unlike in stylesheets.
                gradient.interpolation_alpha_space =
                    peniko::InterpolationAlphaSpace::Unpremultiplied;
                vello_cpu::PaintType::Gradient(gradient)
            },
            RadialGradient(style) => {
                let center1 = kurbo::Point::new(style.x0, style.y0);
                let center2 = kurbo::Point::new(style.x1, style.y1);
                let mut gradient = peniko::Gradient::new_two_point_radial(
                    center1,
                    style.r0 as f32,
                    center2,
                    style.r1 as f32,
                );
                gradient.stops = style.stops.convert();
                // Unlike in stylesheets.
                gradient.interpolation_alpha_space =
                    peniko::InterpolationAlphaSpace::Unpremultiplied;
                vello_cpu::PaintType::Gradient(gradient)
            },
            Surface(surface_style) => {
                let pixmap = snapshot_as_pixmap(surface_style.surface_data.to_owned());
                vello_cpu::PaintType::Image(vello_cpu::Image {
                    image: vello_cpu::ImageSource::Pixmap(pixmap),
                    sampler: peniko::ImageSampler {
                        x_extend: if surface_style.repeat_x {
                            peniko::Extend::Repeat
                        } else {
                            peniko::Extend::Pad
                        },
                        y_extend: if surface_style.repeat_y {
                            peniko::Extend::Repeat
                        } else {
                            peniko::Extend::Pad
                        },
                        quality: peniko::ImageQuality::Low,
                        alpha: 1.0,
                    },
                })
            },
        }
    }
}

fn paint(style: FillOrStrokeStyle, alpha: f64) -> vello_cpu::PaintType {
    assert!((0.0..=1.0).contains(&alpha));
    let paint = style.convert();
    if alpha == 1.0 {
        paint
    } else {
        match paint {
            vello_cpu::PaintType::Solid(alpha_color) => {
                vello_cpu::PaintType::Solid(alpha_color.multiply_alpha(alpha as f32))
            },
            vello_cpu::PaintType::Gradient(gradient) => {
                vello_cpu::PaintType::Gradient(gradient.multiply_alpha(alpha as f32))
            },
            vello_cpu::PaintType::Image(mut image) => {
                match &mut image.image {
                    vello_cpu::ImageSource::Pixmap(pixmap) => Arc::get_mut(pixmap)
                        .expect("pixmap should not be shared with anyone at this point")
                        .multiply_alpha((alpha * 255.0) as u8),
                    vello_cpu::ImageSource::OpaqueId { .. } => unimplemented!(),
                };
                vello_cpu::PaintType::Image(image)
            },
        }
    }
}
