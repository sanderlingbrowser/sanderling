//! Draws a [`crate::Walk`] with wgpu.

use std::collections::HashMap;
use std::ops::Range;

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec2, Vec3, Vec4};
use wgpu::util::{BufferInitDescriptor, DeviceExt};

use crate::figure::{Body, Point};
use crate::grow::{Placed, Site, grow, outline};
use crate::letters::{self, Texts};
use crate::shapes::FORMS;
use crate::town::House;
use crate::{Mesh, Walk, shapes};

const SAMPLES: u32 = 4;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const CHUNK: usize = 32;
/// Houses are drawn and left out in squares of this many metres.
const BLOCK: f32 = 640.;
/// So near, houses have windows, doors and steps.
const NEAR: f32 = 190.;
/// Houses are grown together in squares of this many metres, ten of which are in a block.
const GROWN: f32 = 64.;
/// So near, one sees brackets, steps and the bars of windows.
const FINE: f32 = 75.;
/// How many squares are grown for one picture, as each takes some milliseconds.
const AT_ONCE: usize = 2;
/// More pieces than that are not kept for a card.
const MOST_PIECES: usize = 400_000;
/// How many buildings are seen whole from everywhere.
const MOST_SINGLES: usize = 400;
/// How far one sees those.
const SINGLE: f32 = 9000.;
/// Points on a side of each of the two shadow pictures.
const SHADE: u32 = 2048;
/// How far the two reach around the figure.
const REACH: [f32; 2] = [26., 170.];

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Scene {
    view: Mat4,
    back: Mat4,
    shade: [Mat4; 2],
    eye: Vec4,
    sun: Vec4,
    size: Vec4,
    near: Vec4,
    more: Vec4,
    foot: Vec4,
    words: Vec4,
    /// For each material its mean colour, and how many metres its picture shows.
    stuffs: [Vec4; crate::materials::COUNT],
}

struct Kept {
    corners: wgpu::Buffer,
    order: wgpu::Buffer,
    count: u32,
}

/// The buildings of a square, or a single one, with all their pieces.
struct Grown {
    pieces: wgpu::Buffer,
    count: usize,
    /// For each form where its pieces begin, where the fine ones begin and where they end.
    ranges: [[u32; 3]; FORMS.len()],
    middle: Vec2,
    around: f32,
}

/// What is drawn on.
struct Target {
    size: (u32, u32),
    color: wgpu::TextureView,
    depth: wgpu::TextureView,
}

pub struct Painter {
    device: wgpu::Device,
    queue: wgpu::Queue,
    format: wgpu::TextureFormat,
    scene: wgpu::Buffer,
    group: wgpu::BindGroup,
    air: wgpu::RenderPipeline,
    ground: wgpu::RenderPipeline,
    house: wgpu::RenderPipeline,
    far_house: wgpu::RenderPipeline,
    body: wgpu::RenderPipeline,
    house_shadow: wgpu::RenderPipeline,
    body_shadow: wgpu::RenderPipeline,
    /// The same scene twice, one for each shadow picture.
    shade_scenes: [(wgpu::Buffer, wgpu::BindGroup); 2],
    shades: [wgpu::TextureView; 2],
    shade_group: wgpu::BindGroup,
    shade_layout: wgpu::BindGroupLayout,
    both_shades: wgpu::TextureView,
    closer: wgpu::Sampler,
    /// What is written on walls, as layers.
    letters: wgpu::TextureView,
    pictures: wgpu::TextureView,
    posters: wgpu::TextureView,
    has_posters: bool,
    stuffs: [Vec4; crate::materials::COUNT],
    chunks: [Kept; 3],
    /// Each form as it is from close by, and from further away.
    forms: [[Kept; 2]; FORMS.len()],
    grown: HashMap<(i32, i32), Grown>,
    singles: Vec<Grown>,
    /// Grows everything that is near before the next picture, however long it takes.
    pub patient: bool,
    far_model: Kept,
    figure: Body,
    points: Vec<Point>,
    points_buffer: wgpu::Buffer,
    order: wgpu::Buffer,
    places: wgpu::Buffer,
    houses: wgpu::Buffer,
    blocks: Vec<Block>,
    /// Which house each entry of `houses` is.
    sorted: Vec<u32>,
    lights: wgpu::Texture,
    target: Option<Target>,
}

/// Where the houses of a block begin and end, and its middle.
struct Block {
    range: Range<u32>,
    middle: Vec2,
    /// The same for each of its squares that has some.
    squares: Vec<((i32, i32), Range<u32>)>,
}

impl Block {
    fn has(&self, square: (i32, i32)) -> bool {
        let at = (Vec2::new(square.0 as f32, square.1 as f32) + 0.5) * GROWN;
        (at - self.middle).abs().max_element() < BLOCK / 2.
    }
}

/// A map as RGBA, its first row in the north.
pub struct Sheet<'a> {
    pub pixels: &'a [u8],
    pub width: u32,
    pub height: u32,
}

impl Painter {
    /// Grows the squares around a place, the nearest first, and forgets those far behind.
    fn grow_near(&mut self, walk: &Walk, place: Vec2) {
        let middle = |(x, z): (i32, i32)| (Vec2::new(x as f32, z as f32) + 0.5) * GROWN;
        self.grown
            .retain(|square, _| middle(*square).distance(place) < NEAR * 1.5 + GROWN);
        let low = ((place - NEAR) / GROWN).floor().as_ivec2();
        let high = ((place + NEAR) / GROWN).floor().as_ivec2();
        let mut missing: Vec<(i32, i32)> = (low.y..=high.y)
            .flat_map(|z| (low.x..=high.x).map(move |x| (x, z)))
            .filter(|square| middle(*square).distance(place) < NEAR + GROWN / 2.)
            .filter(|square| !self.grown.contains_key(square))
            .collect();
        missing.sort_by(|a, b| {
            let far = |one: &(i32, i32)| middle(*one).distance_squared(place);
            far(a).total_cmp(&far(b))
        });
        let most = if self.patient { usize::MAX } else { AT_ONCE };
        let mut pieces: usize = self.grown.values().map(|one| one.count).sum();
        for square in missing.into_iter().take(most) {
            if pieces > MOST_PIECES {
                break;
            }
            let Some(block) = self.blocks.iter().find(|block| block.has(square)) else {
                continue;
            };
            let range = block.squares.iter().find(|(name, _)| *name == square);
            let range = range.map_or(0..0, |(_, range)| range.clone());
            let houses = range.map(|n| &walk.town.houses[self.sorted[n as usize] as usize]);
            let grown = together(
                &self.device,
                walk,
                houses,
                middle(square),
                GROWN * 0.71 + 8.,
            );
            pieces += grown.count;
            self.grown.insert(square, grown);
        }
    }

    pub fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        format: wgpu::TextureFormat,
        walk: &Walk,
        sheet: Sheet,
    ) -> Self {
        let land = &walk.land;
        let (across, down) = (land.across as u32, land.down as u32);
        let heights = texture(
            &device,
            &queue,
            (across, down),
            wgpu::TextureFormat::R32Float,
            &[bytemuck::cast_slice(&land.heights)],
        );
        let lights = texture(
            &device,
            &queue,
            (across, down),
            wgpu::TextureFormat::Rgba8Unorm,
            &[&land.light(walk.sun, walk.relief)],
        );
        let smaller = halves(&sheet);
        let mut levels = vec![sheet.pixels];
        levels.extend(smaller.iter().map(Vec::as_slice));
        let sheet = texture(
            &device,
            &queue,
            (sheet.width, sheet.height),
            wgpu::TextureFormat::Rgba8UnormSrgb,
            &levels,
        );
        let town = texture_of(
            &device,
            &queue,
            (walk.town.width as u32, walk.town.height as u32),
            wgpu::TextureFormat::Rg8Unorm,
            2,
            &[&walk.town.ground],
        );
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: 16,
            ..Default::default()
        });
        let uniform = || {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: size_of::<Scene>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let scene = uniform();
        let picture = |binding, filterable| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                picture(1, false),
                picture(2, true),
                picture(3, true),
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                picture(5, true),
            ],
        });
        let view = |texture: &wgpu::Texture| texture.create_view(&Default::default());
        let views = [&heights, &lights, &sheet, &town].map(view);
        let bind = |scene: &wgpu::Buffer| {
            let of = |n: usize| wgpu::BindingResource::TextureView(&views[n]);
            let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &layout,
                entries: &[
                    entry(0, scene.as_entire_binding()),
                    entry(1, of(0)),
                    entry(2, of(1)),
                    entry(3, of(2)),
                    entry(4, wgpu::BindingResource::Sampler(&sampler)),
                    entry(5, of(3)),
                ],
            })
        };
        let group = bind(&scene);
        let shade_scenes = [(); 2].map(|()| {
            let buffer = uniform();
            let group = bind(&buffer);
            (buffer, group)
        });
        let shade = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: SHADE,
                height: SHADE,
                depth_or_array_layers: 2,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let shades = [0, 1].map(|layer| {
            shade.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_array_layer: layer,
                array_layer_count: Some(1),
                ..Default::default()
            })
        });
        let shade_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let closer = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        let both = shade.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        let letters = written(&device, &queue, &walk.town.times.texts);
        // Until there are real ones.
        let none = crate::materials::Materials::none();
        let pictures = stuffed(&device, &queue, &none);
        let posters = posted(&device, &queue, vec![0; 4], 1, 1);
        let shade_group = second_group(
            &device,
            &shade_layout,
            &both,
            &closer,
            [&pictures, &letters, &posters],
        );
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(include_str!("walk.wgsl").into()),
        });
        let wide = |groups: &[Option<&wgpu::BindGroupLayout>]| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: groups,
                immediate_size: 0,
            })
        };
        let shadow_layout = wide(&[Some(&layout)]);
        let layout = wide(&[Some(&layout), Some(&shade_layout)]);
        let pipeline =
            |vertex: &str, fragment: &str, buffers: &[Option<wgpu::VertexBufferLayout>], solid| {
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some(vertex),
                    layout: Some(&layout),
                    vertex: wgpu::VertexState {
                        module: &shader,
                        entry_point: Some(vertex),
                        compilation_options: Default::default(),
                        buffers,
                    },
                    primitive: Default::default(),
                    depth_stencil: Some(wgpu::DepthStencilState {
                        format: DEPTH,
                        depth_write_enabled: Some(solid),
                        depth_compare: Some(wgpu::CompareFunction::LessEqual),
                        stencil: Default::default(),
                        bias: Default::default(),
                    }),
                    multisample: wgpu::MultisampleState {
                        count: SAMPLES,
                        ..Default::default()
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: &shader,
                        entry_point: Some(fragment),
                        compilation_options: Default::default(),
                        targets: &[Some(format.into())],
                    }),
                    multiview_mask: None,
                    cache: None,
                })
            };
        use wgpu::VertexStepMode::{Instance, Vertex};
        fn buffer(
            array_stride: u64,
            step_mode: wgpu::VertexStepMode,
            attributes: &[wgpu::VertexAttribute],
        ) -> Option<wgpu::VertexBufferLayout<'_>> {
            Some(wgpu::VertexBufferLayout {
                array_stride,
                step_mode,
                attributes,
            })
        }
        let ground = pipeline(
            "ground",
            "paint_ground",
            &[
                buffer(12, Vertex, &wgpu::vertex_attr_array![0 => Float32x3]),
                buffer(8, Instance, &wgpu::vertex_attr_array![1 => Float32x2]),
            ],
            true,
        );
        let corner = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2];
        let each = wgpu::vertex_attr_array![3 => Float32x4, 4 => Float32x4, 5 => Float32x4];
        let point = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x4];
        let house_buffers = [buffer(32, Vertex, &corner), buffer(48, Instance, &each)];
        let body_buffers = [buffer(40, Vertex, &point)];
        let stride = shapes::CORNER as u64 * 4;
        let corner = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x3, 3 => Float32x2];
        let each = wgpu::vertex_attr_array![4 => Float32x4, 5 => Float32x4, 6 => Float32x2, 7 => Uint16x4, 8 => Unorm8x4];
        let piece_buffers = [
            buffer(stride, Vertex, &corner),
            buffer(size_of::<Placed>() as u64, Instance, &each),
        ];
        let house = pipeline("piece", "paint_house", &piece_buffers, true);
        let far_house = pipeline("far_house", "paint_house", &house_buffers, true);
        let body = pipeline("body", "paint_body", &body_buffers, true);
        let shadow = |vertex: &str, buffers: &[Option<wgpu::VertexBufferLayout>]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(vertex),
                layout: Some(&shadow_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vertex),
                    compilation_options: Default::default(),
                    buffers,
                },
                primitive: Default::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: Default::default(),
                    bias: wgpu::DepthBiasState {
                        constant: 2,
                        slope_scale: 1.5,
                        clamp: 0.,
                    },
                }),
                multisample: Default::default(),
                fragment: None,
                multiview_mask: None,
                cache: None,
            })
        };
        let house_shadow = shadow("piece_shadow", &piece_buffers);
        let body_shadow = shadow("body_shadow", &body_buffers);
        let air = pipeline("air", "paint_air", &[], false);
        let keep = |mesh: Mesh| Kept {
            count: mesh.order.len() as u32,
            corners: device.create_buffer_init(&BufferInitDescriptor {
                label: None,
                contents: bytemuck::cast_slice(&mesh.corners),
                usage: wgpu::BufferUsages::VERTEX,
            }),
            order: device.create_buffer_init(&BufferInitDescriptor {
                label: None,
                contents: bytemuck::cast_slice(&mesh.order),
                usage: wgpu::BufferUsages::INDEX,
            }),
        };
        let (numbers, sorted, blocks) = sort_houses(walk);
        let houses = device.create_buffer_init(&BufferInitDescriptor {
            label: None,
            // An empty buffer cannot be bound.
            contents: if numbers.is_empty() {
                &[0; 48]
            } else {
                bytemuck::cast_slice(&numbers)
            },
            usage: wgpu::BufferUsages::VERTEX,
        });
        let singles = walk.town.houses.iter().filter(|house| house.single);
        let singles = singles
            .take(MOST_SINGLES)
            .map(|house| {
                let around = house.half.length() + 20.;
                together(&device, walk, std::iter::once(house), house.place, around)
            })
            .collect();
        let changing = |size| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let all = land.across.div_ceil(CHUNK) * land.down.div_ceil(CHUNK);
        let figure = Body::new();
        let order = device.create_buffer_init(&BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&figure.order),
            usage: wgpu::BufferUsages::INDEX,
        });
        Self {
            chunks: [32, 16, 8].map(|parts| keep(shapes::chunk(parts))),
            forms: FORMS.map(|form| [true, false].map(|fine| keep(shapes::piece(form, fine)))),
            grown: HashMap::new(),
            singles,
            patient: false,
            far_model: keep(shapes::simple_house()),
            points_buffer: changing((figure.len() * size_of::<Point>()) as u64),
            points: Vec::new(),
            figure,
            order,
            places: changing(all as u64 * 8),
            houses,
            blocks,
            sorted,
            scene,
            group,
            air,
            ground,
            house,
            far_house,
            body,
            house_shadow,
            body_shadow,
            shade_scenes,
            shades,
            shade_group,
            shade_layout,
            both_shades: both,
            closer,
            letters,
            pictures,
            posters,
            has_posters: false,
            stuffs: none.about,
            format,
            target: None,
            lights,
            device,
            queue,
        }
    }

    /// Puts pictures of real materials on everything.
    pub fn dress(&mut self, materials: &crate::materials::Materials) {
        self.pictures = stuffed(&self.device, &self.queue, materials);
        self.stuffs = materials.about;
        self.bind();
    }

    /// Real posters for the bills on walls: four beside each other, in two rows, as RGBA.
    pub fn post(&mut self, pixels: Vec<u8>, wide: u32, high: u32) -> bool {
        let fits =
            |side: u32| side.is_power_of_two() && side <= 2048 || side % 256 == 0 && side <= 2048;
        if !fits(wide)
            || !fits(high)
            || wide * high == 0
            || pixels.len() != (wide * high * 4) as usize
        {
            return false;
        }
        self.posters = posted(&self.device, &self.queue, pixels, wide, high);
        self.has_posters = true;
        self.bind();
        true
    }

    fn bind(&mut self) {
        self.shade_group = second_group(
            &self.device,
            &self.shade_layout,
            &self.both_shades,
            &self.closer,
            [&self.pictures, &self.letters, &self.posters],
        );
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// Needed after the relief or the sun changed.
    pub fn light_again(&self, walk: &Walk) {
        let size = (walk.land.across as u32, walk.land.down as u32);
        write(
            &self.queue,
            &self.lights,
            0,
            size,
            4,
            &walk.land.light(walk.sun, walk.relief),
        );
    }

    pub fn paint(&mut self, walk: &Walk, onto: &wgpu::TextureView, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        if self
            .target
            .as_ref()
            .is_none_or(|target| target.size != (width, height))
        {
            let make = |format| {
                self.device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: None,
                        size: wgpu::Extent3d {
                            width,
                            height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: SAMPLES,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                        view_formats: &[],
                        texture_binding_view_dimension: None,
                    })
                    .create_view(&Default::default())
            };
            self.target = Some(Target {
                size: (width, height),
                color: make(self.format),
                depth: make(DEPTH),
            });
        }

        let land = &walk.land;
        let camera = walk.camera(width as f32 / height as f32);
        let foot = walk.foot();
        let risen = walk.risen();
        let tall = walk.relief * risen;
        self.figure.pose(
            &walk.walker,
            foot,
            |place| land.height(place) * tall,
            walk.time,
            &mut self.points,
        );
        self.queue
            .write_buffer(&self.points_buffer, 0, bytemuck::cast_slice(&self.points));

        // Houses with all their details, square by square.
        let eye = Vec2::new(camera.eye.x, camera.eye.z);
        let middle = walk.walker.place.lerp(eye, 0.5);
        if walk.walking() && walk.show_houses {
            self.grow_near(walk, middle);
        } else if !walk.walking() && risen == 0. {
            self.grown.clear();
        }

        let Some(target) = &self.target else { return };
        let mut scene = Scene {
            view: camera.around,
            back: camera.around.inverse(),
            shade: REACH.map(|reach| shade_view(walk.sun, foot, reach)),
            eye: camera.eye.extend(walk.time),
            sun: walk.sun.extend(risen),
            size: Vec4::new(
                land.size.x,
                land.size.y,
                land.across as f32,
                land.down as f32,
            ),
            near: Vec4::new(middle.x, middle.y, NEAR, walk.houses_risen()),
            more: Vec4::new(
                walk.relief,
                REACH[0] * 2. / SHADE as f32,
                REACH[1] * 2. / SHADE as f32,
                0.,
            ),
            words: Vec4::new(
                walk.town.times.texts.first() as f32,
                self.has_posters as u8 as f32,
                0.,
                0.,
            ),
            foot: (foot - camera.eye).extend(walk.keep_print as u8 as f32),
            stuffs: self.stuffs,
        };
        self.queue
            .write_buffer(&self.scene, 0, bytemuck::bytes_of(&scene));
        for (n, (buffer, _)) in self.shade_scenes.iter().enumerate() {
            scene.more.w = n as f32;
            self.queue
                .write_buffer(buffer, 0, bytemuck::bytes_of(&scene));
        }

        // Which chunks can be seen, and how finely.
        let planes = planes(&camera.view);
        let seen = |middle: Vec3, around: f32| {
            planes
                .iter()
                .all(|plane| plane.truncate().dot(middle) + plane.w > -around)
        };
        let step = land.step();
        let half = step * CHUNK as f32 / 2.;
        let mut lists: [Vec<[f32; 2]>; 3] = Default::default();
        for z in (0..land.down - 1).step_by(CHUNK) {
            for x in (0..land.across - 1).step_by(CHUNK) {
                let middle = Vec2::new(x as f32, z as f32) * step + half;
                let middle = Vec3::new(
                    middle.x,
                    land.height(middle) * walk.relief * risen,
                    middle.y,
                );
                if !seen(middle, half.length() + 300.) {
                    continue;
                }
                let far = middle.distance(camera.eye) / (half.x * 2.);
                let level = if far < 5. {
                    0
                } else if far < 14. {
                    1
                } else {
                    2
                };
                lists[level].push([x as f32, z as f32]);
            }
        }
        self.queue
            .write_buffer(&self.places, 0, bytemuck::cast_slice(&lists.concat()));
        let with = |pass: &mut wgpu::RenderPass, mesh: &Kept| {
            pass.set_vertex_buffer(0, mesh.corners.slice(..));
            pass.set_index_buffer(mesh.order.slice(..), wgpu::IndexFormat::Uint16);
        };
        // `reach` is how far the fine pieces matter, and `all` how far anything does.
        let draw_near = |pass: &mut wgpu::RenderPass, fine: f32, all: f32, everywhere: bool| {
            let grown = self.grown.values().map(|one| (one, all));
            let singles = self
                .singles
                .iter()
                .map(|one| (one, all.max(SINGLE.min(all * 99.))));
            for (one, all) in grown.chain(singles) {
                let far = one.middle.distance(middle) - one.around;
                let high = land.height(one.middle) * walk.relief;
                let at = Vec3::new(one.middle.x, high, one.middle.y);
                if one.count == 0 || far > all || !everywhere && !seen(at, one.around + 90.) {
                    continue;
                }
                let detail = if far < fine { 0 } else { 1 };
                for (models, [start, coarse, end]) in self.forms.iter().zip(one.ranges) {
                    let end = if detail == 0 { end } else { coarse };
                    if end > start {
                        with(pass, &models[detail]);
                        // WebGL cannot start at a later instance, so the buffer starts there.
                        let each = size_of::<Placed>() as u64;
                        let bytes = start as u64 * each..end as u64 * each;
                        pass.set_vertex_buffer(1, one.pieces.slice(bytes));
                        pass.draw_indexed(0..models[detail].count, 0, 0..end - start);
                    }
                }
            }
        };
        let draw_body = |pass: &mut wgpu::RenderPass| {
            if !walk.show_walker {
                return;
            }
            pass.set_vertex_buffer(0, self.points_buffer.slice(..));
            pass.set_index_buffer(self.order.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..self.figure.order.len() as u32, 0, 0..1);
        };
        let mut encoder = self.device.create_command_encoder(&Default::default());
        for (n, ((_, group), view)) in self.shade_scenes.iter().zip(&self.shades).enumerate() {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, group, &[]);
            if walk.down() {
                pass.set_pipeline(&self.house_shadow);
                draw_near(&mut pass, REACH[0] * (1 - n) as f32, REACH[n] * 1.3, true);
                pass.set_pipeline(&self.body_shadow);
                draw_body(&mut pass);
            }
        }
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.color,
                    depth_slice: None,
                    resolve_target: Some(onto),
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Discard,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &target.depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.group, &[]);
            pass.set_bind_group(1, &self.shade_group, &[]);
            if walk.down() {
                pass.set_pipeline(&self.body);
                draw_body(&mut pass);
            }
            if walk.houses_risen() > 0. {
                pass.set_pipeline(&self.house);
                draw_near(&mut pass, FINE, NEAR * 2., false);
                pass.set_pipeline(&self.far_house);
                with(&mut pass, &self.far_model);
                let mut draw = |range: &Range<u32>| {
                    if !range.is_empty() {
                        let bytes = range.start as u64 * 48..range.end as u64 * 48;
                        pass.set_vertex_buffer(1, self.houses.slice(bytes));
                        pass.draw_indexed(0..self.far_model.count, 0, 0..range.len() as u32);
                    }
                };
                for block in &self.blocks {
                    let high = land.height(block.middle) * walk.relief;
                    let at = Vec3::new(block.middle.x, high, block.middle.y);
                    if !seen(at, BLOCK + 200.) {
                        continue;
                    }
                    // Squares that are grown are left out, and the others drawn together.
                    let mut run = block.range.start..block.range.start;
                    for (square, range) in &block.squares {
                        if self.grown.contains_key(square) {
                            draw(&run);
                            run = range.end..range.end;
                        } else {
                            run.end = range.end;
                        }
                    }
                    draw(&run);
                }
            }
            pass.set_pipeline(&self.ground);
            let mut start = 0;
            for (mesh, list) in self.chunks.iter().zip(&lists) {
                let end = start + list.len() as u64 * 8;
                if end > start {
                    with(&mut pass, mesh);
                    pass.set_vertex_buffer(1, self.places.slice(start..end));
                    pass.draw_indexed(0..mesh.count, 0, 0..list.len() as u32);
                }
                start = end;
            }
            pass.set_pipeline(&self.air);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit([encoder.finish()]);
    }
}

/// Grows buildings and sorts their pieces by form.
fn together<'a>(
    device: &wgpu::Device,
    walk: &Walk,
    houses: impl Iterator<Item = &'a House>,
    middle: Vec2,
    around: f32,
) -> Grown {
    let mut sorted: [[Vec<Placed>; 2]; FORMS.len()] = Default::default();
    let times = &walk.town.times;
    for house in houses {
        let Some(plan) = times.plans.get(house.plan as usize) else {
            continue;
        };
        let site = Site {
            half: house.half,
            seed: house.seed,
            single: house.single,
            beside: walk.town.beside(house),
        };
        let street = street(house, walk);
        for piece in grow(plan, times, &site) {
            sorted[piece.form as usize][piece.is_fine() as usize].push(piece.placed(house, street));
        }
    }
    let mut ranges = [[0; 3]; FORMS.len()];
    let mut all: Vec<Placed> = Vec::new();
    for (range, [coarse, fine]) in ranges.iter_mut().zip(&sorted) {
        let start = all.len() as u32;
        all.extend_from_slice(coarse);
        let middle = all.len() as u32;
        all.extend_from_slice(fine);
        *range = [start, middle, all.len() as u32];
    }
    Grown {
        pieces: device.create_buffer_init(&BufferInitDescriptor {
            label: None,
            contents: if all.is_empty() {
                &[0; 64]
            } else {
                bytemuck::cast_slice(&all)
            },
            usage: wgpu::BufferUsages::VERTEX,
        }),
        count: all.len(),
        ranges,
        middle,
        around,
    }
}

/// What the sun sees of the ground around a place.
fn shade_view(sun: Vec3, around: Vec3, reach: f32) -> Mat4 {
    let turn = Mat4::look_to_rh(Vec3::ZERO, -sun, Vec3::Y);
    // In steps of whole points, or the edges of shadows would crawl.
    let step = reach * 2. / SHADE as f32;
    let middle = turn.transform_point3(around);
    let middle = Vec3::new(
        (middle.x / step).round() * step,
        (middle.y / step).round() * step,
        middle.z,
    );
    Mat4::orthographic_rh(-reach, reach, -reach, reach, -400., 400.)
        * Mat4::from_translation(-middle)
        * turn
}

/// What is written on walls and boards, with smaller copies for far away.
fn written(device: &wgpu::Device, queue: &wgpu::Queue, texts: &Texts) -> wgpu::TextureView {
    let mut pixels = texts.pictures();
    let size = wgpu::Extent3d {
        width: letters::WIDE as u32,
        height: letters::HIGH as u32,
        depth_or_array_layers: (pixels.len() / (letters::WIDE * letters::HIGH)) as u32,
    };
    let levels = 6;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size,
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    for level in 0..levels {
        let (wide, high) = (size.width >> level, size.height >> level);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: level,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(wide),
                rows_per_image: Some(high),
            },
            wgpu::Extent3d {
                width: wide,
                height: high,
                ..size
            },
        );
        pixels = pixels
            .chunks_exact(wide as usize * 2)
            .flat_map(|rows| {
                let (up, low) = rows.split_at(wide as usize);
                up.as_chunks::<2>()
                    .0
                    .iter()
                    .zip(low.as_chunks::<2>().0)
                    .map(|(a, b)| {
                        let sum = a.iter().chain(b).map(|&one| one as u32).sum::<u32>();
                        (sum / 4) as u8
                    })
            })
            .collect();
    }
    texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..Default::default()
    })
}
/// The pictures of materials for a card.
fn stuffed(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    materials: &crate::materials::Materials,
) -> wgpu::TextureView {
    let layers = crate::materials::COUNT as u32;
    let levels = materials.levels.len() as u32;
    let pictures = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: materials.side,
            height: materials.side,
            depth_or_array_layers: layers,
        },
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    for (level, pixels) in materials.levels.iter().enumerate() {
        let side = materials.side >> level;
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &pictures,
                mip_level: level as u32,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(side * 4),
                rows_per_image: Some(side),
            },
            wgpu::Extent3d {
                width: side,
                height: side,
                depth_or_array_layers: layers,
            },
        );
    }
    pictures.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..Default::default()
    })
}

/// Real posters, four by two in one picture, with smaller copies for far away.
fn posted(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    mut pixels: Vec<u8>,
    wide: u32,
    high: u32,
) -> wgpu::TextureView {
    let size = wgpu::Extent3d {
        width: wide,
        height: high,
        depth_or_array_layers: 1,
    };
    let levels = (wide.min(high).ilog2() + 1).min(5);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size,
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    for level in 0..levels {
        let (wide, high) = (wide >> level, high >> level);
        let mut at = texture.as_image_copy();
        at.mip_level = level;
        queue.write_texture(
            at,
            &pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(wide * 4),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width: wide,
                height: high,
                depth_or_array_layers: 1,
            },
        );
        if level + 1 < levels {
            let point = |x: u32, y: u32, c: u32| pixels[((y * wide + x) * 4 + c) as usize] as u32;
            let mut next = Vec::with_capacity(pixels.len() / 4);
            for y in 0..high / 2 {
                for x in 0..wide / 2 {
                    next.extend((0..4).map(|c| {
                        let (x, y) = (x * 2, y * 2);
                        let sum = point(x, y, c)
                            + point(x + 1, y, c)
                            + point(x, y + 1, c)
                            + point(x + 1, y + 1, c);
                        (sum / 4) as u8
                    }));
                }
            }
            pixels = next;
        }
    }
    texture.create_view(&Default::default())
}

/// A house as the shader takes it.
/// The shadows, and what things are made of.
fn second_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    shades: &wgpu::TextureView,
    closer: &wgpu::Sampler,
    [pictures, letters, posters]: [&wgpu::TextureView; 3],
) -> wgpu::BindGroup {
    let again = wgpu::AddressMode::Repeat;
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        address_mode_u: again,
        address_mode_v: again,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Linear,
        anisotropy_clamp: 16,
        ..Default::default()
    });
    let resources = [
        wgpu::BindingResource::TextureView(shades),
        wgpu::BindingResource::Sampler(closer),
        wgpu::BindingResource::TextureView(pictures),
        wgpu::BindingResource::Sampler(&sampler),
        wgpu::BindingResource::TextureView(letters),
        wgpu::BindingResource::TextureView(posters),
    ];
    let mut binding = 0;
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout,
        entries: &resources.map(|resource| {
            binding += 1;
            wgpu::BindGroupEntry {
                binding: binding - 1,
                resource,
            }
        }),
    })
}

/// How high the street is at the door of a house.
fn street(house: &House, walk: &Walk) -> f32 {
    let (_, front) = house.axes();
    walk.land.height(house.place + front * (house.half.y + 1.))
}

/// A house from afar, as the shader takes it.
fn numbers(house: &House, walk: &Walk) -> [f32; 12] {
    let times = &walk.town.times;
    let Some(plan) = times.plans.get(house.plan as usize) else {
        return [0.; 12];
    };
    let (sin, cos) = house.turn.sin_cos();
    let seen = outline(plan, times, house.seed, house.half);
    let root = seen.color.clamp(Vec3::ZERO, Vec3::ONE).map(f32::sqrt) * 255.;
    let color = (root.x as u32) << 16 | (root.y as u32) << 8 | root.z as u32;
    [
        house.place.x,
        house.place.y,
        street(house, walk),
        house.seed,
        cos,
        sin,
        seen.gable as u8 as f32 + seen.stuff as u8 as f32 * 2.,
        seen.top,
        house.half.x,
        seen.eaves,
        house.half.y,
        color as f32,
    ]
}

/// All houses as the shader takes them, block by block and square by square, and which each is.
fn sort_houses(walk: &Walk) -> (Vec<[f32; 12]>, Vec<u32>, Vec<Block>) {
    let in_steps = |place: Vec2, step: f32| {
        let at = (place / step).floor().as_ivec2();
        (at.x, at.y)
    };
    let houses = &walk.town.houses;
    let mut sorted: Vec<u32> = (0..houses.len() as u32)
        .filter(|&n| !houses[n as usize].single)
        .collect();
    let name = |n: u32| {
        let place = houses[n as usize].place;
        let ((bx, bz), (x, z)) = (in_steps(place, BLOCK), in_steps(place, GROWN));
        (bz, bx, z, x)
    };
    sorted.sort_by_cached_key(|&n| name(n));
    let mut all = Vec::with_capacity(sorted.len());
    let mut blocks: Vec<Block> = Vec::new();
    let mut last = None;
    for &n in &sorted {
        let at = all.len() as u32;
        let (bz, bx, z, x) = name(n);
        if last != Some((bz, bx)) {
            last = Some((bz, bx));
            blocks.push(Block {
                range: at..at,
                middle: (Vec2::new(bx as f32, bz as f32) + 0.5) * BLOCK,
                squares: Vec::new(),
            });
        }
        if let Some(block) = blocks.last_mut() {
            block.range.end = at + 1;
            match block.squares.last_mut() {
                Some((square, range)) if *square == (x, z) => range.end = at + 1,
                _ => block.squares.push(((x, z), at..at + 1)),
            }
        }
        all.push(numbers(&houses[n as usize], walk));
    }
    (all, sorted, blocks)
}

/// Five of the six sides of what the camera sees, pointing inwards.
fn planes(view: &Mat4) -> [Vec4; 5] {
    let rows = view.transpose();
    let plane = |v: Vec4| v / v.truncate().length().max(1e-9);
    [
        plane(rows.w_axis + rows.x_axis),
        plane(rows.w_axis - rows.x_axis),
        plane(rows.w_axis + rows.y_axis),
        plane(rows.w_axis - rows.y_axis),
        plane(rows.z_axis),
    ]
}

fn texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    size: (u32, u32),
    format: wgpu::TextureFormat,
    levels: &[&[u8]],
) -> wgpu::Texture {
    texture_of(device, queue, size, format, 4, levels)
}

fn texture_of(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    (width, height): (u32, u32),
    format: wgpu::TextureFormat,
    bytes: u32,
    levels: &[&[u8]],
) -> wgpu::Texture {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: levels.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    for (level, data) in levels.iter().enumerate() {
        let size = ((width >> level).max(1), (height >> level).max(1));
        write(queue, &texture, level as u32, size, bytes, data);
    }
    texture
}

fn write(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    level: u32,
    (width, height): (u32, u32),
    bytes: u32,
    data: &[u8],
) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: level,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * bytes),
            rows_per_image: None,
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
}

/// Each picture half as large as the one before, down to one pixel.
fn halves(sheet: &Sheet) -> Vec<Vec<u8>> {
    let mut levels: Vec<Vec<u8>> = Vec::new();
    let (mut width, mut height) = (sheet.width as usize, sheet.height as usize);
    while width > 1 || height > 1 {
        let (w, h) = ((width / 2).max(1), (height / 2).max(1));
        let from = levels.last().map_or(sheet.pixels, Vec::as_slice);
        let mut to = vec![0u8; w * h * 4];
        for y in 0..h {
            let (a, b) = (y * 2 * width, (y * 2 + 1).min(height - 1) * width);
            for x in 0..w {
                let (l, r) = (x * 2, (x * 2 + 1).min(width - 1));
                for c in 0..4 {
                    let sum: u32 = [a + l, a + r, b + l, b + r]
                        .iter()
                        .map(|&i| from[i * 4 + c] as u32)
                        .sum();
                    to[(y * w + x) * 4 + c] = ((sum + 2) / 4) as u8;
                }
            }
        }
        levels.push(to);
        (width, height) = (w, h);
    }
    levels
}
