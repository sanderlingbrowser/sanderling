//! Textures, copies, clears and reads, checked on whatever Vulkan there is.

use glow::*;
use sanderling_webgl::copies::{
    Clear, ClearColor, Targets, read_buffer, read_pixels, read_pixels_to_buffer,
};
use sanderling_webgl::format::{ALPHA8, Format, LUMINANCE8};
use sanderling_webgl::gpu::{Gpu, Recorder, Use};
use sanderling_webgl::texture::{
    Attachment, Blanks, Data, Pixels, SamplerCache, SamplerState, Texture, Unpack,
    renderbuffer_storage,
};

struct Errors;

impl log::Log for Errors {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() == log::Level::Error
    }
    fn log(&self, record: &log::Record) {
        // The handler for errors that nobody expected writes here.
        if self.enabled(record.metadata()) {
            eprintln!("{}", record.args());
            COUNT.with(|count| count.set(count.get() + 1));
        }
    }
    fn flush(&self) {}
}

thread_local! {
    static COUNT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// A recorder that fails the test if wgpu found an error.
struct Checked(Recorder);

impl std::ops::Deref for Checked {
    type Target = Recorder;
    fn deref(&self) -> &Recorder {
        &self.0
    }
}
impl std::ops::DerefMut for Checked {
    fn deref_mut(&mut self) -> &mut Recorder {
        &mut self.0
    }
}
impl Drop for Checked {
    fn drop(&mut self) {
        self.0.finish();
        if !std::thread::panicking() {
            assert_eq!(COUNT.get(), 0, "wgpu reported errors");
        }
    }
}

fn recorder() -> Checked {
    let _ = log::set_logger(&Errors);
    log::set_max_level(log::LevelFilter::Error);
    Checked(Recorder::new(Gpu::new().unwrap()))
}

/// Without swizzled views, clear_texture and free row lengths.
fn poor_recorder() -> Checked {
    let _ = log::set_logger(&Errors);
    log::set_max_level(log::LevelFilter::Error);
    Checked(Recorder::new(
        Gpu::with_features(wgpu::Features::empty()).unwrap(),
    ))
}

fn pixels(format: u32, ty: u32, data: &[u8]) -> Pixels<'_> {
    Pixels {
        format,
        ty,
        unpack: Unpack {
            alignment: 1,
            ..Default::default()
        },
        data: Data::Bytes(data),
    }
}

fn nothing(format: u32, ty: u32) -> Pixels<'static> {
    Pixels {
        data: Data::None,
        ..pixels(format, ty, &[])
    }
}

fn read(recorder: &mut Recorder, texture: &mut Texture, level: u32, layer: u32) -> Vec<u8> {
    let attachment = texture.attachment(recorder, level, layer).unwrap();
    let [width, height] = attachment.size.map(|side| side as i32);
    read_pixels(
        recorder,
        &attachment,
        [0, 0, width, height],
        RGBA,
        UNSIGNED_BYTE,
    )
    .unwrap()
}

fn rgba(recorder: &mut Recorder, size: [u32; 2], data: &[u8]) -> Texture {
    let mut texture = Texture::new(TEXTURE_2D);
    let size = [size[0], size[1], 1];
    let data = pixels(RGBA, UNSIGNED_BYTE, data);
    texture
        .tex_image(recorder, TEXTURE_2D, 0, RGBA, size, &data)
        .unwrap();
    texture
}

fn noise(length: usize) -> Vec<u8> {
    let mut state = 1u32;
    (0..length)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect()
}

fn nearest() -> SamplerState {
    SamplerState {
        min_filter: NEAREST,
        mag_filter: NEAREST,
        wrap: [CLAMP_TO_EDGE; 3],
        ..Default::default()
    }
}

/// Draws the texture over a target of this size, as a shader sees it.
fn sample(
    recorder: &mut Recorder,
    texture: &mut Texture,
    sampler: &SamplerState,
    size: [u32; 2],
    lookup: &str,
) -> Option<Vec<f32>> {
    let mut sampled = texture.sample_view(recorder, sampler)?.clone();
    let kind = match sampled.dimension {
        wgpu::TextureViewDimension::Cube => "cube",
        wgpu::TextureViewDimension::D3 => "3d",
        wgpu::TextureViewDimension::D2Array => "2d_array",
        _ => "2d",
    };
    if sampled.sample_type == wgpu::TextureSampleType::Depth {
        sampled.sample_type = wgpu::TextureSampleType::Float { filterable: false };
    }
    let is_filterable = sampled.sample_type == wgpu::TextureSampleType::Float { filterable: true };
    let gpu = recorder.gpu().clone();
    let device = &gpu.device;
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(
            format!(
                "@group(0) @binding(0) var t: texture_{kind}<f32>;
                @group(0) @binding(1) var s: sampler;
                @vertex fn v(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {{
                    return vec4f(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
                }}
                @fragment fn f(@builtin(position) p: vec4f) -> @location(0) vec4f {{
                    let uv = p.xy / vec2f({}.0, {}.0);
                    return {lookup};
                }}",
                size[0], size[1]
            )
            .into(),
        ),
    });
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: sampled.sample_type,
                    view_dimension: sampled.dimension,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(if is_filterable {
                    wgpu::SamplerBindingType::Filtering
                } else {
                    wgpu::SamplerBindingType::NonFiltering
                }),
                count: None,
            },
        ],
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: None,
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: None,
            compilation_options: Default::default(),
            targets: &[Some(wgpu::TextureFormat::Rgba32Float.into())],
        }),
        multiview_mask: None,
        cache: None,
    });
    let mut samplers = SamplerCache::default();
    let (sampler, _) = samplers.get(device, sampler, sampled.sample_type);
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&sampled.view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });
    let target = renderbuffer_storage(recorder, 0, RGBA32F, size[0], size[1])
        .unwrap()
        .unwrap();
    recorder.uses(&target.in_use);
    recorder.uses(&texture.in_use);
    {
        let mut pass = recorder
            .main()
            .begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Default::default(),
                })],
                ..Default::default()
            });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.draw(0..3, 0..1);
    }
    let all = [0, 0, size[0] as i32, size[1] as i32];
    let bytes = read_pixels(recorder, &target, all, RGBA, FLOAT).unwrap();
    Some(
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|value| f32::from_le_bytes(*value))
            .collect(),
    )
}

const FLAT: &str = "textureSampleLevel(t, s, uv, 0.0)";

#[track_caller]
fn near(got: &[f32], want: &[f32]) {
    assert_eq!(got.len(), want.len());
    for (a, b) in got.iter().zip(want) {
        assert!((a - b).abs() < 0.004, "{got:?} is not {want:?}");
    }
}

#[test]
fn upload_and_read() {
    let mut recorder = recorder();
    let data = noise(37 * 11 * 4);
    let mut texture = rgba(&mut recorder, [37, 11], &data);
    assert_eq!(read(&mut recorder, &mut texture, 0, 0), data);
    // A part, with every unpack parameter.
    let part = noise(1000);
    let unpack = Unpack {
        alignment: 8,
        row_length: 9,
        skip_pixels: 2,
        skip_rows: 3,
        skip_images: 9,
        image_height: 2,
    };
    let change = Pixels {
        unpack,
        ..pixels(RGBA, UNSIGNED_BYTE, &part)
    };
    texture
        .tex_sub_image(&mut recorder, TEXTURE_2D, 0, [5, 6, 0], [3, 4, 1], &change)
        .unwrap();
    let mut want = data.clone();
    for y in 0..4 {
        for x in 0..3 * 4 {
            want[((y + 6) * 37 + 5) * 4 + x] = part[(y + 3) * 40 + 8 + x];
        }
    }
    assert_eq!(read(&mut recorder, &mut texture, 0, 0), want);
    // Too short, outside, wrong type.
    let short = pixels(RGBA, UNSIGNED_BYTE, &part[..47]);
    let sub = |texture: &mut Texture, recorder: &mut Recorder, x, pixels| {
        texture.tex_sub_image(recorder, TEXTURE_2D, 0, [x, 0, 0], [3, 4, 1], pixels)
    };
    assert_eq!(
        sub(&mut texture, &mut recorder, 0, &short),
        Err(INVALID_OPERATION)
    );
    let long = pixels(RGBA, UNSIGNED_BYTE, &part);
    assert_eq!(
        sub(&mut texture, &mut recorder, 35, &long),
        Err(INVALID_VALUE)
    );
    assert_eq!(
        sub(&mut texture, &mut recorder, u32::MAX, &long),
        Err(INVALID_VALUE)
    );
    let integers = pixels(RGBA_INTEGER, UNSIGNED_BYTE, &part);
    assert_eq!(
        sub(&mut texture, &mut recorder, 0, &integers),
        Err(INVALID_OPERATION)
    );
    // Huge.
    assert_eq!(
        texture.tex_image(
            &mut recorder,
            TEXTURE_2D,
            0,
            RGBA,
            [1 << 30, 1, 1],
            &nothing(RGBA, UNSIGNED_BYTE)
        ),
        Err(INVALID_VALUE)
    );
}

#[test]
fn read_outside_and_convert() {
    let mut recorder = recorder();
    let data = noise(4 * 4 * 4);
    let mut texture = rgba(&mut recorder, [4, 4], &data);
    let from = texture.attachment(&mut recorder, 0, 0).unwrap();
    let got = read_pixels(&mut recorder, &from, [-1, 3, 6, 2], RGBA, UNSIGNED_BYTE).unwrap();
    let mut want = vec![0; 6 * 2 * 4];
    want[4..20].copy_from_slice(&data[48..]);
    assert_eq!(got, want);
    let far = [i32::MAX, i32::MIN, 1, 1];
    let got = read_pixels(&mut recorder, &from, far, RGBA, UNSIGNED_BYTE);
    assert_eq!(got.unwrap(), [0; 4]);
    let got = read_pixels(&mut recorder, &from, [1, 0, 1, 1], RGBA, FLOAT).unwrap();
    let got: Vec<_> = got
        .chunks(4)
        .map(|v| f32::from_le_bytes(v.try_into().unwrap()))
        .collect();
    near(&got, &[4, 5, 6, 7].map(|at| f32::from(data[at]) / 255.0));
    assert!(read_pixels(&mut recorder, &from, [0, 0, 1, 1], RGBA_INTEGER, INT).is_none());
}

#[test]
fn formats_look_right_to_shaders() {
    for mut recorder in [recorder(), poor_recorder()] {
        let half = 0x3800u16.to_le_bytes();
        let float = 0.25f32.to_le_bytes();
        let halves = |count: usize| half.repeat(count);
        let floats = |count: usize| float.repeat(count);
        type Row<'a> = (u32, u32, u32, &'a [u8], [f32; 4]);
        let rows: &[Row] = &[
            (
                RGBA,
                RGBA,
                UNSIGNED_BYTE,
                &[255, 0, 51, 102],
                [1.0, 0.0, 0.2, 0.4],
            ),
            (
                RGBA8,
                RGBA,
                UNSIGNED_BYTE,
                &[255, 0, 51, 102],
                [1.0, 0.0, 0.2, 0.4],
            ),
            (
                RGBA,
                BGRA,
                UNSIGNED_BYTE,
                &[51, 0, 255, 102],
                [1.0, 0.0, 0.2, 0.4],
            ),
            (RGB, RGB, UNSIGNED_BYTE, &[255, 0, 51], [1.0, 0.0, 0.2, 1.0]),
            (
                RGB,
                RGB,
                UNSIGNED_SHORT_5_6_5,
                &[0x1F, 0xF8],
                [1.0, 0.0, 1.0, 1.0],
            ),
            (
                RGBA,
                RGBA,
                UNSIGNED_SHORT_4_4_4_4,
                &[0x36, 0xF0],
                [1.0, 0.0, 0.2, 0.4],
            ),
            (
                RGBA,
                RGBA,
                UNSIGNED_SHORT_5_5_5_1,
                &[0x01, 0xF8],
                [1.0, 0.0, 0.0, 1.0],
            ),
            (
                RGB5_A1,
                RGBA,
                UNSIGNED_INT_2_10_10_10_REV,
                &[0xFF, 3, 0, 0],
                [1.0, 0.0, 0.0, 0.0],
            ),
            (
                LUMINANCE,
                LUMINANCE,
                UNSIGNED_BYTE,
                &[51],
                [0.2, 0.2, 0.2, 1.0],
            ),
            (ALPHA, ALPHA, UNSIGNED_BYTE, &[51], [0.0, 0.0, 0.0, 0.2]),
            (
                LUMINANCE_ALPHA,
                LUMINANCE_ALPHA,
                UNSIGNED_BYTE,
                &[51, 102],
                [0.2, 0.2, 0.2, 0.4],
            ),
            (ALPHA, ALPHA, FLOAT, &floats(1), [0.0, 0.0, 0.0, 0.25]),
            (
                LUMINANCE,
                LUMINANCE,
                0x8D61,
                &halves(1),
                [0.5, 0.5, 0.5, 1.0],
            ),
            (RGB, RGB, FLOAT, &floats(3), [0.25, 0.25, 0.25, 1.0]),
            (RGBA16F, RGBA, FLOAT, &floats(4), [0.25; 4]),
            (RGB16F, RGB, FLOAT, &floats(3), [0.25, 0.25, 0.25, 1.0]),
            (RGB16F, RGB, HALF_FLOAT, &halves(3), [0.5, 0.5, 0.5, 1.0]),
            (R16F, RED, HALF_FLOAT, &halves(1), [0.5, 0.0, 0.0, 1.0]),
            (R8, RED, UNSIGNED_BYTE, &[51], [0.2, 0.0, 0.0, 1.0]),
            (RG8, RG, UNSIGNED_BYTE, &[51, 102], [0.2, 0.4, 0.0, 1.0]),
            (RG32F, RG, FLOAT, &floats(2), [0.25, 0.25, 0.0, 1.0]),
            (
                RGBA8_SNORM,
                RGBA,
                BYTE,
                &[127, 129, 0, 127],
                [1.0, -1.0, 0.0, 1.0],
            ),
            (RGB8_SNORM, RGB, BYTE, &[127, 129, 0], [1.0, -1.0, 0.0, 1.0]),
            (
                R11F_G11F_B10F,
                RGB,
                FLOAT,
                &floats(3),
                [0.25, 0.25, 0.25, 1.0],
            ),
            (RGB9_E5, RGB, FLOAT, &floats(3), [0.25, 0.25, 0.25, 1.0]),
            (
                RGB10_A2,
                RGBA,
                UNSIGNED_INT_2_10_10_10_REV,
                &[255, 3, 0, 192],
                [1.0, 0.0, 0.0, 1.0],
            ),
            (
                SRGB8_ALPHA8,
                RGBA,
                UNSIGNED_BYTE,
                &[255, 0, 188, 102],
                [1.0, 0.0, 0.5029, 0.4],
            ),
            (
                DEPTH_COMPONENT16,
                DEPTH_COMPONENT,
                UNSIGNED_SHORT,
                &[0, 0x40],
                [0.25, 0.0, 0.0, 1.0],
            ),
            (
                DEPTH_COMPONENT24,
                DEPTH_COMPONENT,
                UNSIGNED_INT,
                &[0, 0, 0, 0x40],
                [0.25, 0.0, 0.0, 1.0],
            ),
            (
                DEPTH_COMPONENT32F,
                DEPTH_COMPONENT,
                FLOAT,
                &float,
                [0.25, 0.0, 0.0, 1.0],
            ),
            (
                DEPTH_STENCIL,
                DEPTH_STENCIL,
                UNSIGNED_INT_24_8,
                &[7, 0, 0, 0x40],
                [0.25, 0.0, 0.0, 1.0],
            ),
        ];
        for (internal, format, ty, data, want) in rows {
            // Several pixels, so that rows and gaps matter.
            let data = data.repeat(15);
            let mut texture = Texture::new(TEXTURE_2D);
            let result = texture.tex_image(
                &mut recorder,
                TEXTURE_2D,
                0,
                *internal,
                [5, 3, 1],
                &pixels(*format, *ty, &data),
            );
            assert_eq!(result, Ok(()), "{internal:x} {format:x} {ty:x}");
            let got = sample(&mut recorder, &mut texture, &nearest(), [5, 3], FLAT);
            let got = got.unwrap_or_else(|| panic!("{internal:x} is incomplete"));
            for got in got.chunks(4) {
                let depth = format == &DEPTH_COMPONENT || format == &DEPTH_STENCIL;
                let count = if depth { 1 } else { 4 };
                near(&got[..count], &want[..count]);
            }
        }
    }
}

#[test]
fn levels_in_any_order() {
    let mut recorder = recorder();
    let color = |level: u32| [level as u8 * 50, 7, 9, 255];
    let mipmapped = SamplerState {
        min_filter: NEAREST_MIPMAP_NEAREST,
        ..nearest()
    };
    for order in [[0, 1, 2, 3], [3, 2, 1, 0], [2, 0, 3, 1]] {
        // Sides that are no powers of two: level 0 cannot be guessed.
        let mut texture = rgba(&mut recorder, [1, 1], &[1; 4]);
        for (done, level) in order.into_iter().enumerate() {
            let size = [11u32 >> level, (5 >> level).max(1), 1];
            let data = color(level).repeat((size[0] * size[1]) as usize);
            texture
                .tex_image(
                    &mut recorder,
                    TEXTURE_2D,
                    level,
                    RGBA,
                    size,
                    &pixels(RGBA, UNSIGNED_BYTE, &data),
                )
                .unwrap();
            let complete = texture.sample_view(&mut recorder, &mipmapped).is_some();
            // The first picture of one pixel is complete until it gets replaced.
            assert_eq!(
                complete,
                done == 3
                    || (done == 0 && order[0] == 3)
                    || (order[0] != 0 && !order[..=done].contains(&0))
            );
        }
        for level in 0..4 {
            let lookup = format!("textureSampleLevel(t, s, uv, {level}.0)");
            let got = sample(&mut recorder, &mut texture, &mipmapped, [1, 1], &lookup).unwrap();
            near(&got, &color(level).map(|value| f32::from(value) / 255.0));
            assert_eq!(
                read(&mut recorder, &mut texture, level, 0)[..4],
                color(level)
            );
        }
        // Base and maximum.
        texture.set_parameter_i32(TEXTURE_BASE_LEVEL, 1).unwrap();
        texture.set_parameter_i32(TEXTURE_MAX_LEVEL, 2).unwrap();
        for (lod, level) in [(0, 1), (1, 2), (9, 2)] {
            let lookup = format!("textureSampleLevel(t, s, uv, {lod}.0)");
            let got = sample(&mut recorder, &mut texture, &mipmapped, [1, 1], &lookup).unwrap();
            near(&got[..1], &[f32::from(color(level)[0]) / 255.0]);
        }
        assert_eq!(
            texture.set_parameter_i32(TEXTURE_BASE_LEVEL, -1),
            Err(INVALID_VALUE)
        );
    }
}

#[test]
fn completeness() {
    let mut recorder = recorder();
    let mut texture = rgba(&mut recorder, [3, 4], &[9; 48]);
    let linear = SamplerState {
        min_filter: LINEAR,
        mag_filter: LINEAR,
        ..nearest()
    };
    assert!(texture.sample_view(&mut recorder, &linear).is_some());
    let own = texture.sampler;
    assert!(texture.sample_view(&mut recorder, &own).is_none());
    texture.strict_sizes = true;
    assert!(texture.sample_view(&mut recorder, &linear).is_some());
    let repeat = SamplerState {
        wrap: [REPEAT; 3],
        ..linear
    };
    assert!(texture.sample_view(&mut recorder, &repeat).is_none());
    let mut integers = Texture::new(TEXTURE_2D);
    let data = pixels(RED_INTEGER, UNSIGNED_BYTE, &[1]);
    integers
        .tex_image(&mut recorder, TEXTURE_2D, 0, R8UI, [1, 1, 1], &data)
        .unwrap();
    assert!(integers.sample_view(&mut recorder, &linear).is_none());
    assert!(integers.sample_view(&mut recorder, &nearest()).is_some());
    // Views are kept.
    let first = integers.sample_view(&mut recorder, &nearest()).unwrap().id;
    assert_eq!(
        integers.sample_view(&mut recorder, &nearest()).unwrap().id,
        first
    );
}

#[test]
fn mipmaps() {
    let mut recorder = recorder();
    for (internal, ty) in [(RGBA8, UNSIGNED_BYTE), (RGBA32F, FLOAT), (RGBA16F, FLOAT)] {
        let mut data = Vec::new();
        for value in 0..64u8 {
            let pixel = [value * 4, 100, 0, 255];
            match ty {
                UNSIGNED_BYTE => data.extend(pixel),
                _ => data.extend(
                    pixel
                        .iter()
                        .flat_map(|v| (f32::from(*v) / 255.0).to_le_bytes()),
                ),
            }
        }
        let mut texture = Texture::new(TEXTURE_2D);
        texture
            .tex_image(
                &mut recorder,
                TEXTURE_2D,
                0,
                internal,
                [8, 8, 1],
                &pixels(RGBA, ty, &data),
            )
            .unwrap();
        texture.generate_mipmap(&mut recorder).unwrap();
        let sampler = SamplerState {
            min_filter: NEAREST_MIPMAP_NEAREST,
            ..nearest()
        };
        let got = sample(
            &mut recorder,
            &mut texture,
            &sampler,
            [1, 1],
            "textureSampleLevel(t, s, uv, 3.0)",
        );
        near(&got.unwrap(), &[126.0 / 255.0, 100.0 / 255.0, 0.0, 1.0]);
        let got = sample(
            &mut recorder,
            &mut texture,
            &sampler,
            [4, 4],
            "textureSampleLevel(t, s, uv, 1.0)",
        );
        near(&got.unwrap()[..1], &[18.0 / 255.0]);
        // Again, with other contents, in the same places.
        let version = texture.version();
        texture.generate_mipmap(&mut recorder).unwrap();
        assert_eq!(texture.version(), version);
    }
    // Volumes shrink in all directions; cubes and arrays keep their layers apart.
    let mut volume = Texture::new(TEXTURE_3D);
    let data: Vec<u8> = (0..4 * 4 * 4)
        .flat_map(|at| [at as u8 / 16 * 60, 0, 0, 255])
        .collect();
    volume
        .tex_image(
            &mut recorder,
            TEXTURE_3D,
            0,
            RGBA8,
            [4, 4, 4],
            &pixels(RGBA, UNSIGNED_BYTE, &data),
        )
        .unwrap();
    volume.generate_mipmap(&mut recorder).unwrap();
    assert_eq!(read(&mut recorder, &mut volume, 1, 0)[0], 30);
    assert_eq!(read(&mut recorder, &mut volume, 1, 1)[0], 150);
    assert_eq!(read(&mut recorder, &mut volume, 2, 0)[0], 90);
    let mut cube = Texture::new(TEXTURE_CUBE_MAP);
    assert_eq!(cube.generate_mipmap(&mut recorder), Err(INVALID_OPERATION));
    for face in 0..6 {
        let data = [face as u8 * 40, 0, 0, 255].repeat(16);
        cube.tex_image(
            &mut recorder,
            TEXTURE_CUBE_MAP_POSITIVE_X + face,
            0,
            RGBA8,
            [4, 4, 1],
            &pixels(RGBA, UNSIGNED_BYTE, &data),
        )
        .unwrap();
    }
    cube.generate_mipmap(&mut recorder).unwrap();
    for face in 0..6 {
        assert_eq!(read(&mut recorder, &mut cube, 2, face)[0], face as u8 * 40);
    }
    let down = "textureSampleLevel(t, s, vec3f(0.0, -1.0, 0.0), 2.0)";
    let sampler = SamplerState::default();
    let got = sample(&mut recorder, &mut cube, &sampler, [1, 1], down).unwrap();
    near(&got[..1], &[120.0 / 255.0]);
}

#[test]
fn storage_and_arrays() {
    for mut recorder in [recorder(), poor_recorder()] {
        let mut texture = Texture::new(TEXTURE_2D_ARRAY);
        texture
            .tex_storage(&mut recorder, 2, RGBA8, [4, 4, 3])
            .unwrap();
        assert_eq!(texture.parameter_i32(TEXTURE_IMMUTABLE_LEVELS), Some(2));
        let data = noise(4 * 4 * 2 * 4);
        texture
            .tex_sub_image(
                &mut recorder,
                TEXTURE_2D_ARRAY,
                0,
                [0, 0, 1],
                [4, 4, 2],
                &pixels(RGBA, UNSIGNED_BYTE, &data),
            )
            .unwrap();
        assert_eq!(read(&mut recorder, &mut texture, 0, 0), [0; 64]);
        assert_eq!(read(&mut recorder, &mut texture, 0, 2), data[64..]);
        let again = texture.tex_image(
            &mut recorder,
            TEXTURE_2D_ARRAY,
            0,
            RGBA8,
            [4, 4, 3],
            &nothing(RGBA, UNSIGNED_BYTE),
        );
        assert_eq!(again, Err(INVALID_OPERATION));
        assert!(texture.attachment(&mut recorder, 0, 3).is_none());
        assert!(texture.attachment(&mut recorder, 2, 0).is_none());
        // glTexImage without data must not show what was there.
        let mut texture = rgba(&mut recorder, [4, 4], &noise(64));
        recorder.submit();
        texture
            .tex_image(
                &mut recorder,
                TEXTURE_2D,
                0,
                RGBA,
                [4, 4, 1],
                &nothing(RGBA, UNSIGNED_BYTE),
            )
            .unwrap();
        assert_eq!(read(&mut recorder, &mut texture, 0, 0), [0; 64]);
        // Formats without alpha have one there.
        texture
            .tex_image(
                &mut recorder,
                TEXTURE_2D,
                0,
                RGB,
                [4, 4, 1],
                &nothing(RGB, UNSIGNED_BYTE),
            )
            .unwrap();
        assert_eq!(
            read(&mut recorder, &mut texture, 0, 0),
            [0, 0, 0, 255].repeat(16)
        );
    }
}

#[test]
fn order_with_drawing() {
    let mut recorder = recorder();
    let mut from = rgba(&mut recorder, [2, 1], &[1; 8]);
    let mut to = rgba(&mut recorder, [2, 1], &[0; 8]);
    let copier = recorder.copier.clone();
    let source = from.attachment(&mut recorder, 0, 0).unwrap();
    let target = to.attachment(&mut recorder, 0, 0).unwrap();
    recorder.uses(&source.in_use);
    recorder.uses(&target.in_use);
    let whole = [0, 0, 2, 1];
    copier.blit(
        &mut recorder,
        &source,
        &target,
        whole,
        whole,
        None,
        false,
        COLOR_BUFFER_BIT,
    );
    // Has to come after the copy, whether it replaces the texture or a part of it.
    from.tex_sub_image(
        &mut recorder,
        TEXTURE_2D,
        0,
        [0; 3],
        [1, 1, 1],
        &pixels(RGBA, UNSIGNED_BYTE, &[2; 4]),
    )
    .unwrap();
    from.tex_image(
        &mut recorder,
        TEXTURE_2D,
        0,
        RGBA,
        [2, 1, 1],
        &pixels(RGBA, UNSIGNED_BYTE, &[3; 8]),
    )
    .unwrap();
    assert_eq!(read(&mut recorder, &mut to, 0, 0), [1; 8]);
    assert_eq!(read(&mut recorder, &mut from, 0, 0), [3; 8]);
}

#[test]
fn blits() {
    let mut recorder = recorder();
    let copier = recorder.copier.clone();
    let data = noise(8 * 8 * 4);
    let mut from = rgba(&mut recorder, [8, 8], &data);
    let source = from.attachment(&mut recorder, 0, 0).unwrap();
    let at = |x: i32, y: i32| {
        if (0..8).contains(&x) && (0..8).contains(&y) {
            let start = ((y * 8 + x) * 4) as usize;
            data[start..start + 4].to_vec()
        } else {
            vec![0; 4]
        }
    };
    for internal in [RGBA8, RGBA4] {
        for (from_rect, to_rect, scissor, map) in [
            (
                [0, 0, 8, 8],
                [0, 0, 8, 8],
                None,
                (|x, y| (x, y)) as fn(i32, i32) -> (i32, i32),
            ),
            ([0, 0, 8, 8], [8, 8, 0, 0], None, |x, y| (7 - x, 7 - y)),
            ([-2, 1, 6, 9], [0, 0, 8, 8], None, |x, y| (x - 2, y + 1)),
            ([2, 2, 6, 6], [0, 0, 8, 8], None, |x, y| {
                (x / 2 + 2, y / 2 + 2)
            }),
            ([0, 0, 8, 8], [-4, 0, 4, 8], Some([1, 2, 2, 100]), |x, y| {
                if (1..3).contains(&x) && y >= 2 {
                    (x + 4, y)
                } else {
                    (-1, 0)
                }
            }),
            ([0, 0, 0, 8], [0, 0, 8, 8], None, |_, _| (-1, -1)),
            (
                [i32::MIN, 0, i32::MAX, 8],
                [i32::MAX, 0, i32::MIN, 8],
                None,
                |x, y| (x, y),
            ),
        ] {
            let mut to = Texture::new(TEXTURE_2D);
            to.tex_storage(&mut recorder, 1, internal, [8, 8, 1])
                .unwrap();
            let target = to.attachment(&mut recorder, 0, 0).unwrap();
            copier.blit(
                &mut recorder,
                &source,
                &target,
                from_rect,
                to_rect,
                scissor,
                false,
                COLOR_BUFFER_BIT,
            );
            let got = read(&mut recorder, &mut to, 0, 0);
            if from_rect[0] == i32::MIN {
                // Only the absence of trouble counts: floats are not exact here.
                continue;
            }
            for (index, got) in got.chunks(4).enumerate() {
                let (x, y) = map(index as i32 % 8, index as i32 / 8);
                assert_eq!(got, at(x, y), "{from_rect:?} {to_rect:?} {index}");
            }
        }
    }
    // Within one picture.
    copier.blit(
        &mut recorder,
        &source,
        &source,
        [0, 0, 4, 4],
        [2, 2, 6, 6],
        None,
        false,
        COLOR_BUFFER_BIT,
    );
    let got = read(&mut recorder, &mut from, 0, 0);
    assert_eq!(got[(3 * 8 + 3) * 4..][..4], at(1, 1));
    // Linear.
    let mut two = rgba(&mut recorder, [2, 1], &[0, 0, 0, 255, 200, 0, 0, 255]);
    let mut one = rgba(&mut recorder, [1, 1], &[0; 4]);
    let (a, b) = (
        two.attachment(&mut recorder, 0, 0).unwrap(),
        one.attachment(&mut recorder, 0, 0).unwrap(),
    );
    copier.blit(
        &mut recorder,
        &a,
        &b,
        [0, 0, 2, 1],
        [0, 0, 1, 1],
        None,
        true,
        COLOR_BUFFER_BIT,
    );
    assert_eq!(read(&mut recorder, &mut one, 0, 0), [100, 0, 0, 255]);
}

fn clear(color: ClearColor) -> Clear {
    Clear {
        color,
        masks: [wgpu::ColorWrites::ALL; 8],
        depth: None,
        stencil: None,
    }
}

#[test]
fn clears_and_resolves() {
    let mut recorder = recorder();
    let copier = recorder.copier.clone();
    let color = renderbuffer_storage(&mut recorder, 3, RGBA8, 4, 4)
        .unwrap()
        .unwrap();
    assert_eq!(color.samples, 4);
    let depth = renderbuffer_storage(&mut recorder, 4, DEPTH24_STENCIL8, 4, 4)
        .unwrap()
        .unwrap();
    let mut all = clear(ClearColor::Float([1.0, 0.2, 0.0, 1.0]));
    all.depth = Some(0.25);
    all.stencil = Some((0xA5, 0xFF));
    copier.clear_rect(
        &mut recorder,
        &[Some(&color)],
        Some(&depth),
        [0, 0, 4, 4],
        &all,
    );
    let mut part = clear(ClearColor::Float([0.0, 1.0, 1.0, 0.0]));
    part.masks[0] = wgpu::ColorWrites::GREEN;
    part.stencil = Some((0, 0x0F));
    copier.clear_rect(
        &mut recorder,
        &[Some(&color)],
        Some(&depth),
        [2, -5, 100, 100],
        &part,
    );
    // Whole through the resolve of the graphics card, a part through a shader.
    for size in [4, 2] {
        let mut to = rgba(&mut recorder, [4, 4], &[0; 64]);
        let target = to.attachment(&mut recorder, 0, 0).unwrap();
        let rect = [0, 0, 4, size];
        copier.blit(
            &mut recorder,
            &color,
            &target,
            rect,
            rect,
            None,
            false,
            COLOR_BUFFER_BIT,
        );
        let got = read(&mut recorder, &mut to, 0, 0);
        // On lavapipe the clear also reached samples of the pixel left of the scissor.
        assert_eq!(got[..4], [255, 51, 0, 255]);
        assert_eq!(got[8..16], [255, 255, 0, 255, 255, 255, 0, 255]);
        assert_eq!(got[63], if size == 4 { 255 } else { 0 });
    }
    // Depth and stencil, seen by copying them on.
    let aspects = DEPTH_BUFFER_BIT | STENCIL_BUFFER_BIT;
    let single = renderbuffer_storage(&mut recorder, 0, DEPTH24_STENCIL8, 4, 4)
        .unwrap()
        .unwrap();
    let rect = [0, 0, 4, 4];
    copier.blit(
        &mut recorder,
        &depth,
        &single,
        rect,
        rect,
        None,
        false,
        aspects,
    );
    let mut moved = Texture::new(TEXTURE_2D);
    moved
        .tex_image(
            &mut recorder,
            TEXTURE_2D,
            0,
            DEPTH_STENCIL,
            [4, 4, 1],
            &nothing(DEPTH_STENCIL, UNSIGNED_INT_24_8),
        )
        .unwrap();
    let target = moved.attachment(&mut recorder, 0, 0).unwrap();
    copier.blit(
        &mut recorder,
        &single,
        &target,
        rect,
        [4, 0, 0, 4],
        None,
        false,
        aspects,
    );
    let got = sample(&mut recorder, &mut moved, &nearest(), [4, 4], FLAT).unwrap();
    near(&got[..1], &[0.25]);
    assert_eq!(
        stencil(&mut recorder, &target)[..4],
        [0xA0, 0xA0, 0xA5, 0xA5]
    );
    // Integers, several targets, one of the wrong type.
    let whole = |recorder: &mut Recorder, format| {
        renderbuffer_storage(recorder, 0, format, 2, 2)
            .unwrap()
            .unwrap()
    };
    let (a, b) = (whole(&mut recorder, RGBA8UI), whole(&mut recorder, RGBA8));
    let value = clear(ClearColor::Uint([1, 2, 3, 400]));
    copier.clear_rect(
        &mut recorder,
        &[None, Some(&a), Some(&b)],
        None,
        [0, 0, 1, 1],
        &value,
    );
    let got = read_pixels(&mut recorder, &a, [0, 0, 2, 1], RGBA_INTEGER, UNSIGNED_INT).unwrap();
    assert_eq!(got[..12], [1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0]);
    assert_eq!(got[16..], [0; 16]);
    let got = read_pixels(&mut recorder, &b, [0, 0, 1, 1], RGBA, UNSIGNED_BYTE).unwrap();
    assert_eq!(got, [0; 4]);
    // In an open pass.
    let targets = Targets {
        colors: [
            Some(b.format.wgpu),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ],
        depth_stencil: None,
        samples: 1,
    };
    let gpu = recorder.gpu().clone();
    recorder.uses(&b.in_use);
    let mut pass = recorder
        .main()
        .begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &b.view,
                depth_slice: None,
                resolve_target: None,
                ops: Default::default(),
            })],
            ..Default::default()
        })
        .forget_lifetime();
    let value = clear(ClearColor::Float([1.0; 4]));
    copier.clear_in_pass(
        &gpu.device,
        &mut pass,
        &targets,
        [2, 2],
        [1, 1, 1, 1],
        &value,
    );
    recorder.pass = Some(pass);
    let got = read_pixels(&mut recorder, &b, [0, 0, 2, 2], RGBA, UNSIGNED_BYTE).unwrap();
    assert_eq!(got, [[0; 12].as_slice(), &[255; 4]].concat());
}

/// The stencil values, by copying that aspect.
fn stencil(recorder: &mut Recorder, from: &Attachment) -> Vec<u8> {
    let gpu = recorder.gpu().clone();
    let [width, height] = from.size;
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 256 * u64::from(height),
        usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    recorder.main().copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &from.texture,
            mip_level: from.mip,
            origin: Default::default(),
            aspect: wgpu::TextureAspect::StencilOnly,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: None,
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    let all = read_buffer(recorder, &buffer, 0, 256 * u64::from(height)).unwrap();
    all.chunks(256)
        .flat_map(|row| row[..width as usize].to_vec())
        .collect()
}

#[test]
fn depth_uploads_in_parts() {
    let mut recorder = recorder();
    let mut texture = Texture::new(TEXTURE_2D);
    texture
        .tex_storage(&mut recorder, 1, DEPTH24_STENCIL8, [4, 4, 1])
        .unwrap();
    let value = (0x0080_0000u32 << 8 | 0x5A).to_le_bytes().repeat(4);
    let data = pixels(DEPTH_STENCIL, UNSIGNED_INT_24_8, &value);
    texture
        .tex_sub_image(&mut recorder, TEXTURE_2D, 0, [1, 1, 0], [2, 2, 1], &data)
        .unwrap();
    let got = sample(&mut recorder, &mut texture, &nearest(), [4, 4], FLAT).unwrap();
    let row: Vec<_> = got[16..32].iter().step_by(4).copied().collect();
    near(&row, &[0.0, 0.5, 0.5, 0.0]);
    let target = texture.attachment(&mut recorder, 0, 0).unwrap();
    assert_eq!(stencil(&mut recorder, &target)[4..8], [0, 0x5A, 0x5A, 0]);
    // Partial 16 bit depth cannot be copied either.
    let mut texture = Texture::new(TEXTURE_2D);
    texture
        .tex_storage(&mut recorder, 1, DEPTH_COMPONENT16, [4, 1, 1])
        .unwrap();
    let data = pixels(DEPTH_COMPONENT, UNSIGNED_SHORT, &[0xFF; 2]);
    texture
        .tex_sub_image(&mut recorder, TEXTURE_2D, 0, [2, 0, 0], [1, 1, 1], &data)
        .unwrap();
    let got = sample(&mut recorder, &mut texture, &nearest(), [4, 1], FLAT).unwrap();
    near(&[got[4], got[8]], &[0.0, 1.0]);
}

#[test]
fn copies_from_attachments() {
    for mut recorder in [recorder(), poor_recorder()] {
        let data = [255, 51, 0, 102].repeat(16);
        let mut from = rgba(&mut recorder, [4, 4], &data);
        let source = from.attachment(&mut recorder, 0, 0).unwrap();
        for (internal, want) in [
            (RGBA, [1.0, 0.2, 0.0, 0.4]),
            (RGB, [1.0, 0.2, 0.0, 1.0]),
            (ALPHA, [0.0, 0.0, 0.0, 0.4]),
            (LUMINANCE, [1.0, 1.0, 1.0, 1.0]),
            (LUMINANCE_ALPHA, [1.0, 1.0, 1.0, 0.4]),
            (R8, [1.0, 0.0, 0.0, 1.0]),
        ] {
            let mut to = Texture::new(TEXTURE_2D);
            to.copy_tex_image(
                &mut recorder,
                TEXTURE_2D,
                0,
                internal,
                &source,
                [2, 0, 4, 4],
            )
            .unwrap();
            let got = sample(&mut recorder, &mut to, &nearest(), [4, 4], FLAT).unwrap();
            near(&got[..4], &want);
            // This was outside.
            near(&got[12..15], &[0.0; 3]);
        }
        // From itself, to a slice of a volume, and from one.
        from.copy_tex_image(&mut recorder, TEXTURE_2D, 0, RGBA, &source, [0, 0, 4, 4])
            .unwrap();
        assert_eq!(read(&mut recorder, &mut from, 0, 0), data);
        let mut volume = Texture::new(TEXTURE_3D);
        volume
            .tex_storage(&mut recorder, 1, RGB8, [4, 4, 3])
            .unwrap();
        volume
            .copy_tex_sub_image(
                &mut recorder,
                TEXTURE_3D,
                0,
                [1, 0, 2],
                &source,
                [0, 0, 2, 2],
            )
            .unwrap();
        assert_eq!(
            read(&mut recorder, &mut volume, 0, 2)[4..8],
            [255, 51, 0, 255]
        );
        assert_eq!(read(&mut recorder, &mut volume, 0, 1)[4..7], [0, 0, 0]);
        let slice = volume.attachment(&mut recorder, 0, 2).unwrap();
        from.copy_tex_image(&mut recorder, TEXTURE_2D, 0, RGBA4, &slice, [1, 0, 1, 1])
            .unwrap();
        assert_eq!(read(&mut recorder, &mut from, 0, 0), [255, 51, 0, 255]);
        let integers =
            from.copy_tex_image(&mut recorder, TEXTURE_2D, 0, RGBA8UI, &slice, [0, 0, 1, 1]);
        assert_eq!(integers, Err(INVALID_OPERATION));
    }
}

#[test]
fn compressed() {
    let mut recorder = recorder();
    const DXT1: u32 = COMPRESSED_RGB_S3TC_DXT1_EXT;
    if Format::new(DXT1, recorder.gpu()).is_none() {
        return;
    }
    // One colour for the whole block: red.
    let block = [0x00, 0xF8, 0x00, 0xF8, 0, 0, 0, 0];
    let mut texture = Texture::new(TEXTURE_2D);
    for (level, size) in [8u32, 4, 2, 1].into_iter().enumerate() {
        let blocks = (size.div_ceil(4) * size.div_ceil(4)) as usize;
        texture
            .compressed_tex_image(
                &mut recorder,
                TEXTURE_2D,
                level as u32,
                DXT1,
                [size, size, 1],
                Data::Bytes(&block.repeat(blocks)),
            )
            .unwrap();
    }
    let sampler = SamplerState::default();
    for level in 0..4 {
        let lookup = format!("textureSampleLevel(t, s, uv, {level}.0)");
        let got = sample(&mut recorder, &mut texture, &sampler, [2, 2], &lookup).unwrap();
        near(&got[..4], &[1.0, 0.0, 0.0, 1.0]);
    }
    let mut sub = |offset, size, data: &[u8]| {
        texture.compressed_tex_sub_image(
            &mut recorder,
            TEXTURE_2D,
            0,
            offset,
            size,
            Data::Bytes(data),
        )
    };
    assert_eq!(sub([4, 4, 0], [4, 4, 1], &block), Ok(()));
    assert_eq!(sub([2, 4, 0], [4, 4, 1], &block), Err(INVALID_OPERATION));
    assert_eq!(sub([4, 4, 0], [4, 4, 1], &block[1..]), Err(INVALID_VALUE));
    // Sides that are not made of whole blocks.
    let mut texture = Texture::new(TEXTURE_2D);
    texture
        .compressed_tex_image(
            &mut recorder,
            TEXTURE_2D,
            0,
            DXT1,
            [5, 3, 1],
            Data::Bytes(&block.repeat(2)),
        )
        .unwrap();
    assert!(sample(&mut recorder, &mut texture, &nearest(), [1, 1], FLAT).is_some());
}

#[test]
fn buffers() {
    for mut recorder in [recorder(), poor_recorder()] {
        let gpu = recorder.gpu().clone();
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 256,
            usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let in_use = Use::default();
        let data = noise(256);
        recorder.write_buffer(&buffer, &in_use, 0, &data);
        // Straight, unaligned, converted.
        for (offset, format, size) in [(16, RGBA, 4), (3, RGBA, 4), (8, RGB, 3)] {
            let mut texture = Texture::new(TEXTURE_2D);
            let source = Pixels {
                data: Data::Buffer {
                    buffer: &buffer,
                    in_use: &in_use,
                    offset,
                },
                ..pixels(format, UNSIGNED_BYTE, &[])
            };
            texture
                .tex_image(&mut recorder, TEXTURE_2D, 0, format, [3, 2, 1], &source)
                .unwrap();
            let got = read(&mut recorder, &mut texture, 0, 0);
            for (at, got) in got.chunks(4).enumerate() {
                assert_eq!(got[..size], data[offset as usize + at * size..][..size]);
            }
            let too_large =
                texture.tex_image(&mut recorder, TEXTURE_2D, 0, format, [30, 30, 1], &source);
            assert_eq!(too_large, Err(INVALID_OPERATION));
        }
        let picture = noise(3 * 2 * 4);
        let mut texture = rgba(&mut recorder, [3, 2], &picture);
        let from = texture.attachment(&mut recorder, 0, 0).unwrap();
        let mut want = data.clone();
        for (offset, row) in [(4u64, 12u32), (33, 13), (100, 16)] {
            read_pixels_to_buffer(
                &mut recorder,
                &from,
                [0, 0, 3, 2],
                RGBA,
                UNSIGNED_BYTE,
                &buffer,
                &in_use,
                offset,
                row,
            )
            .unwrap();
            for y in 0..2 {
                let start = offset as usize + y * row as usize;
                want[start..start + 12].copy_from_slice(&picture[y * 12..][..12]);
            }
        }
        assert_eq!(read_buffer(&mut recorder, &buffer, 0, 256).unwrap(), want);
        let outside = read_pixels_to_buffer(
            &mut recorder,
            &from,
            [0, 0, 3, 2],
            RGBA,
            UNSIGNED_BYTE,
            &buffer,
            &in_use,
            240,
            12,
        );
        assert_eq!(outside, Err(INVALID_OPERATION));
        assert_eq!(read_buffer(&mut recorder, &buffer, 250, 7), None);
    }
}

#[test]
fn blanks_and_samplers() {
    let mut recorder = recorder();
    let mut blanks = Blanks::default();
    use wgpu::{TextureSampleType as T, TextureViewDimension as D};
    for dimension in [D::D2, D::Cube, D::D3, D::D2Array] {
        for sample_type in [T::Float { filterable: true }, T::Sint, T::Uint, T::Depth] {
            if sample_type == T::Depth && dimension == D::D3 {
                continue;
            }
            let first = blanks.get(&mut recorder, dimension, sample_type).id;
            assert_eq!(blanks.get(&mut recorder, dimension, sample_type).id, first);
        }
    }
    let mut samplers = SamplerCache::default();
    let device = &recorder.gpu().device;
    let mut state = SamplerState {
        min_lod: f32::NAN,
        max_lod: f32::NEG_INFINITY,
        anisotropy: 1e9,
        min_filter: LINEAR_MIPMAP_LINEAR,
        ..Default::default()
    };
    let float = T::Float { filterable: true };
    let first = samplers.get(device, &state, float).1;
    assert_eq!(samplers.get(device, &state, float).1, first);
    state.set_i32(TEXTURE_WRAP_S, CLAMP_TO_EDGE as i32).unwrap();
    assert_ne!(samplers.get(device, &state, float).1, first);
    samplers.get(device, &state, T::Depth);
    samplers.get(device, &state, T::Uint);
    assert_eq!(state.set_i32(TEXTURE_WRAP_S, 1), Err(INVALID_ENUM));
    assert_eq!(
        state.set_f32(TEXTURE_MAX_ANISOTROPY_EXT, 0.5),
        Err(INVALID_VALUE)
    );
    assert_eq!(state.get_i32(TEXTURE_COMPARE_FUNC), Some(LEQUAL as i32));
    // More than most devices have at once.
    let first = samplers.get(device, &SamplerState::default(), float).1;
    for lod in 1..5000 {
        state.max_lod = lod as f32;
        samplers.get(device, &state, float);
    }
    let again = samplers.get(device, &SamplerState::default(), float).1;
    assert_ne!(again, first, "nothing was let go");
    // The names that have no constants in glow.
    assert_eq!([ALPHA8, LUMINANCE8], [0x803C, 0x8040]);
}

/// Prints how fast uploads are: cargo test --release upload_speed -- --ignored --nocapture
#[test]
#[ignore]
fn upload_speed() {
    let mut recorder = recorder();
    let bytes = noise(2048 * 2048 * 16);
    for (name, internal, format, ty, size) in [
        ("RGBA8", RGBA8, RGBA, UNSIGNED_BYTE, 4),
        ("RGB8", RGB8, RGB, UNSIGNED_BYTE, 3),
        ("R8", R8, RED, UNSIGNED_BYTE, 1),
        ("RGB565", RGB565, RGB, UNSIGNED_SHORT_5_6_5, 2),
        ("RGBA16F", RGBA16F, RGBA, HALF_FLOAT, 8),
        ("RGBA16F from floats", RGBA16F, RGBA, FLOAT, 16),
        ("RGB9_E5 from floats", RGB9_E5, RGB, FLOAT, 12),
    ] {
        let data = pixels(format, ty, &bytes);
        let mut texture = Texture::new(TEXTURE_2D);
        texture
            .tex_storage(&mut recorder, 1, internal, [2048, 2048, 1])
            .unwrap();
        for round in 0..3 {
            let start = std::time::Instant::now();
            texture
                .tex_sub_image(&mut recorder, TEXTURE_2D, 0, [0; 3], [2048, 2048, 1], &data)
                .unwrap();
            let time = start.elapsed();
            recorder.finish();
            let mega = (2048 * 2048 * size) as f64 / 1e6;
            println!("{name} {round}: {:.0} MB/s", mega / time.as_secs_f64());
        }
    }
}
