//! Uniforms, textures, varyings, outputs and transform feedback, as they reach the shader.

mod common;

use common::gpu::{Picture, Scene, bytes, gpu};
use sanderling_shader::*;
use wgpu::{AddressMode, PrimitiveTopology, TextureFormat, TextureViewDimension};

const TRIANGLE: &str = "#version 300 es
void main() {
    vec2 corner = vec2(gl_VertexID & 1, gl_VertexID >> 1);
    gl_Position = vec4(corner * 4.0 - 1.0, 0.0, 1.0);
}";

const FLOAT_VEC2: u32 = 0x8B50;
const FLOAT_VEC4: u32 = 0x8B52;
const BOOL_VEC3: u32 = 0x8B58;
const FLOAT_MAT3X2: u32 = 0x8B67;
const SAMPLER_2D: u32 = 0x8B5E;
const SAMPLER_CUBE: u32 = 0x8B60;

fn build(vertex: &str, fragment: &str) -> Program {
    let program = common::program(vertex, fragment, &LinkOptions::default()).unwrap();
    common::check_program(&program).unwrap();
    program
}

/// The first pixel of what a scene draws.
fn pixel(scene: &Scene) -> [f32; 4] {
    let (pixels, _) = gpu().draw(scene);
    [0, 1, 2, 3].map(|index| f32::from_bits(pixels[index]))
}

/// Fills the uniform buffers so that each number is its own: 1, 2, 3 and so on, in the order in
/// which the program lists its uniforms.
fn count_up(program: &Program) -> Vec<Vec<u8>> {
    let mut buffers = vec![vec![0u32; program.default_block_size as usize / 4]];
    buffers.extend(
        program
            .blocks
            .iter()
            .map(|block| vec![0; block.size as usize / 4]),
    );
    let mut next = 0;
    for uniform in &program.uniforms {
        let (buffer, offset, array_stride, matrix_stride, row_major) = match uniform.place {
            UniformPlace::Default {
                offset,
                array_stride,
                matrix_stride,
            } => (0, offset, array_stride, matrix_stride, false),
            UniformPlace::Block {
                block,
                offset,
                array_stride,
                matrix_stride,
                row_major,
            } => (
                1 + block as usize,
                offset,
                array_stride,
                matrix_stride,
                row_major,
            ),
            UniformPlace::Sampler { .. } => continue,
        };
        let (columns, rows) = match uniform.ty {
            0x8B50..=0x8B52 | 0x8B53..=0x8B55 | 0x8B57..=0x8B59 => (
                1,
                2 + (uniform.ty - if uniform.ty < 0x8B53 { 0x8B50 } else { 0x8B53 }) % 4,
            ),
            0x8B5A => (2, 2),
            0x8B5B => (3, 3),
            0x8B5C => (4, 4),
            0x8B65 => (2, 3),
            FLOAT_MAT3X2 => (3, 2),
            _ => (1, 1),
        };
        let float = !matches!(uniform.ty, 0x1404 | 0x1405 | 0x8B53..=0x8B59);
        for element in 0..uniform.size as u32 {
            for column in 0..columns {
                for row in 0..rows {
                    next += 1;
                    let (major, minor) = if row_major {
                        (row, column)
                    } else {
                        (column, row)
                    };
                    let at = offset + element * array_stride + major * matrix_stride + minor * 4;
                    let bits = if float { (next as f32).to_bits() } else { next };
                    buffers[buffer][at as usize / 4] = bits;
                }
            }
        }
    }
    buffers.iter().map(|words| bytes(words)).collect()
}

#[test]
fn reports_uniforms() {
    let program = build(
        TRIANGLE,
        "#version 300 es
        precision highp float;
        struct Light { vec3 at; float power[2]; sampler2D shadow; };
        uniform Light lights[2]; uniform bvec3 flags; uniform samplerCube sky[3];
        uniform float unused;
        layout(std140) uniform Named { mat3 m; layout(row_major) mat3x2 r; vec2 v[2]; } named[2];
        layout(std140) uniform Plain { float a; vec3 b; };
        out vec4 colour;
        void main() {
            colour = vec4(lights[0].at, 1.0) + texture(lights[1].shadow, vec2(0.0))
                + texture(sky[2], lights[1].at) + named[1].m[0].xyzz + vec4(flags, b.x);
        }",
    );
    let uniforms: Vec<_> = program
        .uniforms
        .iter()
        .map(|uniform| {
            (
                uniform.name.as_str(),
                uniform.ty,
                uniform.size,
                uniform.place,
            )
        })
        .collect();
    let plain = |offset, array_stride| UniformPlace::Default {
        offset,
        array_stride,
        matrix_stride: 0,
    };
    let block = |block, offset, array_stride, matrix_stride, row_major| UniformPlace::Block {
        block,
        offset,
        array_stride,
        matrix_stride,
        row_major,
    };
    assert_eq!(
        uniforms,
        [
            ("lights[0].at", 0x8B51, 1, plain(0, 0)),
            ("lights[0].power[0]", 0x1406, 2, plain(16, 16)),
            (
                "lights[0].shadow",
                SAMPLER_2D,
                1,
                UniformPlace::Sampler { first_slot: 0 }
            ),
            ("lights[1].at", 0x8B51, 1, plain(48, 0)),
            ("lights[1].power[0]", 0x1406, 2, plain(64, 16)),
            (
                "lights[1].shadow",
                SAMPLER_2D,
                1,
                UniformPlace::Sampler { first_slot: 1 }
            ),
            ("flags", BOOL_VEC3, 1, plain(96, 0)),
            (
                "sky[0]",
                SAMPLER_CUBE,
                3,
                UniformPlace::Sampler { first_slot: 2 }
            ),
            ("Named.m", 0x8B5B, 1, block(0, 0, 0, 16, false)),
            ("Named.r", FLOAT_MAT3X2, 1, block(0, 48, 0, 16, true)),
            ("Named.v[0]", FLOAT_VEC2, 2, block(0, 80, 16, 0, false)),
            ("a", 0x1406, 1, block(2, 0, 0, 0, false)),
            ("b", 0x8B51, 1, block(2, 16, 0, 0, false)),
        ]
    );
    assert_eq!(program.default_block_size, 112);
    assert_eq!(program.samplers.len(), 5);
    let blocks: Vec<_> = program
        .blocks
        .iter()
        .map(|block| (block.name.as_str(), block.size, block.binding))
        .collect();
    assert_eq!(
        blocks,
        [("Named[0]", 112, 1), ("Named[1]", 112, 2), ("Plain", 32, 3)]
    );
    assert_eq!(program.blocks[1].uniforms, [8, 9, 10]);
    assert!(program.blocks[0].fragment && !program.blocks[0].vertex);
}

#[test]
fn loads_uniforms() {
    let source = |declarations: &str, name: &str| {
        format!(
            "#version 300 es
            precision highp float;
            precision highp int;
            struct Deep {{ float x; bool y; }};
            struct S {{ vec2 a; mat3x2 m; Deep deep[2]; int i; }};
            {declarations}
            uniform int i0, i1, i2;
            out vec4 passed;
            bool same(S s, float first) {{
                return s.a == vec2(first, first + 1.0)
                    && s.m == mat3x2(first + 2.0, first + 3.0, first + 4.0, first + 5.0, first + 6.0, first + 7.0)
                    && s.deep[0].x == first + 8.0 && s.deep[1].x == first + 10.0 && s.deep[1].y
                    && s.i == int(first) + 12;
            }}
            float sum(float f[3]) {{ return f[0] + f[1] + f[2]; }}
            void main() {{
                int one = i1 - i0; // Numbers from 80 on.
                bool a = {name}f == 1.0 && {name}v == vec2(2.0, 3.0) && {name}w == vec2(4.0, 5.0)
                    && {name}t == vec3(6.0, 7.0, 8.0) && {name}g == 9.0;
                bool b = {name}list[1] == 11.0 && {name}list[one + 1] == 12.0 && sum({name}list) == 33.0;
                bool c = {name}m == mat2(13.0, 14.0, 15.0, 16.0) && {name}m[1].y == 16.0
                    && {name}m[one] == vec2(15.0, 16.0) && {name}m[one][one] == 16.0;
                bool d = {name}n[1] == mat2x3(23.0, 24.0, 25.0, 26.0, 27.0, 28.0)
                    && {name}n[one][1] == vec3(26.0, 27.0, 28.0) && {name}n[one][one].z == 28.0
                    && {name}n[one][0][one] == 24.0;
                bool e = {name}flags == bvec2(true) && {name}k == ivec3(31, 32, 33)
                    && {name}u == 34u && {name}k[one] == 32;
                bool f = same({name}s[0], 35.0) && same({name}s[one], 48.0) && {name}s[one].m[2].x == 54.0
                    && {name}s[one].deep[one].x == 58.0 && {name}s[1].m[one] == vec2(52.0, 53.0);
                bool g = {name}full == mat4(61.0, 62.0, 63.0, 64.0, 65.0, 66.0, 67.0, 68.0, 69.0, 70.0,
                    71.0, 72.0, 73.0, 74.0, 75.0, 76.0) && {name}full[3].wz == vec2(76.0, 75.0);
                passed = vec4(int(a) + int(b) * 2 + int(c) * 4 + int(d) * 8, int(e) + int(f) * 2 + int(g) * 4, one, 1);
            }}"
        )
    };
    let fields = "float f; vec2 v; vec2 w; vec3 t; float g; float list[3]; mat2 m; mat2x3 n[2];
        bvec2 flags; ivec3 k; uint u; S s[2]; mat4 full;";
    let plain = fields
        .split_inclusive(';')
        .map(|field| format!("uniform {}", field.trim_start()))
        .collect::<String>();
    // In structs, only float matrices of blocks can be row-major.
    for (declarations, name) in [
        (plain, ""),
        (format!("layout(std140) uniform B {{ {fields} }};"), ""),
        (
            format!("layout(std140, row_major) uniform B {{ {fields} }} block;"),
            "block.",
        ),
        (
            format!("layout(std140, row_major) uniform B {{ {fields} }} block[2];"),
            "block[0].",
        ),
    ] {
        let mut program = build(TRIANGLE, &source(&declarations, name));
        // The blocks count first.
        program
            .uniforms
            .sort_by_key(|uniform| uniform.name.ends_with(['0', '1', '2']));
        let scene = Scene {
            uniforms: count_up(&program),
            ..Scene::new(&program)
        };
        assert_eq!(pixel(&scene), [15.0, 7.0, 1.0, 1.0], "{declarations}");
    }
}

/// A picture whose texels each count up from `first`.
fn numbers(format: TextureFormat, size: [u32; 3], first: u32) -> Picture {
    let count = size.iter().product::<u32>();
    let components = format.components() as u32;
    let float = format == TextureFormat::Rgba32Float;
    let words: Vec<u32> = (0..count)
        .flat_map(|texel| {
            (0..components).map(move |component| {
                let value = first + texel * 10 + component;
                if float {
                    (value as f32).to_bits()
                } else {
                    value
                }
            })
        })
        .collect();
    Picture {
        format,
        size,
        dimension: match size[2] {
            1 => TextureViewDimension::D2,
            6 => TextureViewDimension::Cube,
            _ => TextureViewDimension::D2Array,
        },
        levels: 1,
        data: bytes(&words),
        linear: false,
        address: AddressMode::Repeat,
    }
}

#[test]
fn texture_functions() {
    let program = build(
        TRIANGLE,
        "#version 300 es
        precision highp float; precision highp int; precision highp sampler2DArray;
        precision highp sampler3D; precision highp isampler2D; precision highp usampler2DArray;
        precision highp usampler3D;
        uniform sampler2D flat_; uniform sampler2DArray layers; uniform sampler3D volume;
        uniform samplerCube cube; uniform isampler2D ints; uniform usampler2DArray uints;
        uniform usampler3D uint_volume;
        out vec4 passed;
        void main() {
            // Texels of a picture of 4 by 4 are 10 apart, rows 40 and layers 160.
            vec2 at = vec2(0.3, 0.6); vec2 dx = vec2(0.1, 0.0);
            bool a = texture(flat_, at) == vec4(90.0, 91.0, 92.0, 93.0)
                && texture(flat_, at + 1.0).x == 90.0 && texture(flat_, at, 0.5).x == 90.0
                && textureLod(flat_, at, 0.0).x == 90.0 && textureGrad(flat_, at, dx, dx).x == 90.0
                && textureOffset(flat_, at, ivec2(1, -1)).x == 60.0
                && textureLodOffset(flat_, at, 0.0, ivec2(1)).x == 140.0
                && textureProj(flat_, vec3(at * 2.0, 2.0)).x == 90.0
                && textureProj(flat_, vec4(at * 2.0, 7.0, 2.0)).x == 90.0
                && textureProjLodOffset(flat_, vec3(at * 2.0, 2.0), 0.0, ivec2(1, 0)).x == 100.0;
            bool b = texelFetch(flat_, ivec2(3, 1), 0).x == 70.0
                && texelFetchOffset(flat_, ivec2(3, 1), 0, ivec2(-1, 1)).x == 100.0
                && textureSize(flat_, 0) == ivec2(4) && textureSize(layers, 0) == ivec3(4, 4, 3)
                && textureSize(volume, 0) == ivec3(2, 2, 2) && textureSize(cube, 0) == ivec2(1);
            bool c = texture(layers, vec3(at, 1.0)).x == 250.0 && texture(layers, vec3(at, 1.6)).x == 410.0
                && texture(layers, vec3(at, -3.0)).x == 90.0
                && textureLod(layers, vec3(at, 9.0), 0.0).x == 410.0
                && texelFetch(layers, ivec3(1, 2, 2), 0).y == 411.0;
            bool d = texture(volume, vec3(0.9, 0.1, 0.9)).x == 50.0
                && textureProj(volume, vec4(0.9, 0.1, 0.9, 1.0)).x == 50.0
                && texelFetch(volume, ivec3(1, 0, 1), 0).x == 50.0
                && texture(cube, vec3(0.0, 0.1, -1.0)).x == 50.0;
            bool e = texture(ints, at) == ivec4(90, 91, 92, 93) && texture(ints, at - 2.0).x == 90
                && texture(ints, vec2(0.99, 0.01)).x == 30 && texture(ints, vec2(1.01, 0.01)).x == 0
                && texelFetch(ints, ivec2(1, 2), 0).w == 93
                && textureOffset(ints, at, ivec2(1, 0)).x == 100
                && textureLod(ints, at, 0.0).y == 91;
            bool f = texture(uints, vec3(at, 1.0)) == uvec4(250u, 251u, 252u, 253u)
                && texture(uint_volume, vec3(0.9, 0.1, 0.9)).z == 52u;
            passed = vec4(int(a) + int(b) * 2, int(c) + int(d) * 2, int(e) + int(f) * 2, 1);
        }",
    );
    let float = TextureFormat::Rgba32Float;
    let volume = |format| Picture {
        dimension: TextureViewDimension::D3,
        ..numbers(format, [2, 2, 2], 0)
    };
    let scene = Scene {
        textures: vec![
            numbers(float, [4, 4, 1], 0),
            numbers(float, [4, 4, 3], 0),
            volume(float),
            numbers(float, [1, 1, 6], 0),
            numbers(TextureFormat::Rgba32Sint, [4, 4, 1], 0),
            numbers(TextureFormat::Rgba32Uint, [4, 4, 2], 0),
            volume(TextureFormat::Rgba32Uint),
        ],
        ..Scene::new(&program)
    };
    assert_eq!(pixel(&scene), [3.0, 3.0, 3.0, 1.0]);
}

#[test]
fn shadow_samplers() {
    let program = build(
        TRIANGLE,
        "#version 300 es
        precision highp float; precision highp sampler2DShadow;
        precision highp samplerCubeShadow; precision highp sampler2DArrayShadow;
        uniform sampler2DShadow s; uniform samplerCubeShadow c; uniform sampler2DArrayShadow a;
        out vec4 colour;
        void main() {
            // The depth is 0.5 everywhere, and less or equal passes.
            colour = vec4(
                texture(s, vec3(0.5, 0.5, 0.4)) + texture(s, vec3(0.5, 0.5, 0.6)) * 10.0
                    + textureProj(s, vec4(1.0, 1.0, 0.8, 2.0)) * 100.0,
                texture(c, vec4(1.0, 0.0, 0.0, 0.4)) + texture(c, vec4(1.0, 0.0, 0.0, 0.6)) * 10.0,
                texture(a, vec4(0.5, 0.5, 1.0, 0.4)) + textureGrad(a, vec4(0.5, 0.5, 1.0, 0.6), vec2(0), vec2(0)) * 10.0,
                textureLod(s, vec3(0.5, 0.5, -7.0), 0.0) + float(textureSize(a, 0).z));
        }",
    );
    let depth = |layers| Picture {
        data: u16::MAX.div_ceil(2).to_le_bytes().repeat(layers as usize),
        ..numbers(TextureFormat::Depth16Unorm, [1, 1, layers], 0)
    };
    let scene = Scene {
        textures: vec![depth(1), depth(6), depth(2)],
        ..Scene::new(&program)
    };
    assert_eq!(pixel(&scene), [101.0, 1.0, 1.0, 3.0]);
}

#[test]
fn sampler_parameters() {
    let program = build(
        TRIANGLE,
        "precision highp float;
        struct Material { sampler2D map; float scale; sampler2D detail[2]; };
                uniform Material materials[2]; uniform sampler2D maps[3]; uniform struct Only { sampler2D map; } only;
        vec4 read(sampler2D map, float scale) { return texture2D(map, vec2(0.5)) * scale; }
        vec4 material(Material m, int unused) { return read(m.map, m.scale) + texture2D(m.detail[1], vec2(0.5)); }
        vec4 pick(sampler2D maps[3], out float x) { x = 5.0; return read(maps[2], 1.0); }
        vec4 one(Only o) { return read(o.map, 1.0); }
        void main() {
            float sum = 0.0;
            for (int i = 0; i < 3; i++) sum = sum * 10.0 + texture2D(maps[i], vec2(0.5)).x + read(maps[i], 1.0).x;
            float two = 0.0; float x;
            for (int i = 0; i < 2; i++) for (int j = 0; j < 2; j++)
                two = two * 10.0 + read(materials[i].detail[j], 1.0).x;
            for (int i = 0; i < 2; i++) two += material(materials[i], i).x * 100000.0;
            gl_FragColor = vec4(sum, two, pick(maps, x).x + x * 10.0, one(only).x);
        }",
    );
    assert_eq!(program.samplers.len(), 10);
    let mut uniforms = vec![0; program.default_block_size as usize / 4];
    (uniforms[0], uniforms[4]) = (1f32.to_bits(), 2f32.to_bits());
    // The slots hold 1 for the first map, then 2 and 3 for its details, and so on.
    let textures = (1..=10)
        .map(|n| numbers(TextureFormat::Rgba32Float, [1, 1, 1], n))
        .collect();
    let scene = Scene {
        uniforms: vec![bytes(&uniforms)],
        textures,
        ..Scene::new(&program)
    };
    let details = 2356.0;
    let materials = (1.0 * 1.0 + 3.0 + 4.0 * 2.0 + 6.0) * 100000.0;
    assert_eq!(
        pixel(&scene),
        [1400.0 + 160.0 + 18.0, details + materials, 59.0, 10.0]
    );
}

#[test]
fn varyings() {
    let declarations = |direction: &str| {
        format!(
            "struct Pair {{ vec2 a; float b[2]; }};
            {direction} float f; {direction} vec3 v; {direction} mat2 m; {direction} float list[3];
            {direction} Pair pair; flat {direction} ivec2 i; flat {direction} uint u;
            centroid {direction} vec2 c; flat {direction} float ff;"
        )
    };
    let vertex = format!(
        "#version 300 es
        {}
        out vec4 dropped;
        void main() {{
            vec2 corner = vec2(gl_VertexID & 1, gl_VertexID >> 1);
            gl_Position = vec4(corner * 4.0 - 1.0, 0.0, 1.0);
            f = 1.0; v = vec3(2.0, 3.0, 4.0); m = mat2(5.0, 6.0, 7.0, 8.0);
            list = float[3](9.0, 10.0, 11.0); pair = Pair(vec2(12.0, 13.0), float[2](14.0, 15.0));
            i = ivec2(-16, 17); u = 4000000000u; c = vec2(18.0, 19.0); ff = 20.0; dropped = vec4(1.0);
        }}",
        declarations("out")
    );
    let fragment = format!(
        "#version 300 es
        precision highp float; precision highp int;
        {}
        out vec4 passed;
        void main() {{
            bool a = f == 1.0 && v == vec3(2.0, 3.0, 4.0) && m == mat2(5.0, 6.0, 7.0, 8.0);
            bool b = list == float[3](9.0, 10.0, 11.0) && pair == Pair(vec2(12.0, 13.0), float[2](14.0, 15.0));
            bool c_ = i == ivec2(-16, 17) && u == 4000000000u && c == vec2(18.0, 19.0) && ff == 20.0;
            passed = vec4(a, b, c_, gl_FrontFacing);
        }}",
        declarations("in")
    );
    let program = build(&vertex, &fragment);
    let scene = Scene::new(&program);
    let [a, b, c, _] = pixel(&scene);
    assert_eq!([a, b, c], [1.0; 3]);
}

#[test]
fn position_and_feedback() {
    let vertex = "#version 300 es
        out vec2 where; flat out ivec2 ids; out float list[3]; out mat2 m; out float unused;
        void main() {
            // One point per vertex, at the second pixel from the left and the first from the bottom.
            gl_Position = vec4(-0.25 + float(gl_InstanceID), -0.75, 0.5, 1.0);
            gl_PointSize = 1.0;
            where = gl_Position.xy; ids = ivec2(gl_VertexID, gl_InstanceID);
            list = float[3](1.0, 2.0, 3.0); m = mat2(4.0, 5.0, 6.0, 7.0); unused = 8.0;
        }";
    let fragment = "#version 300 es
        precision highp float;
        out vec4 colour;
        void main() { colour = vec4(gl_FragCoord.xyz, dFdy(gl_FragCoord.y)); }";
    let names = ["where", "ids", "list[1]", "m", "gl_Position", "unused"].map(String::from);
    let options = LinkOptions {
        feedback_varyings: &names,
        ..Default::default()
    };
    let program = common::program(vertex, fragment, &options).unwrap();
    assert_eq!(program.feedback_strides, [14]);
    assert_eq!(
        program.feedback[4],
        Feedback {
            name: "gl_Position".into(),
            ty: FLOAT_VEC4,
            size: 1,
            buffer: 0,
            offset: 9,
            words: 4,
        }
    );
    let scene = Scene {
        width: 4,
        height: 4,
        topology: PrimitiveTopology::PointList,
        vertices: 2,
        instances: 2,
        feedback: Some(14 * 3 + 1),
        ..Scene::new(&program)
    };
    let (pixels, feedback) = gpu().draw(&scene);
    let first_row: Vec<f32> = pixels[..16]
        .iter()
        .map(|bits| f32::from_bits(*bits))
        .collect();
    assert_eq!(first_row[4..8], [1.5, 0.5, 0.75, 1.0]);
    assert_eq!(first_row[12..16], [3.5, 0.5, 0.75, 1.0]);
    assert!(pixels[16..].iter().all(|word| *word == 0));
    let vertex = |vertex: u32, instance: u32| {
        let f = f32::to_bits;
        let x = f(-0.25 + instance as f32);
        [
            x,
            f(-0.75),
            vertex,
            instance,
            f(2.0),
            f(4.0),
            f(5.0),
            f(6.0),
            f(7.0),
            x,
            f(-0.75),
            f(0.5),
            f(1.0),
            f(8.0),
        ]
    };
    // The fourth vertex has no room, so it must not write at all.
    let mut expected = [vertex(0, 0), vertex(1, 0), vertex(0, 1)].concat();
    expected.push(u32::MAX);
    assert_eq!(feedback, [expected]);
}

#[test]
fn separate_feedback() {
    let vertex = "#version 300 es
        out vec2 a; out float b[2];
        void main() { a = vec2(1.0, 2.0); b = float[2](3.0, 4.0); gl_Position = vec4(0.0); }";
    let fragment = "#version 300 es
        precision highp float; in vec2 a; out vec4 colour; void main() { colour = a.xyxy; }";
    let names = ["b", "a"].map(String::from);
    let options = LinkOptions {
        feedback_varyings: &names,
        feedback_separate: true,
        ..Default::default()
    };
    let program = common::program(vertex, fragment, &options).unwrap();
    assert_eq!(program.feedback_strides, [2, 2]);
    let scene = Scene {
        topology: PrimitiveTopology::PointList,
        vertices: 1,
        feedback: Some(2),
        ..Scene::new(&program)
    };
    let (_, feedback) = gpu().draw(&scene);
    assert_eq!(
        feedback,
        [[3f32, 4.0], [1.0, 2.0]].map(|pair| pair.map(f32::to_bits).to_vec())
    );
}

#[test]
fn point_coordinates() {
    let vertex = "void main() { gl_Position = vec4(0.0, 0.0, 0.0, 1.0); gl_PointSize = 4.0; }";
    let fragment = "precision highp float;
        void main() { gl_FragColor = vec4(gl_PointCoord, gl_FragCoord.xy); }";
    let program = build(vertex, fragment);
    assert!(program.uses_point_size && program.uses_point_coord);
    let scene = Scene {
        width: 4,
        height: 4,
        topology: PrimitiveTopology::PointList,
        vertices: 1,
        ..Scene::new(&program)
    };
    // At the bottom left, t is close to 1 since it counts from the top.
    assert_eq!(pixel(&scene), [0.125, 0.875, 0.5, 0.5]);
}

#[test]
fn discard_and_depth() {
    let fragment = "#extension GL_EXT_frag_depth : enable
        precision highp float;
        void leave(float x) { if (x > 1.0) discard; }
        void main() { gl_FragColor = vec4(1.0); gl_FragDepthEXT = 0.5; leave(gl_FragCoord.x); }";
    let program = build(TRIANGLE, fragment);
    assert!(program.writes_depth && program.uses_discard);
    let fragment = fragment.replace("gl_FragDepthEXT = 0.5;", "");
    let program = build(TRIANGLE, &fragment);
    let (pixels, _) = gpu().draw(&Scene {
        width: 2,
        ..Scene::new(&program)
    });
    assert_eq!(pixels, [[1f32.to_bits(); 4], [0; 4]].concat());
}

#[test]
fn refuses_what_does_not_fit() {
    let link = |vertex: &str, fragment: &str, options: &LinkOptions| {
        let vertex = format!("precision mediump float; {vertex}");
        let fragment = format!("precision mediump float; {fragment}");
        common::program(&vertex, &fragment, options)
    };
    let plain = "void main() { gl_Position = vec4(0.0); }";
    let none = LinkOptions::default();
    for (vertex, fragment) in [
        (
            plain,
            "varying vec2 v; void main() { gl_FragColor = v.xyxy; }",
        ),
        (
            "varying vec3 v; void main() { gl_Position = v.xyzz; }",
            "varying vec2 v; void main() { gl_FragColor = v.xyxy; }",
        ),
        (
            "uniform float u; void main() { gl_Position = vec4(u); }",
            "uniform vec2 u; void main() { gl_FragColor = u.xyxy; }",
        ),
        (
            "uniform highp float u; void main() { gl_Position = vec4(u); }",
            "uniform mediump float u; void main() { gl_FragColor = vec4(u); }",
        ),
    ] {
        assert!(
            link(vertex, fragment, &none).is_err(),
            "{vertex} {fragment}"
        );
    }
    // What nothing uses does not have to fit.
    let unused = "varying vec2 v; void main() { gl_FragColor = vec4(1.0); }";
    assert!(link(plain, unused, &none).is_ok());

    let attributes = "attribute vec4 a, c; attribute mat3 b; attribute float unused;
        void main() { gl_Position = a + c + vec4(b[0], 1.0); }";
    let white = "void main() { gl_FragColor = vec4(1.0); }";
    let bind = |bound: &[(&str, u32)]| {
        let bound: Vec<_> = bound
            .iter()
            .map(|(name, at)| (name.to_string(), *at))
            .collect();
        let options = LinkOptions {
            attribute_locations: &bound,
            ..Default::default()
        };
        link(attributes, white, &options).map(|program| {
            let mut found: Vec<_> = program
                .attributes
                .into_iter()
                .map(|one| (one.name, one.location))
                .collect();
            found.sort();
            found
                .into_iter()
                .map(|(_, location)| location)
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(bind(&[]).unwrap(), [0, 2, 1]);
    assert_eq!(bind(&[("a", 1), ("unused", 1)]).unwrap(), [1, 2, 0]);
    assert!(bind(&[("a", 4), ("b", 3)]).is_err());
    assert!(bind(&[("b", 14)]).is_err());
}

#[test]
fn moves_between_threads() {
    fn check<T: Send + Sync>() {}
    check::<Shader>();
    check::<Program>();
}
