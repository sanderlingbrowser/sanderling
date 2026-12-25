//! Copies between attachments, clears of parts of them, mipmaps, and reads by the page.

use std::cell::RefCell;

use glow::*;
use rustc_hash::FxHashMap;
use wgpu::{ColorWrites, TextureFormat as F, TextureSampleType as SampleType};

use crate::format::{Format, Kind, Store};
use crate::gpu::{Gpu, Recorder, Use};
use crate::pixels;
use crate::texture::Attachment;

/// The value for glClear and glClearBuffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClearColor {
    Float([f32; 4]),
    Int([i32; 4]),
    Uint([u32; 4]),
}

#[derive(Clone, Copy, Debug)]
pub struct Clear {
    pub color: ClearColor,
    /// What to write of each colour attachment: glColorMask and the format's `color_mask`.
    /// Attachments whose type is not that of the colour stay as they are.
    pub masks: [ColorWrites; 8],
    pub depth: Option<f32>,
    /// Value and write mask.
    pub stencil: Option<(u32, u32)>,
}

/// The attachments of a render pass, as pipelines see them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Targets {
    pub colors: [Option<F>; 8],
    pub depth_stencil: Option<F>,
    pub samples: u32,
}

/// How the shader reads a pixel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Fetch {
    Nearest,
    Linear,
    /// The mean of four pixels, for mipmaps of formats that cannot be filtered.
    Box,
    /// Mean of this many samples, or the first one for depth, stencil and integers.
    Samples(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Output {
    Color(Store),
    Depth,
    /// Sets all bits to zero.
    NoStencil,
    /// Sets one bit where the source has it. Shaders cannot write a stencil value.
    StencilBit(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct CopyKey {
    fetch: Fetch,
    output: Output,
    scalar: &'static str,
    volume: bool,
    target: F,
    samples: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ClearKey {
    targets: Targets,
    scalar: &'static str,
    masks: [ColorWrites; 8],
    depth: bool,
    stencil: u32,
}

/// Copies and clears that need pipelines. Every `Recorder` has one.
#[derive(Default)]
pub struct Copier {
    copies: RefCell<FxHashMap<CopyKey, wgpu::RenderPipeline>>,
    clears: RefCell<FxHashMap<ClearKey, wgpu::RenderPipeline>>,
    linear: RefCell<Option<wgpu::Sampler>>,
}

const VERTEX: &str = "
@vertex fn vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return vec4f(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, DEPTH, 1.0);
}
";

/// What the shader needs to find its source pixel.
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct Place {
    /// Source = target * scale + offset.
    offset: [f32; 2],
    scale: [f32; 2],
    size: [f32; 2],
    /// Slice of a 3D texture; from 0 to 1 for linear filtering.
    slice: f32,
    unused: f32,
}

impl CopyKey {
    fn shader(&self) -> String {
        let t = self.scalar;
        let (kind, at) = match (self.fetch, self.volume) {
            (Fetch::Samples(_), _) => ("multisampled_2d", "vec2i(AT)"),
            (_, true) => ("3d", "vec3i(vec2i(AT), i32(place.slice))"),
            (_, false) => ("2d", "vec2i(AT)"),
        };
        let load = |place: &str, sample: &str| {
            format!("textureLoad(source, {}, {sample})", at.replace("AT", place))
        };
        let fetch = match self.fetch {
            Fetch::Nearest => load("spot", "0"),
            Fetch::Linear if self.volume => {
                "textureSampleLevel(source, linear, vec3f(spot / place.size, place.slice), 0.0)"
                    .into()
            }
            Fetch::Linear => "textureSampleLevel(source, linear, spot / place.size, 0.0)".into(),
            Fetch::Box => {
                let near = "max(spot - 0.5, vec2f(0.0))";
                let far = "min(spot + 0.5, place.size - 0.5)";
                let corner = |x: &str, y: &str| load(&format!("vec2f({x}.x, {y}.y)"), "0");
                format!(
                    "0.25 * ({} + {} + {} + {})",
                    corner(near, near),
                    corner(far, near),
                    corner(near, far),
                    corner(far, far)
                )
            }
            Fetch::Samples(count) if t == "f32" && matches!(self.output, Output::Color(_)) => {
                let all: Vec<_> = (0..count)
                    .map(|sample| load("spot", &sample.to_string()))
                    .collect();
                format!("({}) / {count}.0", all.join(" + "))
            }
            Fetch::Samples(_) => load("spot", "0"),
        };
        let (result, value) = match self.output {
            Output::Color(store) => (
                format!("@location(0) vec4<{t}>"),
                match store {
                    Store::Rgba => "c".into(),
                    Store::Rgb => format!("vec4<{t}>(c.rgb, {t}(1))"),
                    Store::Luminance => "c.rrrr".into(),
                    Store::Alpha => "c.aaaa".into(),
                    Store::LuminanceAlpha => "c.raaa".into(),
                    Store::WideLuminance => format!("vec4<{t}>(c.rrr, {t}(1))"),
                    Store::WideAlpha => format!("vec4<{t}>(vec3<{t}>(), c.a)"),
                    Store::WideLuminanceAlpha => "c.rrra".into(),
                },
            ),
            Output::Depth => ("@builtin(frag_depth) f32".into(), "c.r".into()),
            Output::NoStencil | Output::StencilBit(_) => (String::new(), String::new()),
        };
        let arrow = if result.is_empty() { "" } else { "->" };
        let test = match self.output {
            Output::StencilBit(bit) => format!("if (c.r & {}u) == 0u {{ discard; }}", 1 << bit),
            _ => String::new(),
        };
        let sampler = if self.fetch == Fetch::Linear {
            "@group(0) @binding(1) var linear: sampler;"
        } else {
            ""
        };
        format!(
            "struct Place {{ offset: vec2f, scale: vec2f, size: vec2f, slice: f32, unused: f32 }}
            var<immediate> place: Place;
            @group(0) @binding(0) var source: texture_{kind}<{t}>;
            {sampler}
            {}
            @fragment fn fragment(@builtin(position) at: vec4f) {arrow} {result} {{
                let spot = at.xy * place.scale + place.offset;
                if any(spot < vec2f(0.0)) || any(spot >= place.size) {{ discard; }}
                let c = {fetch};
                {test}
                return {value};
            }}",
            VERTEX.replace("DEPTH", "0.0")
        )
    }

    fn pipeline(&self, device: &wgpu::Device) -> wgpu::RenderPipeline {
        let color = matches!(self.output, Output::Color(_));
        let stencil_mask = match self.output {
            Output::NoStencil => 0xFF,
            Output::StencilBit(bit) => 1 << bit,
            _ => 0,
        };
        pipeline(
            device,
            &self.shader(),
            &[Some(wgpu::ColorTargetState {
                format: self.target,
                blend: None,
                write_mask: ColorWrites::ALL,
            })][..usize::from(color)],
            true,
            (!color)
                .then(|| depth_stencil(self.target, self.output == Output::Depth, stencil_mask)),
            self.samples,
        )
    }
}

fn depth_stencil(format: F, depth: bool, stencil_mask: u32) -> wgpu::DepthStencilState {
    let face = wgpu::StencilFaceState {
        compare: wgpu::CompareFunction::Always,
        fail_op: wgpu::StencilOperation::Keep,
        depth_fail_op: wgpu::StencilOperation::Keep,
        pass_op: if stencil_mask == 0 {
            wgpu::StencilOperation::Keep
        } else {
            wgpu::StencilOperation::Replace
        },
    };
    let has_depth = format.has_depth_aspect();
    wgpu::DepthStencilState {
        format,
        depth_write_enabled: has_depth.then_some(depth),
        depth_compare: has_depth.then_some(wgpu::CompareFunction::Always),
        stencil: wgpu::StencilState {
            front: face,
            back: face,
            read_mask: 0,
            write_mask: stencil_mask,
        },
        bias: Default::default(),
    }
}

fn pipeline(
    device: &wgpu::Device,
    shader: &str,
    targets: &[Option<wgpu::ColorTargetState>],
    fragment: bool,
    depth_stencil: Option<wgpu::DepthStencilState>,
    samples: u32,
) -> wgpu::RenderPipeline {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("copies"),
        source: wgpu::ShaderSource::Wgsl(shader.into()),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("copies"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vertex"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: Default::default(),
        depth_stencil,
        multisample: wgpu::MultisampleState {
            count: samples,
            ..Default::default()
        },
        fragment: fragment.then(|| wgpu::FragmentState {
            module: &module,
            entry_point: Some("fragment"),
            compilation_options: Default::default(),
            targets,
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// One dimension of a blit.
struct Axis {
    /// Pixels to write, from and to, inside the target.
    span: [i64; 2],
    /// Source = target * scale + offset.
    scale: f64,
    offset: f64,
}

impl Axis {
    /// None if nothing is to be written.
    fn new(from: [i32; 2], to: [i32; 2], limits: [i64; 2]) -> Option<Self> {
        let ([from0, from1], [to0, to1]) = (from.map(i64::from), to.map(i64::from));
        let span = [to0.min(to1).max(limits[0]), to0.max(to1).min(limits[1])];
        if from0 == from1 || span[0] >= span[1] {
            return None;
        }
        let scale = (from1 - from0) as f64 / (to1 - to0) as f64;
        Some(Self {
            span,
            scale,
            offset: from0 as f64 - to0 as f64 * scale,
        })
    }
}

/// Commands that read one thing and change another.
fn encoder<'a>(
    recorder: &'a mut Recorder,
    reads: &Use,
    writes: &Use,
) -> &'a mut wgpu::CommandEncoder {
    if recorder.used_in_main(reads) || recorder.used_in_main(writes) {
        recorder.uses(reads);
        recorder.uses(writes);
        recorder.main()
    } else {
        recorder.for_upload(writes)
    }
}

impl Attachment {
    fn is_volume(&self) -> bool {
        self.depth_slice.is_some()
    }

    fn place(&self, x: u32, y: u32, aspect: wgpu::TextureAspect) -> wgpu::TexelCopyTextureInfo<'_> {
        wgpu::TexelCopyTextureInfo {
            texture: &self.texture,
            mip_level: self.mip,
            origin: wgpu::Origin3d {
                x,
                y,
                z: self.layer,
            },
            aspect,
        }
    }

    /// wgpu tracks what is read and written by level and layer, and 3D textures by level.
    fn shares_pixels(&self, other: &Self) -> bool {
        self.texture == other.texture
            && self.mip == other.mip
            && (self.is_volume() || self.layer == other.layer)
    }

    fn aspect(&self, aspect: wgpu::TextureAspect) -> wgpu::TextureView {
        if !self.format.is_depth_or_stencil() {
            return self.view.clone();
        }
        self.texture.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2),
            aspect,
            base_mip_level: self.mip,
            mip_level_count: Some(1),
            base_array_layer: self.layer,
            array_layer_count: Some(1),
            ..Default::default()
        })
    }
}

/// Opens a pass that keeps what is there.
fn open_pass(
    encoder: &mut wgpu::CommandEncoder,
    colors: &[Option<&Attachment>],
    depth_stencil: Option<&Attachment>,
) -> wgpu::RenderPass<'static> {
    let colors: Vec<_> = colors
        .iter()
        .map(|color| {
            color.map(|color| wgpu::RenderPassColorAttachment {
                view: &color.view,
                depth_slice: color.depth_slice,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })
        })
        .collect();
    encoder
        .begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("copies"),
            color_attachments: &colors,
            depth_stencil_attachment: depth_stencil.map(|target| {
                let format = target.format.wgpu;
                wgpu::RenderPassDepthStencilAttachment {
                    view: &target.view,
                    depth_ops: format.has_depth_aspect().then_some(wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: format.has_stencil_aspect().then_some(wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    }),
                }
            }),
            ..Default::default()
        })
        .forget_lifetime()
}

fn scalar(kind: Kind) -> &'static str {
    match kind {
        Kind::Int => "i32",
        Kind::Uint | Kind::Stencil => "u32",
        _ => "f32",
    }
}

impl Copier {
    fn copy_pipeline(&self, device: &wgpu::Device, key: CopyKey) -> wgpu::RenderPipeline {
        self.copies
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| key.pipeline(device))
            .clone()
    }

    /// Draws the copy. Viewport is the whole target, so only the scissor limits it.
    fn draw(
        &self,
        device: &wgpu::Device,
        pass: &mut wgpu::RenderPass,
        source: &wgpu::TextureView,
        key: CopyKey,
        place: &Place,
    ) {
        let pipeline = self.copy_pipeline(device, key);
        let mut linear = self.linear.borrow_mut();
        let linear = linear.get_or_insert_with(|| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            })
        });
        pass.set_pipeline(&pipeline);
        let entries = [
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(source),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(linear),
            },
        ];
        let count = if key.fetch == Fetch::Linear { 2 } else { 1 };
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &entries[..count],
        });
        pass.set_bind_group(0, &group, &[]);
        pass.set_immediates(0, bytemuck::bytes_of(place));
        pass.draw(0..3, 0..1);
    }

    /// glBlitFramebuffer for one attachment. Rectangles are x0, y0, x1, y1 as in GL, and may be
    /// flipped. The scissor is x, y, width, height. `aspects` is made of COLOR_BUFFER_BIT,
    /// DEPTH_BUFFER_BIT and STENCIL_BUFFER_BIT. Pixels from outside of the source stay as they
    /// are.
    #[allow(clippy::too_many_arguments)]
    pub fn blit(
        &self,
        recorder: &mut Recorder,
        from: &Attachment,
        to: &Attachment,
        from_rect: [i32; 4],
        to_rect: [i32; 4],
        scissor: Option<[i32; 4]>,
        linear: bool,
        aspects: u32,
    ) {
        let limits = |at: usize| {
            let whole = [0, i64::from(to.size[at])];
            scissor.map_or(whole, |scissor| {
                let start = i64::from(scissor[at]);
                let end = start + i64::from(scissor[at + 2]);
                [start.max(0), end.min(whole[1])]
            })
        };
        let axis = |at: usize| {
            Axis::new(
                [from_rect[at], from_rect[at + 2]],
                [to_rect[at], to_rect[at + 2]],
                limits(at),
            )
        };
        let (Some(x), Some(y)) = (axis(0), axis(1)) else {
            return;
        };
        let gpu = recorder.gpu().clone();
        let device = &gpu.device;

        if from.shares_pixels(to) {
            // The same picture can only be read and written at once by way of another.
            if from.samples > 1 {
                return;
            }
            let copy = temporary(&gpu, from.format, from.size);
            let commands = encoder(recorder, &from.in_use, &from.in_use);
            commands.copy_texture_to_texture(
                from.place(0, 0, wgpu::TextureAspect::All),
                copy.place(0, 0, wgpu::TextureAspect::All),
                copy.texture.size(),
            );
            if recorder.used_in_main(&from.in_use) {
                recorder.uses(&copy.in_use);
            }
            self.blit(
                recorder, &copy, to, from_rect, to_rect, scissor, linear, aspects,
            );
            return;
        }
        let same_store = from.format.wgpu == to.format.wgpu
            && (to.format.store == Store::Rgba || to.format.store == from.format.store);
        if same_store
            && from.samples == to.samples
            && x.scale == 1.0
            && y.scale == 1.0
            && self.copy_directly(recorder, from, to, &x, &y, aspects)
        {
            return;
        }

        let place = Place {
            offset: [x.offset as f32, y.offset as f32],
            scale: [x.scale as f32, y.scale as f32],
            size: from.size.map(|side| side as f32),
            slice: if linear && from.is_volume() {
                let slices = from.texture.depth_or_array_layers() >> from.mip;
                (from.layer as f32 + 0.5) / slices.max(1) as f32
            } else {
                from.layer as f32
            },
            unused: 0.0,
        };
        let whole = |size: [u32; 2], x: [i64; 2], y: [i64; 2]| {
            x == [0, i64::from(size[0])] && y == [0, i64::from(size[1])]
        };
        if aspects & COLOR_BUFFER_BIT != 0
            && !from.format.is_depth_or_stencil()
            && !to.format.is_depth_or_stencil()
        {
            let can_resolve = same_store
                && from.samples > 1
                && to.samples == 1
                && !to.is_volume()
                && from.format.kind == Kind::Float
                && from.size == to.size
                && x.scale == 1.0
                && y.scale == 1.0
                && x.offset == 0.0
                && y.offset == 0.0
                && whole(to.size, x.span, y.span)
                && from
                    .format
                    .features(&gpu)
                    .flags
                    .contains(wgpu::TextureFormatFeatureFlags::MULTISAMPLE_RESOLVE);
            let commands = encoder(recorder, &from.in_use, &to.in_use);
            if can_resolve {
                commands.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("resolve"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &from.view,
                        depth_slice: None,
                        resolve_target: Some(&to.view),
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                return;
            }
            let key = CopyKey {
                fetch: if from.samples > 1 {
                    Fetch::Samples(from.samples)
                } else if linear && from.format.filterable {
                    Fetch::Linear
                } else {
                    Fetch::Nearest
                },
                output: Output::Color(to.format.store),
                scalar: scalar(from.format.kind),
                volume: from.is_volume(),
                target: to.format.wgpu,
                samples: to.samples,
            };
            let place = Place {
                slice: if key.fetch == Fetch::Linear {
                    place.slice
                } else {
                    from.layer as f32
                },
                ..place
            };
            let mut pass = open_pass(commands, &[Some(to)], None);
            set_scissor(&mut pass, x.span, y.span);
            self.draw(device, &mut pass, &from.view, key, &place);
        }

        // Uploads put depth into red channels, so the source need not be a depth texture.
        let reads = |aspect: bool, kind| aspect || from.format.kind == kind;
        let depth = aspects & DEPTH_BUFFER_BIT != 0
            && to.format.wgpu.has_depth_aspect()
            && reads(from.format.wgpu.has_depth_aspect(), Kind::Float);
        let stencil = aspects & STENCIL_BUFFER_BIT != 0
            && to.format.wgpu.has_stencil_aspect()
            && reads(from.format.wgpu.has_stencil_aspect(), Kind::Uint);
        if !depth && !stencil {
            return;
        }
        let place = Place {
            slice: 0.0,
            ..place
        };
        let commands = encoder(recorder, &from.in_use, &to.in_use);
        let mut pass = open_pass(commands, &[], Some(to));
        set_scissor(&mut pass, x.span, y.span);
        let key = |output, scalar| CopyKey {
            fetch: if from.samples > 1 {
                Fetch::Samples(from.samples)
            } else {
                Fetch::Nearest
            },
            output,
            scalar,
            volume: false,
            target: to.format.wgpu,
            samples: to.samples,
        };
        if depth {
            let view = from.aspect(wgpu::TextureAspect::DepthOnly);
            self.draw(device, &mut pass, &view, key(Output::Depth, "f32"), &place);
        }
        if stencil {
            let view = from.aspect(wgpu::TextureAspect::StencilOnly);
            pass.set_stencil_reference(0);
            self.draw(
                device,
                &mut pass,
                &view,
                key(Output::NoStencil, "u32"),
                &place,
            );
            pass.set_stencil_reference(0xFF);
            for bit in 0..8 {
                let key = key(Output::StencilBit(bit), "u32");
                self.draw(device, &mut pass, &view, key, &place);
            }
        }
    }

    /// Copies without shader. False if that is not possible.
    fn copy_directly(
        &self,
        recorder: &mut Recorder,
        from: &Attachment,
        to: &Attachment,
        x: &Axis,
        y: &Axis,
        aspects: u32,
    ) -> bool {
        // Leave out what the source does not have.
        let clip = |axis: &Axis, size: u32| {
            let offset = axis.offset as i64;
            let start = (axis.span[0] + offset).max(0);
            let end = (axis.span[1] + offset).min(i64::from(size));
            (start < end).then(|| (start as u32, (start - offset) as u32, (end - start) as u32))
        };
        let (Some((from_x, to_x, width)), Some((from_y, to_y, height))) =
            (clip(x, from.size[0]), clip(y, from.size[1]))
        else {
            return true;
        };
        let format = from.format.wgpu;
        let has = |aspect: bool, bit: u32| !aspect || aspects & bit != 0;
        if !has(format.has_color_aspect(), COLOR_BUFFER_BIT)
            || !has(format.has_depth_aspect(), DEPTH_BUFFER_BIT)
            || !has(format.has_stencil_aspect(), STENCIL_BUFFER_BIT)
        {
            return false;
        }
        if (format.is_depth_stencil_format() || from.samples > 1)
            && ([width, height] != from.size || from.size != to.size)
        {
            return false;
        }
        encoder(recorder, &from.in_use, &to.in_use).copy_texture_to_texture(
            from.place(from_x, from_y, wgpu::TextureAspect::All),
            to.place(to_x, to_y, wgpu::TextureAspect::All),
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        true
    }

    /// Fills `count` levels after `base`, each from the one before.
    pub(crate) fn mipmaps(
        &self,
        recorder: &mut Recorder,
        texture: &wgpu::Texture,
        format: &Format,
        in_use: &Use,
        base: u32,
        count: u32,
    ) {
        let gpu = recorder.gpu().clone();
        let volume = texture.dimension() == wgpu::TextureDimension::D3;
        let commands = encoder(recorder, in_use, in_use);
        let size = |level: u32| {
            let size = texture.size();
            let depth = if volume {
                (size.depth_or_array_layers >> level).max(1)
            } else {
                size.depth_or_array_layers
            };
            [
                (size.width >> level).max(1),
                (size.height >> level).max(1),
                depth,
            ]
        };
        let view = |level: u32, layer: u32| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(if volume {
                    wgpu::TextureViewDimension::D3
                } else {
                    wgpu::TextureViewDimension::D2
                }),
                base_mip_level: level,
                mip_level_count: Some(1),
                base_array_layer: if volume { 0 } else { layer },
                array_layer_count: Some(1),
                ..Default::default()
            })
        };
        let key = CopyKey {
            fetch: if format.filterable {
                Fetch::Linear
            } else {
                Fetch::Box
            },
            output: Output::Color(Store::Rgba),
            scalar: "f32",
            volume,
            target: format.wgpu,
            samples: 1,
        };
        for level in base + 1..=base + count {
            let (from, to) = (size(level - 1), size(level));
            for layer in 0..to[2] {
                let position = (layer as f32 + 0.5) / to[2] as f32;
                let scale = [0, 1].map(|at| from[at] as f32 / to[at] as f32);
                let place = Place {
                    offset: [0.0; 2],
                    scale,
                    size: [from[0] as f32, from[1] as f32],
                    slice: if format.filterable {
                        position
                    } else {
                        (position * from[2] as f32).floor()
                    },
                    unused: 0.0,
                };
                let target = view(level, layer);
                let mut pass = commands.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("mipmap"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target,
                        depth_slice: volume.then_some(layer),
                        resolve_target: None,
                        ops: wgpu::Operations {
                            // Everything is overwritten, but slices of a level start undefined.
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                self.draw(&gpu.device, &mut pass, &view(level - 1, layer), key, &place);
            }
        }
    }

    /// Clears a part (x, y, width, height) of attachments of the same size in a pass of its own.
    pub fn clear_rect(
        &self,
        recorder: &mut Recorder,
        colors: &[Option<&Attachment>],
        depth_stencil: Option<&Attachment>,
        rect: [i32; 4],
        clear: &Clear,
    ) {
        let gpu = recorder.gpu().clone();
        let all = || colors.iter().copied().flatten().chain(depth_stencil);
        let Some(first) = all().next() else {
            return;
        };
        let size = all().fold([u32::MAX; 2], |size, target| {
            [0, 1].map(|at| size[at].min(target.size[at]))
        });
        let mut targets = Targets {
            colors: [None; 8],
            depth_stencil: depth_stencil.map(|target| target.format.wgpu),
            samples: first.samples,
        };
        for (target, color) in targets.colors.iter_mut().zip(colors) {
            *target = color.map(|color| color.format.wgpu);
        }
        let used = all().any(|target| recorder.used_in_main(&target.in_use));
        let commands = if used {
            all().for_each(|target| recorder.uses(&target.in_use));
            recorder.main()
        } else {
            recorder.for_upload(&first.in_use)
        };
        let count = colors.len().min(8);
        let mut pass = open_pass(commands, &colors[..count], depth_stencil);
        self.clear_in_pass(&gpu.device, &mut pass, &targets, size, rect, clear);
    }

    /// The same in an open pass with these attachments, the smallest of which has this size.
    /// Changes pipeline, viewport, scissor, stencil reference and immediates of the pass.
    pub fn clear_in_pass(
        &self,
        device: &wgpu::Device,
        pass: &mut wgpu::RenderPass,
        targets: &Targets,
        size: [u32; 2],
        rect: [i32; 4],
        clear: &Clear,
    ) {
        let span = |at: usize| {
            let start = i64::from(rect[at]);
            let end = start + i64::from(rect[at + 2]);
            [start.max(0), end.min(i64::from(size[at]))]
        };
        let (x, y) = (span(0), span(1));
        if x[0] >= x[1] || y[0] >= y[1] {
            return;
        }
        let (scalar, bytes): (_, [u8; 16]) = match clear.color {
            ClearColor::Float(color) => ("f32", bytemuck::cast(color)),
            ClearColor::Int(color) => ("i32", bytemuck::cast(color)),
            ClearColor::Uint(color) => ("u32", bytemuck::cast(color)),
        };
        let mut masks = clear.masks;
        for (mask, format) in masks.iter_mut().zip(targets.colors) {
            let fits = match format.and_then(|format| format.sample_type(None, None)) {
                Some(SampleType::Float { .. }) => scalar == "f32",
                Some(SampleType::Sint) => scalar == "i32",
                Some(SampleType::Uint) => scalar == "u32",
                _ => false,
            };
            if !fits {
                *mask = ColorWrites::empty();
            }
        }
        let has = |aspect: fn(&F) -> bool| targets.depth_stencil.as_ref().is_some_and(aspect);
        let depth = clear.depth.filter(|_| has(F::has_depth_aspect));
        let (value, stencil) = clear
            .stencil
            .filter(|_| has(F::has_stencil_aspect))
            .unwrap_or_default();
        let key = ClearKey {
            targets: *targets,
            scalar,
            masks,
            depth: depth.is_some(),
            stencil: stencil & 0xFF,
        };
        if masks.iter().all(|mask| mask.is_empty()) && !key.depth && key.stencil == 0 {
            return;
        }
        let pipeline = self
            .clears
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| key.pipeline(device))
            .clone();
        pass.set_pipeline(&pipeline);
        pass.set_viewport(0.0, 0.0, size[0] as f32, size[1] as f32, 0.0, 1.0);
        set_scissor(pass, x, y);
        pass.set_stencil_reference(value & 0xFF);
        let mut immediates = [0; 32];
        immediates[..16].copy_from_slice(&bytes);
        let depth = depth.unwrap_or(0.0).clamp(0.0, 1.0);
        immediates[16..20].copy_from_slice(&depth.to_le_bytes());
        pass.set_immediates(0, &immediates);
        pass.draw(0..3, 0..1);
    }
}

impl ClearKey {
    fn pipeline(&self, device: &wgpu::Device) -> wgpu::RenderPipeline {
        let t = self.scalar;
        let mut outputs = String::new();
        let mut values = String::new();
        for (at, mask) in self.masks.iter().enumerate() {
            if !mask.is_empty() {
                outputs += &format!("@location({at}) color{at}: vec4<{t}>, ");
                values += "clear.color, ";
            }
        }
        let fragment = !outputs.is_empty();
        let shader = format!(
            "struct Clear {{ color: vec4<{t}>, depth: f32, a: f32, b: f32, c: f32 }}
            var<immediate> clear: Clear;
            {}
            {}",
            VERTEX.replace("DEPTH", "clear.depth"),
            if fragment {
                format!(
                    "struct Output {{ {outputs} }}
                    @fragment fn fragment() -> Output {{ return Output({values}); }}"
                )
            } else {
                "@fragment fn fragment() {}".into()
            }
        );
        let used = self
            .targets
            .colors
            .iter()
            .rposition(Option::is_some)
            .map_or(0, |last| last + 1);
        let targets: Vec<_> = self.targets.colors[..used]
            .iter()
            .zip(self.masks)
            .map(|(format, write_mask)| {
                format.map(|format| wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask,
                })
            })
            .collect();
        pipeline(
            device,
            &shader,
            &targets,
            used != 0,
            self.targets
                .depth_stencil
                .map(|format| depth_stencil(format, self.depth, self.stencil)),
            self.targets.samples,
        )
    }
}

fn set_scissor(pass: &mut wgpu::RenderPass, x: [i64; 2], y: [i64; 2]) {
    pass.set_scissor_rect(
        x[0] as u32,
        y[0] as u32,
        (x[1] - x[0]) as u32,
        (y[1] - y[0]) as u32,
    );
}

/// A picture for the way from one place to another. Its size must be one that textures can have.
pub(crate) fn temporary(gpu: &Gpu, format: Format, size: [u32; 2]) -> Attachment {
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("temporary"),
        size: wgpu::Extent3d {
            width: size[0],
            height: size[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: format.wgpu,
        usage: wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    Attachment::new(texture, format, size, 0, 0, None, Default::default())
}

/// glReadPixels of x, y, width, height: rows without gaps, first row first. Waits for the
/// graphics card. What lies outside is zero. None if there is no such conversion or the size
/// is not reasonable.
pub fn read_pixels(
    recorder: &mut Recorder,
    from: &Attachment,
    rect: [i32; 4],
    format: u32,
    ty: u32,
) -> Option<Vec<u8>> {
    let pixel = pixels::pixel_size(format, ty)?;
    let (width, height) = (
        usize::try_from(rect[2]).ok()?,
        usize::try_from(rect[3]).ok()?,
    );
    let row = width.checked_mul(pixel)?;
    let mut all = Vec::new();
    let length = row.checked_mul(height)?;
    all.try_reserve_exact(length).ok()?;
    all.resize(length, 0);
    let stored = from.format.wgpu;
    let (stored_format, stored_type) = pixels::memory(stored)?;
    let stored_pixel = pixels::pixel_size(stored_format, stored_type)?;
    if !pixels::read_row(stored, &[], format, ty, &mut []) || from.samples > 1 {
        return None;
    }

    let clip = |at: usize| {
        let start = i64::from(rect[at]);
        let end = (start + i64::from(rect[at + 2])).min(i64::from(from.size[at]));
        let first = start.max(0);
        (first < end).then(|| (first as u32, (first - start) as usize, (end - first) as u32))
    };
    let (Some((x, skip_x, copy_width)), Some((y, skip_y, copy_height))) = (clip(0), clip(1)) else {
        return Some(all);
    };
    let used = copy_width as usize * stored_pixel;
    let pitch = used.next_multiple_of(256);
    let size = pitch as u64 * u64::from(copy_height);
    let gpu = recorder.gpu().clone();
    if size > gpu.limits.max_buffer_size {
        return None;
    }
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("read"),
        size,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    recorder.main().copy_texture_to_buffer(
        from.place(x, y, wgpu::TextureAspect::All),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(pitch as u32),
                rows_per_image: None,
            },
        },
        wgpu::Extent3d {
            width: copy_width,
            height: copy_height,
            depth_or_array_layers: 1,
        },
    );
    let mapped = map(recorder, &buffer)?;
    for (from, to) in mapped
        .chunks(pitch)
        .zip(all.chunks_exact_mut(row).skip(skip_y))
    {
        let start = skip_x * pixel;
        let to = &mut to[start..start + copy_width as usize * pixel];
        pixels::read_row(stored, &from[..used], format, ty, to);
    }
    Some(all)
}

/// Sends all commands and waits until the buffer can be read.
fn map(recorder: &mut Recorder, buffer: &wgpu::Buffer) -> Option<wgpu::BufferView> {
    recorder.submit();
    let (sender, receiver) = std::sync::mpsc::channel();
    buffer.map_async(wgpu::MapMode::Read, .., move |result| {
        let _ = sender.send(result.is_ok());
    });
    recorder.finish();
    if !receiver.try_recv().unwrap_or(false) {
        return None;
    }
    buffer.get_mapped_range(..).ok()
}

/// Bytes of a buffer that has COPY_SRC. Waits for the graphics card. None if they are not there.
pub fn read_buffer(
    recorder: &mut Recorder,
    buffer: &wgpu::Buffer,
    offset: u64,
    size: u64,
) -> Option<Vec<u8>> {
    let end = offset.checked_add(size)?;
    if end > buffer.size() {
        return None;
    }
    if size == 0 {
        return Some(Vec::new());
    }
    let start = offset & !3;
    let length = end.next_multiple_of(4).min(buffer.size() & !3) - start;
    let gpu = recorder.gpu().clone();
    let copy = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("read"),
        size: length,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    recorder
        .main()
        .copy_buffer_to_buffer(buffer, start, &copy, 0, length);
    let mapped = map(recorder, &copy)?;
    let skip = (offset - start) as usize;
    mapped.get(skip..skip + size as usize).map(<[u8]>::to_vec)
}

/// glReadPixels into a buffer that has COPY_SRC and COPY_DST and a size that is a multiple of 4.
/// `row_bytes` is the distance between rows. Does not wait if the formats are the same and the
/// place is aligned.
#[allow(clippy::too_many_arguments)]
pub fn read_pixels_to_buffer(
    recorder: &mut Recorder,
    from: &Attachment,
    rect: [i32; 4],
    format: u32,
    ty: u32,
    buffer: &wgpu::Buffer,
    in_use: &Use,
    offset: u64,
    row_bytes: u32,
) -> Result<(), u32> {
    let [x, y, width, height] = rect;
    if width <= 0 || height <= 0 {
        return Ok(());
    }
    let pixel = pixels::pixel_size(format, ty).ok_or(INVALID_OPERATION)?;
    let row = width as u64 * pixel as u64;
    let end = (u64::from(row_bytes) * (height as u64 - 1))
        .checked_add(row)
        .and_then(|size| size.checked_add(offset))
        .ok_or(INVALID_OPERATION)?;
    if end > buffer.size() || u64::from(row_bytes) < row && height > 1 {
        return Err(INVALID_OPERATION);
    }
    let gpu = recorder.gpu().clone();
    let inside = |start: i32, length: i32, size: u32| {
        start >= 0 && i64::from(start) + i64::from(length) <= i64::from(size)
    };
    let pitch_is_free = gpu
        .features
        .contains(wgpu::Features::UNRESTRICTED_BYTES_PER_ROW);
    if inside(x, width, from.size[0])
        && inside(y, height, from.size[1])
        && from.samples == 1
        && pixels::is_same_memory(from.format.wgpu, format, ty)
        && offset.is_multiple_of(pixel.max(4) as u64)
        && (height == 1
            || row_bytes.is_multiple_of(256)
            || pitch_is_free && row_bytes.is_multiple_of(pixel as u32))
    {
        encoder(recorder, &from.in_use, in_use).copy_texture_to_buffer(
            from.place(x as u32, y as u32, wgpu::TextureAspect::All),
            wgpu::TexelCopyBufferInfo {
                buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset,
                    bytes_per_row: (height > 1).then_some(row_bytes),
                    rows_per_image: None,
                },
            },
            wgpu::Extent3d {
                width: width as u32,
                height: height as u32,
                depth_or_array_layers: 1,
            },
        );
        return Ok(());
    }
    let read = read_pixels(recorder, from, rect, format, ty).ok_or(INVALID_OPERATION)?;
    // Buffers can only be written four bytes at a time, and gaps between rows have to stay.
    let start = offset & !3;
    let aligned_end = end.next_multiple_of(4).min(buffer.size() & !3);
    let mut bytes =
        read_buffer(recorder, buffer, start, aligned_end - start).ok_or(OUT_OF_MEMORY)?;
    for (at, row_of_pixels) in read.chunks_exact(row as usize).enumerate() {
        let first = (offset - start) as usize + at * row_bytes as usize;
        if let Some(to) = bytes.get_mut(first..first + row as usize) {
            to.copy_from_slice(row_of_pixels);
        }
    }
    recorder.write_buffer(buffer, in_use, start, &bytes);
    Ok(())
}
