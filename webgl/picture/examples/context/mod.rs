//! What the tests have in common: OpenGL contexts, a drawing thread and a painter that checks
//! what it gets.

#[cfg_attr(all(unix, not(target_os = "macos")), path = "egl.rs")]
#[cfg_attr(target_os = "macos", path = "cgl.rs")]
#[cfg_attr(windows, path = "wgl.rs")]
mod platform;

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use glow::HasContext;
pub use platform::Context;
use sanderling_picture::{BACKEND, Chain, Exporter, Front, Importer, RECTANGLES};

pub struct Gpu {
    #[allow(dead_code)]
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

impl Gpu {
    pub fn new() -> Result<Self, String> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = BACKEND;
        let instance = wgpu::Instance::new(descriptor);
        let options = wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        };
        let adapter = pollster::block_on(instance.request_adapter(&options))
            .map_err(|error| error.to_string())?;
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))
            .map_err(|error| error.to_string())?;
        Ok(Self {
            adapter,
            device,
            queue,
        })
    }

    pub fn exporter(&self) -> Exporter {
        Exporter::new(&self.device, &self.queue)
    }
}

/// Colours that tell the place, and the number of the frame.
const SHADER: &str = "
    @group(0) @binding(0) var<uniform> frame: vec4<u32>;
    @vertex fn vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
        return vec4(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
    }
    @fragment fn fragment(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
        let place = vec2<u32>(at.xy);
        let colour = vec4(place.x, place.y, frame.x, frame.x >> 8u) & vec4(255u);
        return vec4<f32>(colour) / 255.0;
    }";

struct Drawing {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    frame: wgpu::Buffer,
    bindings: wgpu::BindGroup,
}

impl Drawing {
    fn new(gpu: &Gpu) -> Self {
        let device = gpu.device.clone();
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: None,
            layout: None,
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
                targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let frame = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: frame.as_entire_binding(),
            }],
        });
        Self {
            queue: gpu.queue.clone(),
            device,
            pipeline,
            frame,
            bindings,
        }
    }

    /// Draws straight into the picture, or somewhere else first if `detour` is set.
    fn draw(&self, picture: &wgpu::Texture, frame: u32, detour: bool) {
        let elsewhere = detour.then(|| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: picture.size(),
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: picture.format(),
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
                texture_binding_view_dimension: None,
            })
        });
        let target = elsewhere.as_ref().unwrap_or(picture);
        let mut bytes = [0; 16];
        bytes[..4].copy_from_slice(&frame.to_ne_bytes());
        self.queue.write_buffer(&self.frame, 0, &bytes);
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.create_view(&Default::default()),
                    depth_slice: None,
                    resolve_target: None,
                    ops: Default::default(),
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bindings, &[]);
            pass.draw(0..3, 0..1);
        }
        if detour {
            encoder.copy_texture_to_texture(
                target.as_image_copy(),
                picture.as_image_copy(),
                picture.size(),
            );
        }
        self.queue.submit([encoder.finish()]);
    }
}

/// The painter's side: looks at what the importer gives it.
pub struct Painter {
    pub importer: Importer,
    pub gl: Arc<glow::Context>,
    framebuffers: [glow::NativeFramebuffer; 2],
    screen: Option<(glow::NativeTexture, [i32; 2])>,
    /// Reads rectangles through a sampler, as WebRender does.
    sampling: Option<glow::NativeProgram>,
    // Last, because the others need it until they are gone.
    _context: Context,
}

impl Painter {
    pub fn new() -> Result<Self, String> {
        let context = Context::new()?;
        unsafe {
            let gl = glow::Context::from_loader_function(|name| context.load(name));
            let gl = Arc::new(gl);
            Ok(Self {
                importer: Importer::new(gl.clone(), &|name| context.load(name)),
                framebuffers: [gl.create_framebuffer()?, gl.create_framebuffer()?],
                screen: None,
                sampling: RECTANGLES.then(|| sampling(&gl)).transpose()?,
                gl,
                _context: context,
            })
        }
    }

    /// Paints the newest picture and checks it. Returns the number and size of its frame, and how
    /// long `lock` and `unlock` took.
    pub fn paint(&mut self, front: &Front) -> Result<Option<(u32, [i32; 2], Duration)>, String> {
        let gl = self.gl.clone();
        let gl = &*gl;
        unsafe {
            // Something that must still be bound afterwards.
            let bound = *self.screen.get_or_insert((gl.create_texture()?, [0; 2]));
            gl.bind_texture(glow::TEXTURE_2D, Some(bound.0));
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 7);

            let start = Instant::now();
            let Some((texture, size)) = self.importer.lock(front) else {
                return Ok(None);
            };
            let mut time = start.elapsed();
            if gl.get_parameter_texture(glow::TEXTURE_BINDING_2D) != Some(bound.0)
                || gl.get_parameter_i32(glow::UNPACK_ROW_LENGTH) != 7
            {
                return Err("lock changed the state of OpenGL".into());
            }
            let [width, height] = size;
            if bound.1 != size {
                let (rgba, none) = (glow::RGBA, glow::PixelUnpackData::Slice(None));
                let (target, internal) = (glow::TEXTURE_2D, glow::RGBA8 as i32);
                let kind = glow::UNSIGNED_BYTE;
                gl.tex_image_2d(target, 0, internal, width, height, 0, rgba, kind, none);
                self.screen = Some((bound.0, size));
            }
            let (source, target) = (glow::READ_FRAMEBUFFER, glow::DRAW_FRAMEBUFFER);
            let source = (source, self.framebuffers[0], texture);
            let screen = (target, self.framebuffers[1], bound.0);
            for (target, framebuffer, texture) in
                [source, screen].into_iter().skip(usize::from(RECTANGLES))
            {
                gl.bind_framebuffer(target, Some(framebuffer));
                let attachment = glow::COLOR_ATTACHMENT0;
                gl.framebuffer_texture_2d(target, attachment, glow::TEXTURE_2D, Some(texture), 0);
                let status = gl.check_framebuffer_status(target);
                if status != glow::FRAMEBUFFER_COMPLETE {
                    return Err(format!("framebuffer status {status:#x}"));
                }
            }
            if let Some(program) = self.sampling {
                gl.use_program(Some(program));
                gl.viewport(0, 0, width, height);
                gl.bind_texture(glow::TEXTURE_RECTANGLE, Some(texture));
                let vertices = gl.create_vertex_array()?;
                gl.bind_vertex_array(Some(vertices));
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                gl.delete_vertex_array(vertices);
                gl.bind_texture(glow::TEXTURE_RECTANGLE, None);
            } else {
                let (colour, nearest) = (glow::COLOR_BUFFER_BIT, glow::NEAREST);
                gl.blit_framebuffer(0, 0, width, height, 0, 0, width, height, colour, nearest);
            }

            // From here on the picture may be drawn into, though OpenGL has only just been told
            // to read it. What it reads must not change.
            let start = Instant::now();
            self.importer.unlock(front);
            time += start.elapsed();

            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.framebuffers[1]));
            let frame = check(gl, size)?;
            match gl.get_error() {
                glow::NO_ERROR => Ok(Some((frame, size, time))),
                error => Err(format!("OpenGL error {error:#x}")),
            }
        }
    }
}

/// Draws the bound rectangle, pixel by pixel.
unsafe fn sampling(gl: &glow::Context) -> Result<glow::NativeProgram, String> {
    let vertex = "#version 150
        void main() {
            gl_Position = vec4(gl_VertexID % 2 * 4 - 1, gl_VertexID / 2 * 4 - 1, 0.0, 1.0);
        }";
    let fragment = "#version 150
        uniform sampler2DRect picture;
        out vec4 colour;
        void main() { colour = texture(picture, gl_FragCoord.xy); }";
    unsafe {
        let program = gl.create_program()?;
        for (kind, source) in [
            (glow::VERTEX_SHADER, vertex),
            (glow::FRAGMENT_SHADER, fragment),
        ] {
            let shader = gl.create_shader(kind)?;
            gl.shader_source(shader, source);
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                return Err(gl.get_shader_info_log(shader));
            }
            gl.attach_shader(program, shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(gl.get_program_info_log(program));
        }
        Ok(program)
    }
}

/// Checks the pixels in the corners and in the middle. All must be from the same frame.
unsafe fn check(gl: &glow::Context, [width, height]: [i32; 2]) -> Result<u32, String> {
    let [w, h] = [width.min(64), height.min(64)];
    let mut frame = None;
    for (left, bottom) in [
        (0, 0),
        (width - w, 0),
        (0, height - h),
        (width - w, height - h),
        ((width - w) / 2, (height - h) / 2),
    ] {
        let mut pixels = vec![0; (w * h * 4) as usize];
        let into = glow::PixelPackData::Slice(Some(&mut pixels));
        unsafe { gl.read_pixels(left, bottom, w, h, glow::RGBA, glow::UNSIGNED_BYTE, into) };
        for (index, pixel) in (0..).zip(pixels.as_chunks::<4>().0) {
            let (x, y) = (left + index % w, bottom + index / w);
            let number = u32::from(pixel[2]) | u32::from(pixel[3]) << 8;
            if [i32::from(pixel[0]), i32::from(pixel[1])] != [x & 255, y & 255]
                || *frame.get_or_insert(number) != number
            {
                return Err(format!(
                    "wrong pixel {pixel:?} at {x},{y} of {width}x{height}, frame {frame:?}"
                ));
            }
        }
    }
    frame.ok_or("empty picture".into())
}

pub struct Plan {
    pub frames: u32,
    /// The size of each frame.
    pub size: fn(u32) -> [u32; 2],
    /// The painter shows every picture before the next one is drawn. Otherwise both run freely.
    pub in_turn: bool,
    /// Before this frame, sharing stops.
    pub give_up_at: Option<u32>,
}

#[derive(Default)]
pub struct Outcome {
    /// `next` and `publish`, with the drawing itself.
    pub draw: Vec<Duration>,
    /// `lock` and `unlock`, for new pictures.
    pub paint: Vec<Duration>,
    pub copied: bool,
}

/// Draws on one thread and paints on this one.
pub fn run(
    gpu: &Gpu,
    exporter: &Exporter,
    painter: &mut Painter,
    plan: Plan,
) -> Result<Outcome, String> {
    let mut chain = Chain::new(exporter);
    let front = chain.front();
    let (published, news) = mpsc::channel();
    let (painted, answers) = mpsc::channel();
    let mut outcome = Outcome::default();
    let Plan { frames, size, .. } = plan;
    std::thread::scope(|scope| {
        let drawing = scope.spawn(move || {
            let drawing = Drawing::new(gpu);
            let mut times = Vec::new();
            for frame in 1..=frames {
                if plan.give_up_at == Some(frame) {
                    exporter.use_copies();
                }
                let start = Instant::now();
                let picture = chain.next(size(frame)).ok_or("no picture to draw into")?;
                drawing.draw(&picture, frame, frame % 2 == 0);
                chain.publish();
                times.push(start.elapsed());
                let _ = published.send(frame);
                if plan.in_turn && answers.recv().is_err() {
                    break;
                }
            }
            Ok::<_, String>(times)
        });
        let mut last = 0;
        while last < frames {
            if plan.in_turn {
                match news.recv_timeout(Duration::from_secs(20)) {
                    Ok(_) => {}
                    Err(_) => return Err("the drawing thread stopped".to_owned()),
                }
            } else if drawing.is_finished() {
                last = last.max(frames - 1);
            }
            let Some((frame, seen, time)) = painter.paint(&front)? else {
                std::thread::yield_now();
                continue;
            };
            if frame < last || plan.in_turn && frame != last + 1 {
                return Err(format!("frame {frame} came after frame {last}"));
            }
            if seen.map(|side| side as u32) != size(frame) {
                return Err(format!("frame {frame} has the wrong size, {seen:?}"));
            }
            if frame != last {
                outcome.paint.push(time);
            }
            last = frame;
            // Without a new picture the same one has to come back.
            if frame % 16 == 0 && plan.in_turn {
                match painter.paint(&front)? {
                    Some((again, ..)) if again == frame => {}
                    _ => return Err("the same picture did not come again".into()),
                }
            }
            let _ = painted.send(());
        }
        drop(painted);
        outcome.draw = drawing
            .join()
            .map_err(|_| "the drawing thread panicked")??;
        Ok(())
    })?;
    outcome.copied = exporter.copies();
    Ok(outcome)
}

/// Draws one frame on this thread.
#[allow(dead_code)]
pub fn draw_one(gpu: &Gpu, chain: &mut Chain, size: [u32; 2], frame: u32) {
    let picture = chain.next(size).expect("no picture");
    Drawing::new(gpu).draw(&picture, frame, false);
    chain.publish();
}
