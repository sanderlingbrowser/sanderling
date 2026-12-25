//! Draws with translated programs, to see what they compute.

use std::borrow::Cow;
use std::sync::OnceLock;

use sanderling_shader::*;
use wgpu::*;

pub struct Gpu {
    device: Device,
    queue: Queue,
}

/// What to draw: vertices without attributes, into a small picture.
pub struct Scene<'a> {
    pub program: &'a Program,
    pub width: u32,
    pub height: u32,
    pub format: TextureFormat,
    pub topology: PrimitiveTopology,
    pub vertices: u32,
    pub instances: u32,
    /// The plain uniforms, then each block.
    pub uniforms: Vec<Vec<u8>>,
    pub textures: Vec<Picture>,
    /// The words that each feedback buffer holds.
    pub feedback: Option<u32>,
}

/// A texture for one sampler. Its layers follow each other in `data`, then smaller levels.
#[derive(Clone)]
pub struct Picture {
    pub format: TextureFormat,
    pub size: [u32; 3],
    pub dimension: TextureViewDimension,
    pub levels: u32,
    pub data: Vec<u8>,
    pub linear: bool,
    pub address: AddressMode,
}

impl<'a> Scene<'a> {
    pub fn new(program: &'a Program) -> Self {
        Scene {
            program,
            width: 1,
            height: 1,
            format: TextureFormat::Rgba32Float,
            topology: PrimitiveTopology::TriangleList,
            vertices: 3,
            instances: 1,
            uniforms: Vec::new(),
            textures: Vec::new(),
            feedback: None,
        }
    }
}

pub fn gpu() -> &'static Gpu {
    static GPU: OnceLock<Gpu> = OnceLock::new();
    GPU.get_or_init(|| {
        let mut descriptor = InstanceDescriptor::new_without_display_handle();
        descriptor.backends = Backends::VULKAN | Backends::METAL;
        let instance = Instance::new(descriptor);
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        let (device, queue) = pollster::block_on(adapter.request_device(&DeviceDescriptor {
            required_features: Features::VERTEX_WRITABLE_STORAGE,
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .unwrap();
        Gpu { device, queue }
    })
}

impl Gpu {
    fn buffer(&self, contents: &[u8], usage: BufferUsages) -> Buffer {
        let buffer = self.device.create_buffer(&BufferDescriptor {
            label: None,
            size: contents.len() as u64,
            usage: usage | BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        self.queue.write_buffer(&buffer, 0, contents);
        buffer
    }

    fn texture(&self, picture: &Picture) -> TextureView {
        let [width, height, depth_or_array_layers] = picture.size;
        let volume = picture.dimension == TextureViewDimension::D3;
        let texture = self.device.create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d {
                width,
                height,
                depth_or_array_layers,
            },
            mip_level_count: picture.levels,
            sample_count: 1,
            dimension: if volume {
                TextureDimension::D3
            } else {
                TextureDimension::D2
            },
            format: picture.format,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let mut start = 0;
        let pixel = picture.format.block_copy_size(None).unwrap();
        for mip_level in 0..picture.levels {
            let size = texture
                .size()
                .mip_level_size(mip_level, texture.dimension());
            let row = size.width * pixel;
            let end = start + (row * size.height * size.depth_or_array_layers) as usize;
            self.queue.write_texture(
                TexelCopyTextureInfo {
                    mip_level,
                    ..texture.as_image_copy()
                },
                &picture.data[start..end],
                TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(size.height),
                },
                size,
            );
            start = end;
        }
        texture.create_view(&TextureViewDescriptor {
            dimension: Some(picture.dimension),
            ..Default::default()
        })
    }

    /// Draws, and returns the words of the picture from its first row on and those of the
    /// feedback buffers.
    pub fn draw(&self, scene: &Scene) -> (Vec<u32>, Vec<Vec<u32>>) {
        let scope = self.device.push_error_scope(ErrorFilter::Validation);
        let program = scene.program;
        let shader = |module: naga::Module| {
            self.device.create_shader_module(ShaderModuleDescriptor {
                label: None,
                source: ShaderSource::Naga(Cow::Owned(module)),
            })
        };
        let points = scene.topology == PrimitiveTopology::PointList;
        let vertex = VertexVariant {
            point_size: points,
            feedback: scene.feedback.is_some(),
            ..Default::default()
        };
        let vertex = shader(program.vertex_module(&vertex).unwrap());
        let fragment = FragmentVariant {
            point_coord: points,
            outputs: 1,
        };
        let fragment = shader(program.fragment_module(&fragment).unwrap());

        let mut buffers = Vec::new();
        let mut layouts = Vec::new();
        for (binding, bytes) in (0..).zip(&scene.uniforms) {
            if bytes.is_empty() {
                continue;
            }
            let ty = BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            };
            layouts.push(entry(binding, ty));
            buffers.push((binding, self.buffer(bytes, BufferUsages::UNIFORM)));
        }
        let uniforms = self.group(&layouts, &buffers);

        let mut layouts = Vec::new();
        let mut views = Vec::new();
        for (slot, picture) in (0..).zip(&scene.textures) {
            let sample_type = picture.format.sample_type(None, None).unwrap();
            let filters = sample_type == TextureSampleType::Float { filterable: true };
            let depth = sample_type == TextureSampleType::Depth;
            layouts.push(entry(
                2 * slot,
                BindingType::Texture {
                    sample_type,
                    view_dimension: picture.dimension,
                    multisampled: false,
                },
            ));
            layouts.push(entry(
                2 * slot + 1,
                BindingType::Sampler(match (depth, filters) {
                    (true, _) => SamplerBindingType::Comparison,
                    (_, true) => SamplerBindingType::Filtering,
                    _ => SamplerBindingType::NonFiltering,
                }),
            ));
            let filter = if picture.linear {
                FilterMode::Linear
            } else {
                FilterMode::Nearest
            };
            let sampler = self.device.create_sampler(&SamplerDescriptor {
                address_mode_u: picture.address,
                address_mode_v: picture.address,
                address_mode_w: picture.address,
                min_filter: filter,
                mag_filter: filter,
                compare: depth.then_some(CompareFunction::LessEqual),
                ..Default::default()
            });
            views.push((self.texture(picture), sampler));
        }
        let texture_layout = self
            .device
            .create_bind_group_layout(&BindGroupLayoutDescriptor {
                label: None,
                entries: &layouts,
            });
        let mut entries = Vec::new();
        for (slot, (view, sampler)) in (0..).zip(&views) {
            let resource = BindingResource::TextureView(view);
            entries.push(BindGroupEntry {
                binding: 2 * slot,
                resource,
            });
            let resource = BindingResource::Sampler(sampler);
            entries.push(BindGroupEntry {
                binding: 2 * slot + 1,
                resource,
            });
        }
        let textures = self.device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &texture_layout,
            entries: &entries,
        });

        let mut layouts = Vec::new();
        let mut feedback = Vec::new();
        if let Some(words) = scene.feedback {
            for binding in 0..program.feedback_strides.len() as u32 {
                let contents = vec![0xFF; words as usize * 4];
                let ty = BindingType::Buffer {
                    ty: BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                };
                layouts.push(BindGroupLayoutEntry {
                    visibility: ShaderStages::VERTEX,
                    ..entry(binding, ty)
                });
                feedback.push((binding, self.buffer(&contents, BufferUsages::STORAGE)));
            }
            let ty = BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            };
            layouts.push(entry(8, ty));
            let range = [0, scene.vertices, 0, 0];
            feedback.push((8, self.buffer(&bytes(&range), BufferUsages::UNIFORM)));
        }
        let captures = self.group(&layouts, &feedback);

        let layout = self
            .device
            .create_pipeline_layout(&PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[Some(&uniforms.0), Some(&texture_layout), Some(&captures.0)],
                immediate_size: 0,
            });
        let pipeline = self
            .device
            .create_render_pipeline(&RenderPipelineDescriptor {
                label: None,
                layout: Some(&layout),
                vertex: VertexState {
                    module: &vertex,
                    entry_point: Some("main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: PrimitiveState {
                    topology: scene.topology,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(FragmentState {
                    module: &fragment,
                    entry_point: Some("main"),
                    compilation_options: Default::default(),
                    targets: &[Some(scene.format.into())],
                }),
                multiview_mask: None,
                cache: None,
            });
        let target = self.device.create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d {
                width: scene.width,
                height: scene.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: scene.format,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = target.create_view(&Default::default());
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
            color_attachments: &[Some(RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(Color::TRANSPARENT),
                    store: StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &uniforms.1, &[]);
        pass.set_bind_group(1, &textures, &[]);
        pass.set_bind_group(2, &captures.1, &[]);
        pass.draw(0..scene.vertices, 0..scene.instances);
        drop(pass);
        let row = (scene.width * 16).next_multiple_of(256);
        let picture = self.buffer(
            &vec![0; (row * scene.height) as usize],
            BufferUsages::empty(),
        );
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &picture,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: None,
                },
            },
            target.size(),
        );
        self.queue.submit([encoder.finish()]);
        if let Some(error) = pollster::block_on(scope.pop()) {
            panic!("{error}");
        }
        let pixels = self.read(&picture);
        let pixels = pixels
            .chunks(row as usize / 4)
            .flat_map(|line| line[..scene.width as usize * 4].iter().copied())
            .collect();
        feedback.pop();
        (
            pixels,
            feedback
                .iter()
                .map(|(_, buffer)| self.read(buffer))
                .collect(),
        )
    }

    fn group(
        &self,
        layouts: &[BindGroupLayoutEntry],
        buffers: &[(u32, Buffer)],
    ) -> (BindGroupLayout, BindGroup) {
        let descriptor = BindGroupLayoutDescriptor {
            label: None,
            entries: layouts,
        };
        let layout = self.device.create_bind_group_layout(&descriptor);
        let entries: Vec<_> = buffers
            .iter()
            .map(|(binding, buffer)| BindGroupEntry {
                binding: *binding,
                resource: buffer.as_entire_binding(),
            })
            .collect();
        let group = self.device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &layout,
            entries: &entries,
        });
        (layout, group)
    }

    fn read(&self, buffer: &Buffer) -> Vec<u32> {
        let copy = self.device.create_buffer(&BufferDescriptor {
            label: None,
            size: buffer.size(),
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_buffer_to_buffer(buffer, 0, &copy, 0, buffer.size());
        self.queue.submit([encoder.finish()]);
        copy.slice(..)
            .map_async(MapMode::Read, |result| result.unwrap());
        self.device.poll(PollType::wait_indefinitely()).unwrap();
        let bytes = copy.slice(..).get_mapped_range().unwrap();
        bytes
            .chunks(4)
            .map(|word| u32::from_le_bytes(word.try_into().unwrap()))
            .collect()
    }
}

fn entry(binding: u32, ty: BindingType) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility: ShaderStages::VERTEX_FRAGMENT,
        ty,
        count: None,
    }
}

pub fn bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}
