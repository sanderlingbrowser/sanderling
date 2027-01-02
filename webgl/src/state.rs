//! Everything that a context remembers.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use glow::*;
use rustc_hash::FxHashMap;
use sanderling_picture::{Chain, Finishing};

use crate::buffer::SharedBuffer;
use crate::context::ContextOptions;
use crate::copies::{Clear, ClearColor};
use crate::draw::PassState;
use crate::format::{Kind, Store};
use crate::framebuffer::{Framebuffer, MAX_COLORS, Renderbuffer, SharedTexture, Source, Targets};
use crate::gpu::{Gpu, Recorder};
use crate::pipeline::Pipelines;
use crate::program::{Linked, ProgramObject, ShaderObject};
use crate::texture::{
    self, Attachment, Blanks, Sampled, SamplerCache, SamplerState, Texture, Unpack,
};
use crate::vertices::{Constant, Converted, MAX_ATTRIBUTES, VertexArray};

pub const MAX_UNITS: usize = 64;
pub const MAX_UNIFORM_BINDINGS: usize = 36;
pub const MAX_FEEDBACK_BUFFERS: usize = 4;

/// Uploads that may wait in main memory before they are sent. Sending gives the memory back.
pub const MAX_STAGED: u64 = 32 << 20;

/// Bind groups that were not used for this many batches go.
const GROUP_AGE: u64 = 200;

/// Batches between two looks for memory that nothing needs.
const TIDY_EVERY: u64 = 64;

/// Bytes of replaced textures that bind groups may hold for a while.
const MAX_REPLACED: u64 = 32 << 20;

#[derive(Default)]
pub struct Unit {
    pub d2: Option<(u32, SharedTexture)>,
    pub cube: Option<(u32, SharedTexture)>,
    pub d3: Option<(u32, SharedTexture)>,
    pub array: Option<(u32, SharedTexture)>,
    pub sampler: Option<Rc<RefCell<SamplerState>>>,
}

impl Unit {
    pub fn slot(&mut self, target: u32) -> Option<&mut Option<(u32, SharedTexture)>> {
        Some(match target {
            TEXTURE_2D => &mut self.d2,
            TEXTURE_CUBE_MAP | TEXTURE_CUBE_MAP_POSITIVE_X..=TEXTURE_CUBE_MAP_NEGATIVE_Z => {
                &mut self.cube
            }
            TEXTURE_3D => &mut self.d3,
            TEXTURE_2D_ARRAY => &mut self.array,
            _ => return None,
        })
    }
}

/// Part of a buffer at an indexed binding point.
#[derive(Clone)]
pub struct Range {
    pub buffer: SharedBuffer,
    pub offset: u64,
    /// `None` for all of it.
    pub size: Option<u64>,
}

#[derive(Default)]
pub struct Feedback {
    pub buffers: [Option<Range>; MAX_FEEDBACK_BUFFERS],
    pub active: bool,
    pub paused: bool,
    pub mode: u32,
    /// Vertices that have been written since glBeginTransformFeedback.
    pub written: u64,
}

/// An occlusion query, or a count of primitives.
#[derive(Default)]
pub struct Query {
    pub set: Option<wgpu::QuerySet>,
    /// How many passes it covered. Each has a result of its own.
    pub parts: u32,
    pub result: Arc<QueryResult>,
    /// Primitives, for transform feedback.
    pub count: u32,
}

/// Results that the graphics card writes and that nobody has asked back yet.
pub struct Waiting {
    buffer: wgpu::Buffer,
    result: Arc<QueryResult>,
}

impl Query {
    pub fn start(&mut self, gpu: &Gpu) {
        self.set = Some(gpu.device.create_query_set(&wgpu::QuerySetDescriptor {
            label: None,
            ty: wgpu::QueryType::Occlusion,
            count: QUERY_PARTS,
        }));
    }

    /// The pass has ended. Returns what to read later, if the result is not known yet.
    pub fn end(&mut self, recorder: &mut Recorder) -> Option<Waiting> {
        let Some(set) = self.set.take() else {
            self.result.set(self.count);
            return None;
        };
        if self.parts == 0 || self.parts > QUERY_PARTS {
            self.result.set(self.parts.min(1));
            return None;
        }
        let size = u64::from(self.parts) * 8;
        let device = recorder.gpu().device.clone();
        let buffer = |usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("query"),
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        let resolved = buffer(wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC);
        let mapped = buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
        let encoder = recorder.main();
        encoder.resolve_query_set(&set, 0..self.parts, &resolved, 0);
        encoder.copy_buffer_to_buffer(&resolved, 0, &mapped, 0, size);
        Some(Waiting {
            buffer: mapped,
            result: self.result.clone(),
        })
    }
}

#[derive(Default)]
pub struct QueryResult {
    pub ready: AtomicBool,
    pub value: AtomicU32,
}

impl QueryResult {
    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub fn get(&self) -> u32 {
        self.value.load(Ordering::Relaxed)
    }

    pub fn set(&self, value: u32) {
        self.value.store(value, Ordering::Relaxed);
        self.ready.store(true, Ordering::Release);
    }
}

/// Passes that one occlusion query can cover. With more, everything counts as visible.
pub const QUERY_PARTS: u32 = 32;

#[derive(Clone, Copy)]
pub struct StencilFace {
    pub function: u32,
    pub reference: i32,
    pub read_mask: u32,
    pub write_mask: u32,
    pub fail: u32,
    pub depth_fail: u32,
    pub pass: u32,
}

impl Default for StencilFace {
    fn default() -> Self {
        Self {
            function: ALWAYS,
            reference: 0,
            read_mask: u32::MAX,
            write_mask: u32::MAX,
            fail: KEEP,
            depth_fail: KEEP,
            pass: KEEP,
        }
    }
}

/// What glEnable, glBlendFunc and the like set.
pub struct Raster {
    pub blend: bool,
    pub blend_equation: [u32; 2],
    /// Source and destination, for colour and for alpha.
    pub blend_function: [u32; 4],
    pub blend_color: [f32; 4],
    pub color_mask: [bool; 4],
    pub clear_color: [f32; 4],
    pub clear_depth: f32,
    pub clear_stencil: i32,
    pub depth_test: bool,
    pub depth_function: u32,
    pub depth_mask: bool,
    pub depth_range: [f32; 2],
    pub stencil_test: bool,
    /// Front and back.
    pub stencil: [StencilFace; 2],
    pub cull: bool,
    pub cull_face: u32,
    pub front_face: u32,
    pub offset_fill: bool,
    pub offset: [f32; 2],
    pub scissor_test: bool,
    pub scissor: [i32; 4],
    pub viewport: [i32; 4],
    pub dither: bool,
    pub discard: bool,
    pub alpha_to_coverage: bool,
    pub sample_coverage: bool,
    pub sample_coverage_value: (f32, bool),
    pub line_width: f32,
}

impl Raster {
    fn new(size: [u32; 2]) -> Self {
        let all = [0, 0, size[0] as i32, size[1] as i32];
        Self {
            blend: false,
            blend_equation: [FUNC_ADD; 2],
            blend_function: [ONE, ZERO, ONE, ZERO],
            blend_color: [0.; 4],
            color_mask: [true; 4],
            clear_color: [0.; 4],
            clear_depth: 1.,
            clear_stencil: 0,
            depth_test: false,
            depth_function: LESS,
            depth_mask: true,
            depth_range: [0., 1.],
            stencil_test: false,
            stencil: Default::default(),
            cull: false,
            cull_face: BACK,
            front_face: CCW,
            offset_fill: false,
            offset: [0.; 2],
            scissor_test: false,
            scissor: all,
            viewport: all,
            dither: true,
            discard: false,
            alpha_to_coverage: false,
            sample_coverage: false,
            sample_coverage_value: (1., false),
            line_width: 1.,
        }
    }

    pub fn color_writes(&self) -> wgpu::ColorWrites {
        let [r, g, b, a] = self.color_mask;
        let mut mask = wgpu::ColorWrites::empty();
        mask.set(wgpu::ColorWrites::RED, r);
        mask.set(wgpu::ColorWrites::GREEN, g);
        mask.set(wgpu::ColorWrites::BLUE, b);
        mask.set(wgpu::ColorWrites::ALPHA, a);
        mask
    }
}

/// The canvas.
pub struct DrawingBuffer {
    pub color: Attachment,
    pub targets: Rc<Targets>,
    /// Without colour, for glDrawBuffers(NONE).
    pub targets_without_color: Option<Rc<Targets>>,
    /// One sample for each pixel, for reading.
    resolved: Option<Attachment>,
    pub draws: bool,
    pub reads: bool,
}

/// Clears that have not happened yet, since a pass can begin with them for nothing.
pub struct Pending {
    pub targets: Rc<Targets>,
    pub colors: [Option<wgpu::Color>; MAX_COLORS],
    pub depth: Option<f32>,
    pub stencil: Option<u32>,
}

/// What the textures of the last draw were found to be. It holds for the next one if nothing
/// has changed.
#[derive(Default)]
pub struct BoundTextures {
    pub epoch: u64,
    pub batch: u64,
    pub program: u64,
    pub targets: u64,
    pub key: Vec<u64>,
    pub slots: Vec<crate::pipeline::Slot>,
    pub views: Vec<(Sampled, wgpu::Sampler)>,
}

pub struct State {
    pub gpu: Rc<Gpu>,
    pub recorder: Recorder,
    pub options: ContextOptions,
    pub chain: Chain,
    pub error: u32,
    next_name: u32,
    /// For the next object, in place of `next_name`.
    pub given_name: Option<u32>,
    pub next_serial: u64,

    pub buffers: FxHashMap<u32, SharedBuffer>,
    pub textures: FxHashMap<u32, SharedTexture>,
    pub renderbuffers: FxHashMap<u32, Rc<RefCell<Renderbuffer>>>,
    pub framebuffers: FxHashMap<u32, Rc<RefCell<Framebuffer>>>,
    pub vertex_arrays: FxHashMap<u32, VertexArray>,
    pub shaders: FxHashMap<u32, Rc<RefCell<ShaderObject>>>,
    pub programs: FxHashMap<u32, ProgramObject>,
    pub samplers: FxHashMap<u32, Rc<RefCell<SamplerState>>>,
    pub queries: FxHashMap<u32, Query>,
    pub feedbacks: FxHashMap<u32, Feedback>,
    pub fences: FxHashMap<usize, Arc<AtomicBool>>,

    /// By target, apart from ELEMENT_ARRAY_BUFFER, which is part of the vertex array.
    pub bound: FxHashMap<u32, SharedBuffer>,
    pub uniform_buffers: Vec<Option<Range>>,
    pub feedback: u32,
    pub vertex_array: u32,
    pub constants: [Constant; MAX_ATTRIBUTES],
    pub units: Vec<Unit>,
    pub active_unit: usize,
    pub draw_framebuffer: u32,
    pub read_framebuffer: u32,
    pub renderbuffer: u32,
    pub program: u32,
    pub linked: Option<Rc<Linked>>,
    pub active_queries: FxHashMap<u32, u32>,
    pub waiting_queries: Vec<Waiting>,
    pub hints: FxHashMap<u32, u32>,
    pub unpack: Unpack,
    pub pack: Unpack,
    pub raster: Raster,
    pub drawing_buffer: DrawingBuffer,

    pub pending: Option<Pending>,
    pub pass: PassState,
    pub pipelines: Pipelines,
    pub sampler_cache: SamplerCache,
    pub blanks: Blanks,
    /// Counts what may change the textures of a draw.
    pub texture_epoch: u64,
    pub bound_textures: BoundTextures,
    pub counted: FxHashMap<(u32, u32), Converted>,
    /// Something with much memory is gone, which bind groups may still hold.
    pub purge: bool,
    /// The batch in which to look again for memory that nothing needs.
    next_tidy: u64,
    frames: crate::stats::Frames,
}

impl State {
    pub fn new(gpu: &Rc<Gpu>, options: ContextOptions) -> Result<Self, String> {
        let mut recorder = Recorder::new(gpu.clone());
        let mut next_serial = 1;
        let drawing_buffer = drawing_buffer(&mut recorder, &options, &mut next_serial)
            .ok_or("There is not enough memory for the canvas")?;
        let mut state = Self {
            chain: Chain::new(&gpu.exporter),
            gpu: gpu.clone(),
            recorder,
            error: NO_ERROR,
            next_name: 0,
            given_name: None,
            next_serial,
            buffers: FxHashMap::default(),
            textures: FxHashMap::default(),
            renderbuffers: FxHashMap::default(),
            framebuffers: FxHashMap::default(),
            vertex_arrays: FxHashMap::from_iter([(0, VertexArray::default())]),
            shaders: FxHashMap::default(),
            programs: FxHashMap::default(),
            samplers: FxHashMap::default(),
            queries: FxHashMap::default(),
            feedbacks: FxHashMap::from_iter([(0, Feedback::default())]),
            fences: FxHashMap::default(),
            bound: FxHashMap::default(),
            uniform_buffers: vec![None; MAX_UNIFORM_BINDINGS],
            feedback: 0,
            vertex_array: 0,
            constants: Default::default(),
            units: std::iter::repeat_with(Unit::default)
                .take(MAX_UNITS)
                .collect(),
            active_unit: 0,
            draw_framebuffer: 0,
            read_framebuffer: 0,
            renderbuffer: 0,
            program: 0,
            linked: None,
            active_queries: FxHashMap::default(),
            waiting_queries: Vec::new(),
            hints: FxHashMap::default(),
            unpack: Unpack::default(),
            pack: Unpack::default(),
            raster: Raster::new(options.size),
            drawing_buffer,
            pending: None,
            pass: PassState::default(),
            pipelines: Pipelines::default(),
            sampler_cache: SamplerCache::default(),
            blanks: Blanks::default(),
            texture_epoch: 1,
            bound_textures: BoundTextures::default(),
            counted: FxHashMap::default(),
            purge: false,
            next_tidy: TIDY_EVERY,
            frames: Default::default(),
            options,
        };
        state.clear_drawing_buffer();
        Ok(state)
    }

    pub fn name(&mut self) -> u32 {
        self.given_name.take().unwrap_or_else(|| {
            self.next_name += 1;
            self.next_name
        })
    }

    pub fn serial(&mut self) -> u64 {
        self.next_serial += 1;
        self.next_serial
    }

    /// Keeps the first error until the page asks for it.
    pub fn check(&mut self, result: Result<(), u32>) {
        if let Err(error) = result
            && self.error == NO_ERROR
        {
            log::debug!("WebGL error {error:#x}");
            self.error = error;
        }
    }

    pub fn vertex_array(&mut self) -> &mut VertexArray {
        self.vertex_arrays.entry(self.vertex_array).or_default()
    }

    pub fn framebuffer(&self, target: u32) -> Option<Rc<RefCell<Framebuffer>>> {
        let name = if target == READ_FRAMEBUFFER {
            self.read_framebuffer
        } else {
            self.draw_framebuffer
        };
        self.framebuffers.get(&name).cloned()
    }

    pub fn texture(&mut self, target: u32) -> Result<SharedTexture, u32> {
        self.units[self.active_unit]
            .slot(target)
            .and_then(|slot| slot.as_ref())
            .map(|(_, texture)| texture.clone())
            .ok_or(INVALID_OPERATION)
    }

    pub fn buffer(&mut self, target: u32) -> Result<SharedBuffer, u32> {
        if target == ELEMENT_ARRAY_BUFFER {
            return self.vertex_array().indices.clone().ok_or(INVALID_OPERATION);
        }
        self.bound.get(&target).cloned().ok_or(INVALID_OPERATION)
    }

    /// For commands that may touch what waits to be cleared.
    pub fn commands(&mut self) -> &mut Recorder {
        self.settle();
        if self.recorder.staged() > MAX_STAGED {
            self.submit();
        }
        &mut self.recorder
    }

    pub fn submit(&mut self) {
        self.recorder.submit();
        for Waiting { buffer, result } in self.waiting_queries.drain(..) {
            let mapped = buffer.clone();
            buffer.map_async(wgpu::MapMode::Read, .., move |outcome| {
                let any = outcome.is_ok()
                    && mapped
                        .get_mapped_range(..)
                        .is_ok_and(|bytes| bytes.iter().any(|byte| *byte != 0));
                result.set(any.into());
            });
        }
        // Gives staging memory back and tells about fences.
        let _ = self.gpu.device.poll(wgpu::PollType::Poll);
    }

    /// What drawing goes to. `None` if there is nothing.
    pub fn targets(&mut self) -> Option<Rc<Targets>> {
        if self.draw_framebuffer == 0 {
            return if self.drawing_buffer.draws {
                Some(self.drawing_buffer.targets.clone())
            } else {
                self.drawing_buffer.targets_without_color.clone()
            };
        }
        let framebuffer = self.framebuffers.get(&self.draw_framebuffer)?.clone();
        let mut framebuffer = framebuffer.borrow_mut();
        framebuffer.targets(&mut self.recorder, &mut self.next_serial)
    }

    /// The colour that glReadPixels and copies read, with one sample for each pixel.
    pub fn read_color(&mut self) -> Option<Attachment> {
        self.settle();
        if self.read_framebuffer != 0 {
            let framebuffer = self.framebuffers.get(&self.read_framebuffer)?.clone();
            return framebuffer
                .borrow()
                .read_color(&mut self.recorder)
                .filter(|attachment| attachment.samples <= 1);
        }
        if !self.drawing_buffer.reads {
            return None;
        }
        let color = self.drawing_buffer.color.clone();
        if color.samples <= 1 {
            return Some(color);
        }
        let [width, height] = color.size;
        if self.drawing_buffer.resolved.is_none() {
            self.drawing_buffer.resolved = texture::renderbuffer_storage(
                &mut self.recorder,
                0,
                color.format.gl,
                width,
                height,
            )
            .ok()?;
        }
        let resolved = self.drawing_buffer.resolved.clone()?;
        let all = [0, 0, width as i32, height as i32];
        let copier = self.recorder.copier.clone();
        copier.blit(
            &mut self.recorder,
            &color,
            &resolved,
            all,
            all,
            None,
            false,
            COLOR_BUFFER_BIT,
        );
        Some(resolved)
    }

    pub fn resize(&mut self, size: [u32; 2]) {
        self.settle();
        let before = std::mem::replace(&mut self.options.size, size);
        let (draws, reads) = (self.drawing_buffer.draws, self.drawing_buffer.reads);
        let new = drawing_buffer(&mut self.recorder, &self.options, &mut self.next_serial);
        let Some(new) = new else {
            log::error!("WebGL: there is not enough memory for a canvas of {size:?}");
            self.check(Err(OUT_OF_MEMORY));
            // Pictures for the painter must be as large as the buffer that stays.
            self.options.size = before;
            return;
        };
        self.drawing_buffer = DrawingBuffer {
            draws,
            reads,
            ..new
        };
        self.clear_drawing_buffer();
    }

    fn clear_drawing_buffer(&mut self) {
        self.settle();
        let targets = self.drawing_buffer.targets.clone();
        let mut colors = [None; MAX_COLORS];
        colors[0] = Some(wgpu::Color {
            a: if self.options.alpha { 0. } else { 1. },
            ..wgpu::Color::BLACK
        });
        self.pending = Some(Pending {
            targets,
            colors,
            depth: Some(1.),
            stencil: Some(0),
        });
    }

    /// The page is quiet: gives back what is only kept to be faster.
    pub fn rest(&mut self) {
        self.settle();
        self.submit();
        self.recorder.drop_staging();
        self.drawing_buffer.resolved = None;
        self.chain.rest();
        // Lets wgpu free what is no longer used.
        let _ = self.gpu.device.poll(wgpu::PollType::Poll);
    }

    /// Hands the canvas to the painter, who gets it when somebody has waited for the picture.
    pub fn present(&mut self) -> Option<Finishing> {
        self.frames.count(&self.gpu.device);
        self.settle();
        let mut finishing = None;
        self.chain.wait_for_room();
        if let Some(picture) = self.chain.next(self.options.size) {
            let color = &self.drawing_buffer.color;
            let encoder = self.recorder.main();
            if color.samples > 1 {
                let view = picture.create_view(&Default::default());
                encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("resolve"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &color.view,
                        depth_slice: None,
                        resolve_target: Some(&view),
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: if self.options.preserve_drawing_buffer {
                                wgpu::StoreOp::Store
                            } else {
                                wgpu::StoreOp::Discard
                            },
                        },
                    })],
                    ..Default::default()
                });
            } else {
                encoder.copy_texture_to_texture(
                    color.texture.as_image_copy(),
                    picture.as_image_copy(),
                    picture.size(),
                );
            }
            self.submit();
            finishing = self.chain.hand_over();
        } else {
            // Otherwise the commands pile up, and the page does not notice that nothing keeps up.
            self.recorder.finish();
        }
        if !self.options.preserve_drawing_buffer {
            self.clear_drawing_buffer();
        }
        let batch = self.recorder.batch();
        if self.recorder.replaced.get() > MAX_REPLACED {
            self.recorder.replaced.set(0);
            self.purge = true;
        }
        if std::mem::take(&mut self.purge) {
            self.bound_textures = BoundTextures::default();
            self.pipelines.forget_groups(batch.saturating_sub(1));
        }
        if batch >= self.next_tidy {
            self.next_tidy = batch + TIDY_EVERY;
            let before = batch.saturating_sub(GROUP_AGE);
            self.pipelines.forget_groups(before);
            for buffer in self.buffers.values() {
                buffer.borrow_mut().tidy(before);
            }
            self.recorder.trim();
        }
        finishing
    }

    /// The part of a target that glScissor leaves, or `None` for all of it.
    pub fn scissor(&self, size: [u32; 2]) -> Option<[i32; 4]> {
        if !self.raster.scissor_test {
            return None;
        }
        let [x, y, width, height] = self.raster.scissor;
        let covers = x <= 0
            && y <= 0
            && x.saturating_add(width) >= size[0] as i32
            && y.saturating_add(height) >= size[1] as i32;
        (!covers).then_some(self.raster.scissor)
    }

    /// Clears attachments of the current framebuffer: colours by number, depth and stencil.
    pub fn clear(
        &mut self,
        color: Option<(ClearColor, u32)>,
        depth: Option<f32>,
        stencil: Option<i32>,
    ) -> Result<(), u32> {
        let targets = self.targets().ok_or(INVALID_FRAMEBUFFER_OPERATION)?;
        if self.raster.discard {
            return Ok(());
        }
        let scissor = self.scissor(targets.size);
        let mask = self.raster.color_writes();
        let mut masks = [wgpu::ColorWrites::empty(); MAX_COLORS];
        let mut colors = [None; MAX_COLORS];
        let mut whole = scissor.is_none();
        if let Some((value, numbers)) = color {
            for (at, attachment) in targets.colors.iter().enumerate() {
                let Some(attachment) = attachment else {
                    continue;
                };
                let format = &attachment.format;
                let fits = match value {
                    ClearColor::Float(_) => format.kind == Kind::Float,
                    ClearColor::Int(_) => format.kind == Kind::Int,
                    ClearColor::Uint(_) => format.kind == Kind::Uint,
                };
                masks[at] = mask & format.color_mask;
                if numbers & 1 << at == 0 || !fits || masks[at].is_empty() {
                    masks[at] = wgpu::ColorWrites::empty();
                    continue;
                }
                whole &= masks[at] == format.color_mask
                    && matches!(format.store, Store::Rgba | Store::Rgb);
                let [r, g, b, a] = match value {
                    ClearColor::Float(value) => value.map(f64::from),
                    ClearColor::Int(value) => value.map(f64::from),
                    ClearColor::Uint(value) => value.map(f64::from),
                };
                let a = match (format.store, value) {
                    (Store::Rgb, _) => 1.,
                    _ => a,
                };
                colors[at] = Some(wgpu::Color { r, g, b, a });
            }
        }
        let format = targets
            .depth_stencil
            .as_ref()
            .map(|target| target.format.kind);
        let depth = depth.filter(|_| {
            self.raster.depth_mask && matches!(format, Some(Kind::Depth | Kind::DepthStencil))
        });
        let stencil_mask = self.raster.stencil[0].write_mask & 0xff;
        let stencil = stencil
            .filter(|_| {
                stencil_mask != 0 && matches!(format, Some(Kind::Stencil | Kind::DepthStencil))
            })
            .map(|value| value as u32 & 0xff);
        whole &= stencil.is_none() || stencil_mask == 0xff;
        if colors.iter().all(Option::is_none) && depth.is_none() && stencil.is_none() {
            return Ok(());
        }
        if whole {
            self.recorder.end_pass();
            if self
                .pending
                .as_ref()
                .is_some_and(|p| p.targets.id != targets.id)
            {
                self.settle();
                self.recorder.end_pass();
            }
            let pending = self.pending.get_or_insert_with(|| Pending {
                targets,
                colors: [None; MAX_COLORS],
                depth: None,
                stencil: None,
            });
            for (waiting, color) in pending.colors.iter_mut().zip(colors) {
                *waiting = color.or(*waiting);
            }
            pending.depth = depth.or(pending.depth);
            pending.stencil = stencil.or(pending.stencil);
            return Ok(());
        }
        self.open_pass(&targets);
        let clear = Clear {
            color: color.map_or(ClearColor::Float([0.; 4]), |(value, _)| value),
            masks,
            depth,
            stencil: stencil.map(|value| (value, stencil_mask)),
        };
        let mut formats = crate::copies::Targets {
            colors: [None; MAX_COLORS],
            depth_stencil: targets.depth_stencil.as_ref().map(|t| t.format.wgpu),
            samples: targets.samples,
        };
        for (format, target) in formats.colors.iter_mut().zip(&targets.colors) {
            *format = target.as_ref().map(|target| target.format.wgpu);
        }
        let all = [0, 0, targets.size[0] as i32, targets.size[1] as i32];
        let copier = self.recorder.copier.clone();
        if let Some(pass) = &mut self.recorder.pass {
            copier.clear_in_pass(
                &self.gpu.device,
                pass,
                &formats,
                targets.size,
                scissor.unwrap_or(all),
                &clear,
            );
        }
        // It has set a pipeline and more of its own.
        self.pass = PassState::new(targets.id);
        Ok(())
    }

    /// Takes a deleted texture or renderbuffer out of the framebuffers that are bound.
    pub fn detach(&mut self, name: u32, is_texture: bool) {
        for framebuffer in [self.draw_framebuffer, self.read_framebuffer] {
            let Some(framebuffer) = self.framebuffers.get(&framebuffer) else {
                continue;
            };
            let mut framebuffer = framebuffer.borrow_mut();
            let attachments = (0..MAX_COLORS as u32)
                .map(|at| COLOR_ATTACHMENT0 + at)
                .chain([DEPTH_ATTACHMENT, STENCIL_ATTACHMENT]);
            for attachment in attachments {
                let gone = framebuffer.source(attachment).is_some_and(|source| {
                    source.id() == name && matches!(source, Source::Texture { .. }) == is_texture
                });
                if gone {
                    framebuffer.attach(attachment, None);
                }
            }
        }
    }

    pub fn new_texture(&self, target: u32) -> Texture {
        let mut texture = Texture::new(target);
        texture.strict_sizes = !self.options.webgl2;
        texture
    }
}

fn drawing_buffer(
    recorder: &mut Recorder,
    options: &ContextOptions,
    next_serial: &mut u64,
) -> Option<DrawingBuffer> {
    let [width, height] = options.size;
    let samples = if options.antialias { 4 } else { 0 };
    let format = if options.alpha { RGBA8 } else { RGB8 };
    let color = texture::renderbuffer_storage(recorder, samples, format, width, height).ok()??;
    let depth_stencil = match (options.depth, options.stencil) {
        (false, false) => None,
        (true, false) => Some(DEPTH_COMPONENT24),
        _ => Some(DEPTH24_STENCIL8),
    };
    let depth_stencil = match depth_stencil {
        Some(format) => {
            texture::renderbuffer_storage(recorder, samples, format, width, height).ok()?
        }
        None => None,
    };
    *next_serial += 2;
    let targets = Targets::new(
        vec![Some(color.clone())],
        depth_stencil.clone(),
        *next_serial,
    )?;
    let without_color = Targets::new(Vec::new(), depth_stencil, *next_serial - 1);
    Some(DrawingBuffer {
        color,
        targets: Rc::new(targets),
        targets_without_color: without_color.map(Rc::new),
        resolved: None,
        draws: true,
        reads: true,
    })
}
