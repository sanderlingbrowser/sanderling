//! Does what WebGPU needs of the driver in a process that is locked in, as the browser's processes
//! with WebGPU are: it translates shaders, computes, draws with them, and reads the results. Small,
//! so that a fault of the sandbox is found without building the browser.

use std::time::{Duration, Instant};
use std::{env, fs, thread};

const INSIDE: &str = "SANDERLING_TEST_INSIDE";

const SHADER: &str = "
    @group(0) @binding(0) var<storage, read_write> data: array<u32>;
    @compute @workgroup_size(4) fn compute(@builtin(global_invocation_id) id: vec3u) {
        data[id.x] = data[id.x] * data[id.x];
    }
    @vertex fn corner(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
        return vec4f(f32(i & 1) * 4.0 - 1.0, f32(i >> 1) * 4.0 - 1.0, 0.0, 1.0);
    }
    @fragment fn color() -> @location(0) vec4f { return vec4f(1.0, 0.5, 0.0, 1.0); }";

fn device() -> (wgpu::Device, wgpu::Queue) {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = sanderling_picture::BACKEND;
    // With the shaders by which wgpu checks what pages let the card read, as for pages.
    descriptor.flags = wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL
        | wgpu::InstanceFlags::AUTOMATIC_TIMESTAMP_NORMALIZATION
        | wgpu::InstanceFlags::STRICT_WEBGPU_COMPLIANCE;
    let instance = wgpu::Instance::new(descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    eprintln!("{:?}", adapter.get_info());
    let wanted = adapter.features() & wgpu::Features::all_webgpu_mask();
    eprintln!("{wanted:?}");
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: wanted,
        ..Default::default()
    }))
    .unwrap()
}

fn read(device: &wgpu::Device, buffer: &wgpu::Buffer) -> Vec<u8> {
    buffer.map_async(wgpu::MapMode::Read, .., |result| result.unwrap());
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    buffer.get_mapped_range(..).unwrap().to_vec()
}

fn work() {
    use wgpu::BufferUsages as Usage;

    let (device, queue) = device();
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(SHADER.into()),
    });
    let buffer = |size, usage| {
        let descriptor = wgpu::BufferDescriptor { label: None, size, usage, mapped_at_creation: false };
        device.create_buffer(&descriptor)
    };
    let data = buffer(16, Usage::STORAGE | Usage::COPY_DST | Usage::COPY_SRC);
    let numbers: Vec<u8> = [1_u32, 2, 3, 400].into_iter().flat_map(u32::to_le_bytes).collect();
    queue.write_buffer(&data, 0, &numbers);
    let groups = buffer(12, Usage::INDIRECT | Usage::COPY_DST);
    queue.write_buffer(&groups, 0, &[1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0]);
    let compute = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: None,
        layout: None,
        module: &shader,
        entry_point: Some("compute"),
        compilation_options: Default::default(),
        cache: None,
    });
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &compute.get_bind_group_layout(0),
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: data.as_entire_binding() }],
    });
    let format = wgpu::TextureFormat::Bgra8Unorm;
    let size = wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 };
    let picture = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        texture_binding_view_dimension: None,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let draw = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: None,
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("corner"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("color"),
            compilation_options: Default::default(),
            targets: &[Some(format.into())],
        }),
        multiview_mask: None,
        cache: None,
    });
    let numbers = buffer(16, Usage::MAP_READ | Usage::COPY_DST);
    let pixels = buffer(64 * 256, Usage::MAP_READ | Usage::COPY_DST);
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&compute);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups_indirect(&groups, 0);
    }
    {
        let view = picture.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: Default::default(),
            })],
            ..Default::default()
        });
        pass.set_pipeline(&draw);
        pass.draw(0..3, 0..1);
    }
    encoder.copy_buffer_to_buffer(&data, 0, &numbers, 0, 16);
    encoder.copy_texture_to_buffer(
        picture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &pixels,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: None,
            },
        },
        size,
    );
    queue.submit([encoder.finish()]);
    let numbers: Vec<u32> = read(&device, &numbers)
        .chunks_exact(4)
        .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()))
        .collect();
    assert_eq!(numbers, [1, 4, 9, 160_000]);
    eprintln!("COMPUTED");
    let pixels = read(&device, &pixels);
    let middle = &pixels[32 * 256 + 32 * 4..][..4];
    assert!(matches!(middle, [0, 127 | 128, 255, 255]), "{middle:?}");
    eprintln!("DRAWN");
}

/// Does nothing unless the other test has started it.
#[test]
fn inside() {
    if env::var_os(INSIDE).is_none() {
        return;
    }
    #[cfg(unix)]
    if env::var_os("SANDERLING_TEST_OPEN").is_none() {
        sanderling_sandbox::confine(sanderling_sandbox::Kind::Graphics).unwrap();
    }
    work();
}

#[test]
fn computes_and_draws_when_locked_in() {
    if env::var_os(INSIDE).is_some() {
        return;
    }
    let report = env::temp_dir().join(format!("sanderling-webgpu-{}", std::process::id()));
    // SAFETY: the other test does not read it, and nothing else runs.
    unsafe { env::set_var("SANDERLING_PAGE_ERRORS", &report) };
    let program = env::current_exe().unwrap();
    let arguments = ["inside", "--exact", "--test-threads=1", "--nocapture"];
    let mut variables = vec![(INSIDE.into(), "1".into()), ("RUST_BACKTRACE".into(), "1".into())];
    // To compare with, when it does not work.
    if let Some(value) = env::var_os("SANDERLING_TEST_OPEN") {
        variables.push(("SANDERLING_TEST_OPEN".into(), value));
    }
    let output = sanderling_sandbox::error_output();
    #[cfg(windows)]
    for (file, error) in sanderling_sandbox::open_vulkan_drivers() {
        println!("{}: {error}", file.display());
    }
    #[cfg(windows)]
    let _child = sanderling_sandbox::spawn(
        &program,
        &arguments,
        &variables,
        &[],
        output,
        sanderling_sandbox::Policy::for_graphics(),
        |_| Ok(()),
    )
    .unwrap();
    #[cfg(target_os = "macos")]
    let _child = sanderling_sandbox::spawn(&program, &arguments, &variables, output).unwrap();
    #[cfg(target_os = "linux")]
    let mut child = std::process::Command::new(&program)
        .args(arguments)
        .envs::<_, std::ffi::OsString, std::ffi::OsString>(variables)
        .stderr(output.unwrap().try_clone_to_owned().unwrap())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(60);
    let text = loop {
        let text = fs::read(&report).unwrap_or_default();
        let text = String::from_utf8_lossy(&text).into_owned();
        if text.contains("DRAWN") || text.contains("panicked") || Instant::now() > deadline {
            break text;
        }
        thread::sleep(Duration::from_millis(50));
    };
    println!("{text}");
    #[cfg(target_os = "linux")]
    child.wait().unwrap();
    let _ = fs::remove_file(&report);
    assert!(text.contains("COMPUTED") && text.contains("DRAWN"));
}
