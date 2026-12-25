//! Draws small pictures and reads them back. Needs a Vulkan driver; a software one will do.

use std::rc::Rc;

use glow::*;
use sanderling_webgl::gpu::Helpers;
use sanderling_webgl::{Context, ContextOptions, Gpu};

const SIZE: i32 = 32;

const OPTIONS: ContextOptions = ContextOptions {
    webgl2: true,
    size: [SIZE as u32; 2],
    alpha: true,
    depth: true,
    stencil: true,
    antialias: false,
    preserve_drawing_buffer: false,
};

fn context(change: impl FnOnce(&mut ContextOptions)) -> Context {
    let mut options = OPTIONS;
    change(&mut options);
    context_on(&gpu(), options)
}

fn gpu() -> Rc<Gpu> {
    Gpu::new().expect("no Vulkan driver")
}

fn context_on(gpu: &Rc<Gpu>, options: ContextOptions) -> Context {
    Context::new(gpu, options).expect("no context")
}

fn program(gl: &Context, vertex: &str, fragment: &str) -> NativeProgram {
    let program = gl.create_program().unwrap();
    link(gl, program, vertex, fragment);
    gl.use_program(Some(program));
    program
}

fn link(gl: &Context, program: NativeProgram, vertex: &str, fragment: &str) {
    for (ty, source) in [(VERTEX_SHADER, vertex), (FRAGMENT_SHADER, fragment)] {
        let shader = gl.create_shader(ty).unwrap();
        gl.shader_source(shader, &format!("#version 300 es\n{source}"));
        gl.compile_shader(shader);
        assert!(
            gl.get_shader_compile_status(shader),
            "{}",
            gl.get_shader_info_log(shader)
        );
        gl.attach_shader(program, shader);
    }
    gl.link_program(program);
    assert!(
        gl.get_program_link_status(program),
        "{}",
        gl.get_program_info_log(program)
    );
}

fn floats(gl: &Context, index: u32, size: i32, data: &[f32]) -> NativeBuffer {
    let buffer = gl.create_buffer().unwrap();
    gl.bind_buffer(ARRAY_BUFFER, Some(buffer));
    gl.buffer_data_u8_slice(ARRAY_BUFFER, bytemuck::cast_slice(data), STATIC_DRAW);
    gl.enable_vertex_attrib_array(index);
    gl.vertex_attrib_pointer_f32(index, size, FLOAT, false, 0, 0);
    buffer
}

fn pixel(gl: &Context, x: i32, y: i32) -> [u8; 4] {
    let mut pixel = [9; 4];
    let to = PixelPackData::Slice(Some(&mut pixel));
    gl.read_pixels(x, y, 1, 1, RGBA, UNSIGNED_BYTE, to);
    assert_eq!(gl.get_error(), NO_ERROR);
    pixel
}

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const NOTHING: [u8; 4] = [0; 4];

const FLAT: &str = "layout(location = 0) in vec2 at;
    uniform vec4 place;
    void main() { gl_Position = vec4(at * place.xy + place.zw, 0.0, 1.0); }";
const COLORED: &str = "precision highp float;
    uniform vec4 color;
    out vec4 result;
    void main() { result = color; }";
const SAMPLED: &str = "precision highp float;
    uniform sampler2D image;
    out vec4 result;
    void main() { result = texture(image, vec2(0.5)); }";

/// Covers everything with one triangle.
const ALL: [f32; 6] = [-1., -1., 3., -1., -1., 3.];

fn uniform4(gl: &Context, program: NativeProgram, name: &str, value: [f32; 4]) {
    let location = gl.get_uniform_location(program, name);
    assert!(location.is_some(), "no {name}");
    let [x, y, z, w] = value;
    gl.uniform_4_f32(location.as_ref(), x, y, z, w);
}

#[test]
fn clears() {
    let gl = context(|_| {});
    assert_eq!(pixel(&gl, 0, 0), NOTHING);
    gl.clear_color(1., 0., 0., 1.);
    gl.clear(COLOR_BUFFER_BIT);
    assert_eq!(pixel(&gl, 0, 0), RED);
    gl.enable(SCISSOR_TEST);
    gl.scissor(0, 0, 4, 4);
    gl.clear_color(0., 1., 0., 1.);
    gl.clear(COLOR_BUFFER_BIT);
    assert_eq!(pixel(&gl, 3, 3), GREEN);
    assert_eq!(pixel(&gl, 4, 3), RED);
    assert_eq!(pixel(&gl, 3, 4), RED);
    gl.disable(SCISSOR_TEST);
    gl.color_mask(false, false, true, false);
    gl.clear_color(1., 1., 1., 1.);
    gl.clear(COLOR_BUFFER_BIT);
    assert_eq!(pixel(&gl, 8, 8), [255, 0, 255, 255]);
    // The canvas starts anew after it was shown.
    gl.present().expect("no picture").wait();
    assert_eq!(pixel(&gl, 0, 0), NOTHING);
}

#[test]
fn canvas_without_alpha_is_opaque() {
    let gl = context(|options| options.alpha = false);
    assert_eq!(pixel(&gl, 0, 0), [0, 0, 0, 255]);
    gl.clear_color(1., 0., 0., 0.);
    gl.clear(COLOR_BUFFER_BIT);
    assert_eq!(pixel(&gl, 0, 0), RED);
}

/// A triangle in the lower left half, for all kinds of draws.
#[test]
fn triangles() {
    for antialias in [false, true] {
        let gl = context(|options| options.antialias = antialias);
        let program = program(&gl, FLAT, COLORED);
        uniform4(&gl, program, "place", [1., 1., 0., 0.]);
        uniform4(&gl, program, "color", [1., 0., 0., 1.]);
        floats(&gl, 0, 2, &[-1., -1., 1., -1., -1., 1.]);
        gl.draw_arrays(TRIANGLES, 0, 3);
        assert_eq!(pixel(&gl, 1, 1), RED, "antialias {antialias}");
        assert_eq!(pixel(&gl, 30, 30), NOTHING);
        assert_eq!(pixel(&gl, 1, 28), RED);

        // It turns left, so culling leaves it.
        gl.clear(COLOR_BUFFER_BIT);
        gl.enable(CULL_FACE);
        gl.draw_arrays(TRIANGLES, 0, 3);
        assert_eq!(pixel(&gl, 1, 1), RED);
        gl.clear(COLOR_BUFFER_BIT);
        gl.front_face(CW);
        gl.draw_arrays(TRIANGLES, 0, 3);
        assert_eq!(pixel(&gl, 1, 1), NOTHING);
        gl.disable(CULL_FACE);

        // Indices of all types.
        let elements = gl.create_buffer().unwrap();
        gl.bind_buffer(ELEMENT_ARRAY_BUFFER, Some(elements));
        let indices: [(u32, Vec<u8>); 3] = [
            (UNSIGNED_BYTE, vec![0, 1, 2]),
            (UNSIGNED_SHORT, bytemuck::cast_slice(&[0u16, 1, 2]).to_vec()),
            (UNSIGNED_INT, bytemuck::cast_slice(&[0u32, 1, 2]).to_vec()),
        ];
        for (ty, data) in indices {
            gl.clear(COLOR_BUFFER_BIT);
            gl.buffer_data_u8_slice(ELEMENT_ARRAY_BUFFER, &data, STATIC_DRAW);
            gl.draw_elements(TRIANGLES, 3, ty, 0);
            assert_eq!(pixel(&gl, 1, 1), RED, "type {ty:#x}");
            assert_eq!(pixel(&gl, 30, 30), NOTHING);
        }
        gl.draw_elements(TRIANGLES, 6, UNSIGNED_INT, 0);
        assert_eq!(gl.get_error(), INVALID_OPERATION);
        gl.draw_arrays(TRIANGLES, 1, 3);
        assert_eq!(gl.get_error(), INVALID_OPERATION);
    }
}

/// Pipelines of programs that nothing was drawn with yet are prepared on other threads.
#[test]
fn prepared_programs() {
    let mut gpu = gpu();
    Rc::get_mut(&mut gpu).unwrap().helpers = Helpers::start();
    let gl = context_on(&gpu, OPTIONS);
    let programs: Vec<_> = [RED, GREEN, BLUE, RED, GREEN, BLUE]
        .into_iter()
        .map(|color| {
            let program = program(&gl, FLAT, COLORED);
            uniform4(&gl, program, "place", [1., 1., 0., 0.]);
            uniform4(
                &gl,
                program,
                "color",
                color.map(|part| f32::from(part) / 255.),
            );
            (program, color)
        })
        .collect();
    let buffer = floats(&gl, 0, 2, &ALL);
    for (at, (program, color)) in programs.into_iter().enumerate() {
        gl.clear(COLOR_BUFFER_BIT);
        gl.use_program(Some(program));
        match at {
            // Not as the ones before, so the guess is wrong.
            2 => gl.enable(BLEND),
            3 => {
                gl.bind_buffer(ARRAY_BUFFER, Some(buffer));
                let bytes = ALL.map(|part| part as i8);
                gl.buffer_data_u8_slice(ARRAY_BUFFER, bytemuck::cast_slice(&bytes), STATIC_DRAW);
                gl.vertex_attrib_pointer_f32(0, 2, BYTE, false, 0, 0);
            }
            // This one goes away after its pipeline was prepared, and another takes its place.
            4 => {
                gl.delete_program(program);
                let inverted = COLORED.replace("= color", "= vec4(1.0) - color");
                let program = self::program(&gl, FLAT, &inverted);
                uniform4(&gl, program, "place", [1., 1., 0., 0.]);
                uniform4(&gl, program, "color", [1., 0., 1., 0.]);
            }
            _ => {}
        }
        gl.draw_arrays(TRIANGLES, 0, 3);
        assert_eq!(pixel(&gl, 16, 16), color, "program {at}");
    }
}

/// What uploads needed is given back after a while, and at once when the page rests.
#[test]
// wgpu cannot say how much memory it uses with Metal.
#[cfg(not(target_os = "macos"))]
fn memory_comes_back() {
    let gpu = gpu();
    let used = || {
        let report = gpu.device.generate_allocator_report().expect("no report");
        report.total_allocated_bytes >> 20
    };
    let gl = context_on(&gpu, OPTIONS);
    let program = program(&gl, FLAT, COLORED);
    uniform4(&gl, program, "place", [1., 1., 0., 0.]);
    uniform4(&gl, program, "color", [1., 0., 0., 1.]);
    floats(&gl, 0, 2, &ALL);
    let frame = || {
        gl.clear(COLOR_BUFFER_BIT);
        gl.draw_arrays(TRIANGLES, 0, 3);
        assert_eq!(pixel(&gl, 16, 16), RED);
        gl.present().expect("no picture").wait();
    };
    let burst = || {
        let buffer = gl.create_buffer().unwrap();
        gl.bind_buffer(COPY_READ_BUFFER, Some(buffer));
        for part in 0..6 {
            gl.buffer_data_u8_slice(COPY_READ_BUFFER, &vec![part; 8 << 20], STATIC_DRAW);
        }
        gl.delete_buffer(buffer);
        frame();
    };
    frame();
    let before = used();
    burst();
    for _ in 0..300 {
        frame();
    }
    assert!(used() <= before + 8, "{} MB, before {before}", used());
    burst();
    gl.rest();
    assert!(used() <= before + 8, "{} MB, before {before}", used());
    frame();

    // Textures that are replaced after something was drawn with them.
    let texture = gl.create_texture().unwrap();
    gl.bind_texture(TEXTURE_2D, Some(texture));
    let sampling = self::program(&gl, FLAT, SAMPLED);
    uniform4(&gl, sampling, "place", [1., 1., 0., 0.]);
    for side in 1000..1040 {
        let none = PixelUnpackData::Slice(None);
        gl.tex_parameter_i32(TEXTURE_2D, TEXTURE_MIN_FILTER, NEAREST as i32);
        gl.tex_image_2d(
            TEXTURE_2D,
            0,
            RGBA8 as i32,
            side,
            side,
            0,
            RGBA,
            UNSIGNED_BYTE,
            none,
        );
        gl.draw_arrays(TRIANGLES, 0, 3);
        assert_eq!(gl.get_error(), NO_ERROR);
        gl.present().expect("no picture").wait();
    }
    assert!(used() <= before + 80, "{} MB, before {before}", used());
}

#[test]
fn modes() {
    let gl = context(|_| {});
    let program = program(&gl, FLAT, COLORED);
    uniform4(&gl, program, "place", [1., 1., 0., 0.]);
    uniform4(&gl, program, "color", [1., 0., 0., 1.]);
    // A square: as a fan, a strip, and a loop.
    floats(&gl, 0, 2, &[-0.5, -0.5, 0.5, -0.5, 0.5, 0.5, -0.5, 0.5]);
    gl.draw_arrays(TRIANGLE_FAN, 0, 4);
    for (x, y) in [(10, 10), (22, 22), (10, 22), (22, 10)] {
        assert_eq!(pixel(&gl, x, y), RED);
    }
    assert_eq!(pixel(&gl, 4, 4), NOTHING);
    gl.clear(COLOR_BUFFER_BIT);
    gl.draw_arrays(LINE_LOOP, 0, 4);
    assert_eq!(pixel(&gl, 16, 16), NOTHING);
    let mut pixels = vec![0; (SIZE * SIZE * 4) as usize];
    let to = PixelPackData::Slice(Some(&mut pixels));
    gl.read_pixels(0, 0, SIZE, SIZE, RGBA, UNSIGNED_BYTE, to);
    let red = pixels.chunks_exact(4).filter(|pixel| *pixel == RED).count();
    assert!((60..=68).contains(&red), "{red} pixels of the loop");
}

#[test]
fn large_points() {
    let gl = context(|_| {});
    let mut sizes = [0.; 2];
    gl.get_parameter_f32_slice(ALIASED_POINT_SIZE_RANGE, &mut sizes);
    if sizes[1] < 10. {
        eprintln!("no large points here");
        return;
    }
    program(
        &gl,
        "void main() { gl_Position = vec4(0.0, 0.0, 0.0, 1.0); gl_PointSize = 10.0; }",
        "precision highp float; out vec4 result;
         void main() { result = vec4(gl_PointCoord.y < 0.5 ? 1.0 : 0.0, 0.0, 0.0, 1.0); }",
    );
    gl.draw_arrays(POINTS, 0, 1);
    // gl_PointCoord begins at the top.
    assert_eq!(pixel(&gl, 16, 19), RED);
    assert_eq!(pixel(&gl, 16, 12), [0, 0, 0, 255]);
    assert_eq!(pixel(&gl, 16, 24), NOTHING);
}

#[test]
fn depth_blend_and_stencil() {
    let gl = context(|_| {});
    let program = program(
        &gl,
        "layout(location = 0) in vec2 at; uniform vec4 place;
         void main() { gl_Position = vec4(at, place.x, 1.0); }",
        COLORED,
    );
    floats(&gl, 0, 2, &ALL);
    let draw = |z: f32, color: [f32; 4]| {
        uniform4(&gl, program, "place", [z, 0., 0., 0.]);
        uniform4(&gl, program, "color", color);
        gl.draw_arrays(TRIANGLES, 0, 3);
    };
    gl.enable(DEPTH_TEST);
    draw(0., [1., 0., 0., 1.]);
    draw(0.5, [0., 1., 0., 1.]);
    assert_eq!(pixel(&gl, 5, 5), RED);
    draw(-0.5, [0., 1., 0., 1.]);
    assert_eq!(pixel(&gl, 5, 5), GREEN);
    gl.disable(DEPTH_TEST);

    gl.enable(BLEND);
    gl.blend_func(ONE, ONE);
    draw(0., [0., 0., 1., 1.]);
    assert_eq!(pixel(&gl, 5, 5), [0, 255, 255, 255]);
    gl.blend_color(0., 0., 0., 0.);
    gl.blend_func(CONSTANT_ALPHA, ZERO);
    draw(0., [1., 1., 1., 1.]);
    assert_eq!(pixel(&gl, 5, 5), NOTHING);
    gl.disable(BLEND);

    // Marks the left half, then draws only there.
    gl.enable(STENCIL_TEST);
    gl.stencil_func(ALWAYS, 1, 0xff);
    gl.stencil_op(KEEP, KEEP, REPLACE);
    gl.viewport(0, 0, SIZE / 2, SIZE);
    draw(0., [1., 0., 0., 1.]);
    gl.viewport(0, 0, SIZE, SIZE);
    gl.stencil_func(EQUAL, 1, 0xff);
    draw(0., [0., 0., 1., 1.]);
    assert_eq!(pixel(&gl, 5, 5), BLUE);
    assert_eq!(pixel(&gl, 25, 5), NOTHING);
}

#[test]
fn textures_and_framebuffers() {
    let gl = context(|options| options.antialias = true);
    let textured = "precision highp float; uniform sampler2D picture; out vec4 result;
        void main() { result = texture(picture, gl_FragCoord.xy / 32.0); }";
    let texture = gl.create_texture().unwrap();
    gl.bind_texture(TEXTURE_2D, Some(texture));
    gl.tex_parameter_i32(TEXTURE_2D, TEXTURE_MIN_FILTER, NEAREST as i32);
    gl.tex_parameter_i32(TEXTURE_2D, TEXTURE_MAG_FILTER, NEAREST as i32);
    let pixels = [RED, GREEN, BLUE, [255; 4]].concat();
    let data = PixelUnpackData::Slice(Some(&pixels));
    gl.tex_image_2d(
        TEXTURE_2D,
        0,
        RGBA as i32,
        2,
        2,
        0,
        RGBA,
        UNSIGNED_BYTE,
        data,
    );
    program(&gl, FLAT, textured);
    let program = program(
        &gl,
        "layout(location = 0) in vec2 at;
        void main() { gl_Position = vec4(at, 0.0, 1.0); }",
        textured,
    );
    floats(&gl, 0, 2, &ALL);
    gl.draw_arrays(TRIANGLES, 0, 3);
    // The first row of the page's data is at the bottom.
    assert_eq!(pixel(&gl, 4, 4), RED);
    assert_eq!(pixel(&gl, 28, 4), GREEN);
    assert_eq!(pixel(&gl, 4, 28), BLUE);

    // Draws into a texture, and then that one to the canvas.
    let target = gl.create_texture().unwrap();
    gl.bind_texture(TEXTURE_2D, Some(target));
    gl.tex_storage_2d(TEXTURE_2D, 1, RGBA8, 16, 16);
    gl.tex_parameter_i32(TEXTURE_2D, TEXTURE_MIN_FILTER, NEAREST as i32);
    let framebuffer = gl.create_framebuffer().unwrap();
    gl.bind_framebuffer(FRAMEBUFFER, Some(framebuffer));
    gl.framebuffer_texture_2d(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, Some(target), 0);
    gl.clear_color(0., 1., 0., 1.);
    gl.clear(COLOR_BUFFER_BIT);
    // Reading what is drawn to is an error.
    gl.draw_arrays(TRIANGLES, 0, 3);
    assert_eq!(gl.get_error(), INVALID_OPERATION);
    gl.enable(SCISSOR_TEST);
    gl.scissor(0, 0, 8, 8);
    gl.clear_color(1., 0., 0., 1.);
    gl.clear(COLOR_BUFFER_BIT);
    gl.disable(SCISSOR_TEST);
    gl.bind_framebuffer(FRAMEBUFFER, None);
    gl.draw_arrays(TRIANGLES, 0, 3);
    assert_eq!(pixel(&gl, 4, 4), RED);
    assert_eq!(pixel(&gl, 20, 4), GREEN);
    assert_eq!(pixel(&gl, 4, 20), GREEN);

    // An update between two draws reaches only the second.
    gl.bind_texture(TEXTURE_2D, Some(texture));
    gl.viewport(0, 0, SIZE / 2, SIZE);
    gl.draw_arrays(TRIANGLES, 0, 3);
    let data = PixelUnpackData::Slice(Some(&BLUE));
    gl.tex_sub_image_2d(TEXTURE_2D, 0, 1, 0, 1, 1, RGBA, UNSIGNED_BYTE, data);
    gl.viewport(SIZE / 2, 0, SIZE / 2, SIZE);
    gl.draw_arrays(TRIANGLES, 0, 3);
    assert_eq!(pixel(&gl, 4, 4), RED);
    assert_eq!(pixel(&gl, 28, 4), BLUE);
    gl.delete_program(program);
    assert_eq!(gl.get_error(), NO_ERROR);
}

#[test]
fn multisampled_framebuffer_is_resolved() {
    let gl = context(|_| {});
    let framebuffer = gl.create_framebuffer().unwrap();
    let renderbuffer = gl.create_renderbuffer().unwrap();
    gl.bind_renderbuffer(RENDERBUFFER, Some(renderbuffer));
    gl.renderbuffer_storage_multisample(RENDERBUFFER, 4, RGBA8, SIZE, SIZE);
    gl.bind_framebuffer(FRAMEBUFFER, Some(framebuffer));
    gl.framebuffer_renderbuffer(
        FRAMEBUFFER,
        COLOR_ATTACHMENT0,
        RENDERBUFFER,
        Some(renderbuffer),
    );
    let program = program(&gl, FLAT, COLORED);
    uniform4(&gl, program, "place", [1., 1., 0., 0.]);
    uniform4(&gl, program, "color", [1., 0., 0., 1.]);
    floats(&gl, 0, 2, &[-1., -1., 1., -1., -1., 1.]);
    gl.clear_color(0., 0., 1., 1.);
    gl.clear(COLOR_BUFFER_BIT);
    gl.draw_arrays(TRIANGLES, 0, 3);
    gl.bind_framebuffer(READ_FRAMEBUFFER, Some(framebuffer));
    gl.bind_framebuffer(DRAW_FRAMEBUFFER, None);
    gl.blit_framebuffer(
        0,
        0,
        SIZE,
        SIZE,
        0,
        0,
        SIZE,
        SIZE,
        COLOR_BUFFER_BIT,
        NEAREST,
    );
    gl.bind_framebuffer(FRAMEBUFFER, None);
    assert_eq!(pixel(&gl, 4, 4), RED);
    assert_eq!(pixel(&gl, 28, 28), BLUE);
    // On the edge.
    let [r, _, b, _] = pixel(&gl, 16, 15);
    assert!(r > 60 && b > 60, "{r} {b}");
}

#[test]
fn instances_blocks_and_constants() {
    let gl = context(|_| {});
    let program = program(
        &gl,
        "layout(location = 0) in vec2 at;
         layout(location = 1) in vec2 offset;
         layout(location = 2) in vec4 color;
         layout(location = 3) in vec4 constant;
         layout(std140) uniform Scale { vec2 scale; vec4 tint; };
         out vec4 shade;
         void main() {
             gl_Position = vec4(at * scale + offset, 0.0, 1.0);
             shade = color * tint + constant;
         }",
        "precision highp float; in vec4 shade; out vec4 result;
         void main() { result = shade; }",
    );
    floats(&gl, 0, 2, &[-1., -1., 1., -1., -1., 1., 1., 1.]);
    floats(&gl, 1, 2, &[-0.5, -0.5, 0.5, -0.5, -0.5, 0.5, 0.5, 0.5]);
    gl.vertex_attrib_divisor(1, 1);
    // Three bytes for each color, which wgpu has no format for, and one color for two instances.
    let colors = gl.create_buffer().unwrap();
    gl.bind_buffer(ARRAY_BUFFER, Some(colors));
    gl.buffer_data_u8_slice(ARRAY_BUFFER, &[255, 0, 0, 0, 255, 0], STATIC_DRAW);
    gl.vertex_attrib_pointer_f32(2, 3, UNSIGNED_BYTE, true, 0, 0);
    gl.enable_vertex_attrib_array(2);
    gl.vertex_attrib_divisor(2, 2);
    gl.vertex_attrib_4_f32(3, 0., 0., 1., 0.);
    let block = gl.create_buffer().unwrap();
    gl.bind_buffer(UNIFORM_BUFFER, Some(block));
    let values = [0.4f32, 0.4, 0., 0., 1., 1., 1., 1.];
    let mut data = vec![0u8; 256];
    data.extend_from_slice(bytemuck::cast_slice(&values));
    gl.buffer_data_u8_slice(UNIFORM_BUFFER, &data, DYNAMIC_DRAW);
    let index = gl.get_uniform_block_index(program, "Scale").unwrap();
    gl.uniform_block_binding(program, index, 3);
    gl.bind_buffer_range(UNIFORM_BUFFER, 3, Some(block), 256, 32);
    gl.draw_arrays_instanced(TRIANGLE_STRIP, 0, 4, 4);
    assert_eq!(gl.get_error(), NO_ERROR);
    assert_eq!(pixel(&gl, 8, 8), [255, 0, 255, 255]);
    assert_eq!(pixel(&gl, 24, 8), [255, 0, 255, 255]);
    assert_eq!(pixel(&gl, 8, 24), [0, 255, 255, 255]);
    assert_eq!(pixel(&gl, 24, 24), [0, 255, 255, 255]);
    assert_eq!(pixel(&gl, 16, 16), NOTHING);

    // A change of the block between two draws reaches only the second.
    gl.clear(COLOR_BUFFER_BIT);
    gl.draw_arrays_instanced(TRIANGLE_STRIP, 0, 4, 1);
    let tint = [0f32, 0., 0., 1.];
    gl.buffer_sub_data_u8_slice(UNIFORM_BUFFER, 256 + 16, bytemuck::cast_slice(&tint));
    gl.draw_arrays_instanced(TRIANGLE_STRIP, 0, 4, 4);
    assert_eq!(pixel(&gl, 24, 24), BLUE);
    gl.buffer_data_u8_slice(UNIFORM_BUFFER, &data, DYNAMIC_DRAW);
    gl.draw_arrays_instanced(TRIANGLE_STRIP, 0, 4, 1);
    assert_eq!(pixel(&gl, 8, 8), [255, 0, 255, 255]);
    assert_eq!(pixel(&gl, 24, 24), BLUE);
}

#[test]
fn transform_feedback_and_queries() {
    let gl = context(|_| {});
    let doubled = gl.create_program().unwrap();
    gl.transform_feedback_varyings(doubled, &["result"], INTERLEAVED_ATTRIBS);
    link(
        &gl,
        doubled,
        "layout(location = 0) in float value; out float result;
         void main() { result = value * 2.0; gl_Position = vec4(0.0); }",
        "precision highp float; out vec4 color; void main() { color = vec4(1.0); }",
    );
    gl.use_program(Some(doubled));
    floats(&gl, 0, 1, &[1., 2., 3., 4.]);
    let to = gl.create_buffer().unwrap();
    gl.bind_buffer(TRANSFORM_FEEDBACK_BUFFER, Some(to));
    gl.buffer_data_u8_slice(TRANSFORM_FEEDBACK_BUFFER, &[0; 24], STREAM_READ);
    gl.bind_buffer_base(TRANSFORM_FEEDBACK_BUFFER, 0, Some(to));
    let written = gl.create_query().unwrap();
    gl.enable(RASTERIZER_DISCARD);
    gl.begin_query(TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN, written);
    gl.begin_transform_feedback(POINTS);
    gl.draw_arrays(POINTS, 0, 4);
    gl.draw_arrays(POINTS, 2, 2);
    gl.end_transform_feedback();
    gl.end_query(TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN);
    gl.disable(RASTERIZER_DISCARD);
    assert_eq!(gl.get_error(), NO_ERROR);
    let mut result = [0f32; 6];
    gl.get_buffer_sub_data(
        TRANSFORM_FEEDBACK_BUFFER,
        0,
        bytemuck::cast_slice_mut(&mut result),
    );
    assert_eq!(result, [2., 4., 6., 8., 6., 8.]);
    assert_eq!(gl.get_query_parameter_u32(written, QUERY_RESULT), 6);

    let flat = program(&gl, FLAT, COLORED);
    uniform4(&gl, flat, "place", [1., 1., 0., 0.]);
    floats(&gl, 0, 2, &ALL);
    gl.enable(DEPTH_TEST);
    let mut results = Vec::new();
    for function in [NEVER, ALWAYS] {
        gl.depth_func(function);
        let query = gl.create_query().unwrap();
        gl.begin_query(ANY_SAMPLES_PASSED, query);
        gl.draw_arrays(TRIANGLES, 0, 3);
        gl.end_query(ANY_SAMPLES_PASSED);
        results.push(gl.get_query_parameter_u32(query, QUERY_RESULT));
    }
    assert_eq!(results, [0, 1]);

    let fence = gl.fence_sync(SYNC_GPU_COMMANDS_COMPLETE, 0).unwrap();
    assert!(gl.is_sync(fence));
    let state = gl.client_wait_sync(fence, 0, 1_000_000_000);
    assert!([ALREADY_SIGNALED, CONDITION_SATISFIED].contains(&state));
}

#[test]
fn several_targets() {
    let gl = context(|_| {});
    let framebuffer = gl.create_framebuffer().unwrap();
    gl.bind_framebuffer(FRAMEBUFFER, Some(framebuffer));
    for (at, format) in [RGBA8, RGBA8UI].into_iter().enumerate() {
        let texture = gl.create_texture().unwrap();
        gl.bind_texture(TEXTURE_2D, Some(texture));
        gl.tex_storage_2d(TEXTURE_2D, 1, format, 4, 4);
        let attachment = COLOR_ATTACHMENT0 + at as u32;
        gl.framebuffer_texture_2d(FRAMEBUFFER, attachment, TEXTURE_2D, Some(texture), 0);
    }
    gl.draw_buffers(&[COLOR_ATTACHMENT0, COLOR_ATTACHMENT1]);
    gl.viewport(0, 0, 4, 4);
    program(
        &gl,
        "layout(location = 0) in vec2 at; void main() { gl_Position = vec4(at, 0.0, 1.0); }",
        "precision highp float; precision highp int;
         layout(location = 0) out vec4 color; layout(location = 1) out uvec4 number;
         void main() { color = vec4(0.0, 1.0, 0.0, 1.0); number = uvec4(1, 2, 3, 4); }",
    );
    floats(&gl, 0, 2, &ALL);
    gl.clear_buffer_u32_slice(COLOR, 1, &[7, 7, 7, 7]);
    gl.enable(SCISSOR_TEST);
    gl.scissor(0, 0, 2, 4);
    gl.draw_arrays(TRIANGLES, 0, 3);
    assert_eq!(pixel(&gl, 1, 1), GREEN);
    gl.read_buffer(COLOR_ATTACHMENT1);
    let mut numbers = [0u32; 16];
    let to = PixelPackData::Slice(Some(bytemuck::cast_slice_mut(&mut numbers)));
    gl.read_pixels(0, 0, 4, 1, RGBA_INTEGER, UNSIGNED_INT, to);
    assert_eq!(gl.get_error(), NO_ERROR);
    assert_eq!(numbers, [1, 2, 3, 4, 1, 2, 3, 4, 7, 7, 7, 7, 7, 7, 7, 7]);
}

/// Leaves are often drawn twice: first only their depth, then their colour. In both, alpha says
/// which samples they cover.
#[test]
fn alpha_covers_without_colour() {
    let gl = context(|_| {});
    let framebuffer = gl.create_framebuffer().unwrap();
    gl.bind_framebuffer(FRAMEBUFFER, Some(framebuffer));
    for (format, attachment) in [
        (RGBA8, COLOR_ATTACHMENT0),
        (DEPTH_COMPONENT24, DEPTH_ATTACHMENT),
    ] {
        let renderbuffer = gl.create_renderbuffer().unwrap();
        gl.bind_renderbuffer(RENDERBUFFER, Some(renderbuffer));
        gl.renderbuffer_storage_multisample(RENDERBUFFER, 4, format, SIZE, SIZE);
        gl.framebuffer_renderbuffer(FRAMEBUFFER, attachment, RENDERBUFFER, Some(renderbuffer));
    }
    let far = FLAT.replace("0.0, 1.0)", "0.5, 1.0)");
    let [near, far] = [FLAT, &far].map(|vertex| {
        let program = program(&gl, vertex, COLORED);
        uniform4(&gl, program, "place", [1., 1., 0., 0.]);
        program
    });
    floats(&gl, 0, 2, &ALL);
    gl.clear_color(0., 0., 1., 1.);
    gl.clear(COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT);
    gl.enable(DEPTH_TEST);

    gl.use_program(Some(near));
    uniform4(&gl, near, "color", [0., 0., 0., 0.]);
    gl.enable(SAMPLE_ALPHA_TO_COVERAGE);
    gl.color_mask(false, false, false, false);
    gl.draw_arrays(TRIANGLES, 0, 3);
    gl.disable(SAMPLE_ALPHA_TO_COVERAGE);
    gl.color_mask(true, true, true, true);

    gl.use_program(Some(far));
    uniform4(&gl, far, "color", [1., 0., 0., 1.]);
    gl.draw_arrays(TRIANGLES, 0, 3);
    gl.bind_framebuffer(DRAW_FRAMEBUFFER, None);
    let all = [0, 0, SIZE, SIZE];
    let [x, y, width, height] = all;
    gl.blit_framebuffer(
        x,
        y,
        width,
        height,
        x,
        y,
        width,
        height,
        COLOR_BUFFER_BIT,
        NEAREST,
    );
    gl.bind_framebuffer(FRAMEBUFFER, None);
    assert_eq!(pixel(&gl, 16, 16), RED);
    assert_eq!(gl.get_error(), NO_ERROR);
}

/// Canvases that cannot be made leave the old one as it was, also for the painter.
#[test]
fn impossible_size() {
    let gl = context(|options| options.preserve_drawing_buffer = true);
    gl.clear_color(0., 1., 0., 1.);
    gl.clear(COLOR_BUFFER_BIT);
    gl.resize([1 << 20, 4]);
    assert_eq!(gl.get_error(), OUT_OF_MEMORY);
    assert_eq!(gl.drawing_buffer_size(), [SIZE; 2]);
    assert_eq!(pixel(&gl, 1, 1), [0, 255, 0, 255]);
    if let Some(finishing) = gl.present() {
        finishing.wait();
    }
    assert_eq!(gl.get_error(), NO_ERROR);
    assert_eq!(pixel(&gl, 1, 1), [0, 255, 0, 255]);
}

/// The number of bytes is 2^64 here, which must not pass for 0.
#[test]
fn feedback_too_large() {
    let gl = context(|_| {});
    let program = gl.create_program().unwrap();
    gl.transform_feedback_varyings(program, &["result"], INTERLEAVED_ATTRIBS);
    link(
        &gl,
        program,
        "out vec4 result; void main() { result = vec4(gl_VertexID); gl_Position = result; }",
        "precision highp float; out vec4 color; void main() { color = vec4(1.0); }",
    );
    gl.use_program(Some(program));
    let to = gl.create_buffer().unwrap();
    gl.bind_buffer_base(TRANSFORM_FEEDBACK_BUFFER, 0, Some(to));
    gl.buffer_data_u8_slice(TRANSFORM_FEEDBACK_BUFFER, &[0; 64], STREAM_READ);
    gl.begin_transform_feedback(POINTS);
    gl.draw_arrays_instanced(POINTS, 0, 1 << 30, 1 << 30);
    assert_eq!(gl.get_error(), INVALID_OPERATION);
    gl.end_transform_feedback();
}
