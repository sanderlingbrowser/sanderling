//! What a draw needs besides its data: pipelines, layouts and bind groups, each made once.

use std::num::NonZeroU64;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use glow::*;
use rustc_hash::FxHashMap;
use sanderling_shader::{FragmentVariant, InputKind, VertexVariant};
use wgpu::{
    BlendFactor, BlendOperation, CompareFunction, StencilOperation, TextureSampleType,
    TextureViewDimension,
};

use crate::foresight::Foresight;
use crate::framebuffer::MAX_COLORS;
use crate::gpu::Gpu;
use crate::program::{Linked, Parts};
use crate::stats;
use crate::vertices::MAX_ATTRIBUTES;

/// How a texture is bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Slot {
    pub sample_type: TextureSampleType,
    pub dimension: TextureViewDimension,
    pub stages: wgpu::ShaderStages,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VertexSlot {
    pub location: u32,
    pub format: wgpu::VertexFormat,
    pub kind: InputKind,
    pub stride: u32,
    pub offset: u32,
    pub instanced: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ColorSlot {
    pub format: wgpu::TextureFormat,
    pub mask: wgpu::ColorWrites,
    pub blend: Option<wgpu::BlendState>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DepthSlot {
    pub format: wgpu::TextureFormat,
    pub write: bool,
    pub compare: CompareFunction,
    pub stencil: wgpu::StencilState,
    /// Constant and slope (as bits).
    pub bias: (i32, u32),
}

/// Everything that goes into a pipeline.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub program: u64,
    pub vertices: [Option<VertexSlot>; MAX_ATTRIBUTES],
    pub topology: wgpu::PrimitiveTopology,
    pub strip: Option<wgpu::IndexFormat>,
    pub front: wgpu::FrontFace,
    pub cull: Option<wgpu::Face>,
    pub colors: [Option<ColorSlot>; MAX_COLORS],
    pub color_count: u8,
    pub depth: Option<DepthSlot>,
    pub samples: u32,
    pub alpha_to_coverage: bool,
    pub textures: Vec<Slot>,
    pub feedback: bool,
}

struct Cached {
    group: wgpu::BindGroup,
    used: u64,
}

/// Made by whoever comes first: a draw, or a thread that prepares it. The other one waits.
type Making = Arc<OnceLock<Option<Arc<wgpu::RenderPipeline>>>>;

struct Known {
    pipeline: Making,
    /// Whether something was drawn with it.
    used: bool,
}

/// How many pipelines a context keeps. A page can make one for each value of some states.
const MAX_PIPELINES: usize = 2048;

#[derive(Default)]
pub struct Pipelines {
    pipelines: FxHashMap<Key, Known>,
    foresight: Foresight,
    texture_layouts: FxHashMap<Vec<Slot>, wgpu::BindGroupLayout>,
    groups: FxHashMap<Vec<u64>, Cached>,
    feedback_layouts: FxHashMap<usize, wgpu::BindGroupLayout>,
}

impl Pipelines {
    pub fn texture_layout(&mut self, gpu: &Gpu, slots: &[Slot]) -> &wgpu::BindGroupLayout {
        if !self.texture_layouts.contains_key(slots) {
            let entries: Vec<_> = slots
                .iter()
                .enumerate()
                .flat_map(|(at, slot)| {
                    let entry = |binding: usize, ty| wgpu::BindGroupLayoutEntry {
                        binding: binding as u32,
                        visibility: slot.stages,
                        ty,
                        count: None,
                    };
                    let sampler = match slot.sample_type {
                        TextureSampleType::Depth => wgpu::SamplerBindingType::Comparison,
                        TextureSampleType::Float { filterable: true } => {
                            wgpu::SamplerBindingType::Filtering
                        }
                        _ => wgpu::SamplerBindingType::NonFiltering,
                    };
                    [
                        entry(
                            at * 2,
                            wgpu::BindingType::Texture {
                                sample_type: slot.sample_type,
                                view_dimension: slot.dimension,
                                multisampled: false,
                            },
                        ),
                        entry(at * 2 + 1, wgpu::BindingType::Sampler(sampler)),
                    ]
                })
                .collect();
            let layout = gpu
                .device
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("textures"),
                    entries: &entries,
                });
            self.texture_layouts.insert(slots.to_vec(), layout);
        }
        &self.texture_layouts[slots]
    }

    /// The buffers of transform feedback, and at binding 8 the numbers that go with them.
    pub fn feedback_layout(&mut self, gpu: &Gpu, buffers: usize) -> &wgpu::BindGroupLayout {
        self.feedback_layouts.entry(buffers).or_insert_with(|| {
            let entry = |binding, ty, has_dynamic_offset, size| wgpu::BindGroupLayoutEntry {
                binding,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty,
                    has_dynamic_offset,
                    min_binding_size: NonZeroU64::new(size),
                },
                count: None,
            };
            let storage = wgpu::BufferBindingType::Storage { read_only: false };
            let entries: Vec<_> = (0..buffers as u32)
                .map(|at| entry(at, storage, false, 4))
                .chain([entry(8, wgpu::BufferBindingType::Uniform, true, 16)])
                .collect();
            gpu.device
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("feedback"),
                    entries: &entries,
                })
        })
    }

    pub fn group(
        &mut self,
        key: &[u64],
        batch: u64,
        make: impl FnOnce() -> wgpu::BindGroup,
    ) -> &wgpu::BindGroup {
        if !self.groups.contains_key(key) {
            self.groups.insert(
                key.to_vec(),
                Cached {
                    group: make(),
                    used: batch,
                },
            );
        }
        let cached = self.groups.get_mut(key).unwrap();
        cached.used = batch;
        &cached.group
    }

    /// Lets go of groups, which keep their textures and buffers in memory.
    pub fn forget_groups(&mut self, before: u64) {
        self.groups.retain(|_, cached| cached.used >= before);
    }

    pub fn forget_program(&mut self, program: u64) {
        self.pipelines.retain(|key, _| key.program != program);
        self.foresight.forget(program);
    }

    /// Prepares a new program for what will probably be drawn with it.
    pub fn expect(&mut self, gpu: &Gpu, linked: &Rc<Linked>) {
        if !gpu.helpers.are_there() {
            return;
        }
        self.foresight.expect(linked.clone());
        if let Some(key) = self.foresight.guess(linked) {
            self.prepare(gpu, linked, key);
        }
    }

    fn prepare(&mut self, gpu: &Gpu, linked: &Linked, key: Key) {
        if self.pipelines.contains_key(&key) {
            return;
        }
        let textures = self.texture_layout(gpu, &key.textures).clone();
        let pipeline = Making::default();
        let making = Arc::downgrade(&pipeline);
        let (device, parts, wanted) = (gpu.device.clone(), linked.parts.clone(), key.clone());
        let cache = gpu.pipeline_cache.clone();
        gpu.helpers.run(move || {
            // The program may be gone, or drawn with in another way.
            let Some(making) = making.upgrade() else {
                return;
            };
            making.get_or_init(|| {
                // If the guess is wrong, that is no error of the page.
                let errors = device.push_error_scope(wgpu::ErrorFilter::Validation);
                let made = create(&device, cache.as_ref(), &parts, &wanted, &textures, None);
                match pollster::block_on(errors.pop()) {
                    None => made.map(Arc::new),
                    Some(error) => {
                        log::debug!("WebGL: prepared in vain: {error}");
                        None
                    }
                }
            });
        });
        self.pipelines.insert(
            key,
            Known {
                pipeline,
                used: false,
            },
        );
    }

    pub fn get(
        &mut self,
        gpu: &Gpu,
        linked: &Linked,
        key: &Key,
    ) -> Option<Arc<wgpu::RenderPipeline>> {
        if let Some(known) = self.pipelines.get(key)
            && known.used
        {
            return known.pipeline.get()?.clone();
        }
        let foreseen = self.pipelines.get(key).map(|known| known.pipeline.clone());
        let textures = self.texture_layout(gpu, &key.textures).clone();
        let feedback = key.feedback.then(|| {
            self.feedback_layout(gpu, linked.program.feedback_strides.len())
                .clone()
        });
        let make = || {
            create(
                &gpu.device,
                gpu.pipeline_cache.as_ref(),
                &linked.parts,
                key,
                &textures,
                feedback.as_ref(),
            )
            .map(Arc::new)
        };
        let made =
            foreseen.and_then(|making| stats::FORESEEN.time(|| making.get_or_init(make).clone()));
        let made = made.or_else(|| stats::PIPELINES.time(make));
        if self.foresight.is_new(linked.serial) {
            // What else was prepared for this program was a wrong guess.
            self.pipelines
                .retain(|known, _| known.program != linked.serial);
        }
        if self.pipelines.len() >= MAX_PIPELINES {
            self.pipelines.clear();
        }
        self.pipelines.insert(
            key.clone(),
            Known {
                pipeline: Arc::new(made.clone().into()),
                used: true,
            },
        );
        if gpu.helpers.are_there() {
            for (linked, key) in self.foresight.learn(linked, key) {
                self.prepare(gpu, &linked, key);
            }
        }
        made
    }
}

fn create(
    device: &wgpu::Device,
    cache: Option<&wgpu::PipelineCache>,
    parts: &Parts,
    key: &Key,
    textures: &wgpu::BindGroupLayout,
    feedback: Option<&wgpu::BindGroupLayout>,
) -> Option<wgpu::RenderPipeline> {
    let points = key.topology == wgpu::PrimitiveTopology::PointList;
    let mut inputs = [InputKind::Float; MAX_ATTRIBUTES];
    for slot in key.vertices.iter().flatten() {
        inputs[slot.location as usize] = slot.kind;
    }
    let vertex = parts.vertex_module(
        device,
        &VertexVariant {
            inputs,
            feedback: key.feedback,
            point_size: points,
        },
    )?;
    let outputs = key
        .colors
        .iter()
        .enumerate()
        .filter(|(_, color)| color.is_some_and(|color| !color.mask.is_empty()))
        // Pages draw the depth of leaves without their colour, and the alpha of the first output
        // then still says which samples are covered.
        .fold(u32::from(key.alpha_to_coverage), |bits, (at, _)| {
            bits | 1 << at
        });
    let fragment = parts.fragment_module(
        device,
        &FragmentVariant {
            point_coord: points,
            outputs,
        },
    )?;
    let layouts = [Some(&parts.uniform_layout), Some(textures), feedback];
    let count = if key.feedback { 3 } else { 2 };
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &layouts[..count],
        immediate_size: 0,
    });
    let attributes = key.vertices.map(|slot| {
        slot.map(|slot| {
            [wgpu::VertexAttribute {
                format: slot.format,
                offset: slot.offset.into(),
                shader_location: slot.location,
            }]
        })
    });
    let buffers: Vec<_> = key
        .vertices
        .iter()
        .zip(&attributes)
        .filter_map(|(slot, attributes)| {
            let slot = slot.as_ref()?;
            Some(Some(wgpu::VertexBufferLayout {
                array_stride: slot.stride.into(),
                step_mode: if slot.instanced {
                    wgpu::VertexStepMode::Instance
                } else {
                    wgpu::VertexStepMode::Vertex
                },
                attributes: attributes.as_ref()?,
            }))
        })
        .collect();
    let targets = key.colors.map(|color| {
        color.map(|color| wgpu::ColorTargetState {
            format: color.format,
            blend: color.blend,
            write_mask: color.mask,
        })
    });
    Some(
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: None,
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &vertex,
                entry_point: Some("main"),
                compilation_options: options(),
                buffers: &buffers,
            },
            primitive: wgpu::PrimitiveState {
                topology: key.topology,
                strip_index_format: key.strip,
                front_face: key.front,
                cull_mode: key.cull,
                ..Default::default()
            },
            depth_stencil: key.depth.clone().map(|depth| wgpu::DepthStencilState {
                format: depth.format,
                depth_write_enabled: Some(depth.write),
                depth_compare: Some(depth.compare),
                stencil: depth.stencil,
                bias: wgpu::DepthBiasState {
                    constant: depth.bias.0,
                    slope_scale: f32::from_bits(depth.bias.1),
                    clamp: 0.,
                },
            }),
            multisample: wgpu::MultisampleState {
                count: key.samples,
                alpha_to_coverage_enabled: key.alpha_to_coverage,
                ..Default::default()
            },
            fragment: Some(wgpu::FragmentState {
                module: &fragment,
                entry_point: Some("main"),
                compilation_options: options(),
                targets: &targets[..key.color_count as usize],
            }),
            multiview_mask: None,
            cache,
        }),
    )
}

fn options() -> wgpu::PipelineCompilationOptions<'static> {
    wgpu::PipelineCompilationOptions {
        // wgpu clears textures and buffers itself; this is about workgroup memory only.
        zero_initialize_workgroup_memory: false,
        ..Default::default()
    }
}

pub fn compare(function: u32) -> CompareFunction {
    match function {
        NEVER => CompareFunction::Never,
        LESS => CompareFunction::Less,
        EQUAL => CompareFunction::Equal,
        LEQUAL => CompareFunction::LessEqual,
        GREATER => CompareFunction::Greater,
        NOTEQUAL => CompareFunction::NotEqual,
        GEQUAL => CompareFunction::GreaterEqual,
        _ => CompareFunction::Always,
    }
}

pub fn stencil_operation(operation: u32) -> StencilOperation {
    match operation {
        ZERO => StencilOperation::Zero,
        REPLACE => StencilOperation::Replace,
        INCR => StencilOperation::IncrementClamp,
        DECR => StencilOperation::DecrementClamp,
        INVERT => StencilOperation::Invert,
        INCR_WRAP => StencilOperation::IncrementWrap,
        DECR_WRAP => StencilOperation::DecrementWrap,
        _ => StencilOperation::Keep,
    }
}

pub fn blend_factor(factor: u32) -> BlendFactor {
    match factor {
        ZERO => BlendFactor::Zero,
        SRC_COLOR => BlendFactor::Src,
        ONE_MINUS_SRC_COLOR => BlendFactor::OneMinusSrc,
        DST_COLOR => BlendFactor::Dst,
        ONE_MINUS_DST_COLOR => BlendFactor::OneMinusDst,
        SRC_ALPHA => BlendFactor::SrcAlpha,
        ONE_MINUS_SRC_ALPHA => BlendFactor::OneMinusSrcAlpha,
        DST_ALPHA => BlendFactor::DstAlpha,
        ONE_MINUS_DST_ALPHA => BlendFactor::OneMinusDstAlpha,
        // Colour and alpha share one constant in wgpu. WebGL forbids to mix them in one
        // function, and `draw` sets the constant to match.
        CONSTANT_COLOR | CONSTANT_ALPHA => BlendFactor::Constant,
        ONE_MINUS_CONSTANT_COLOR | ONE_MINUS_CONSTANT_ALPHA => BlendFactor::OneMinusConstant,
        SRC_ALPHA_SATURATE => BlendFactor::SrcAlphaSaturated,
        _ => BlendFactor::One,
    }
}

pub fn blend_operation(operation: u32) -> BlendOperation {
    match operation {
        FUNC_SUBTRACT => BlendOperation::Subtract,
        FUNC_REVERSE_SUBTRACT => BlendOperation::ReverseSubtract,
        MIN => BlendOperation::Min,
        MAX => BlendOperation::Max,
        _ => BlendOperation::Add,
    }
}
