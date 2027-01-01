//! Runs small pieces of GLSL and looks at what they compute.

mod common;

use common::gpu::{Scene, bytes, gpu};
use sanderling_shader::*;
use wgpu::TextureFormat;

const TRIANGLE: &str = "#version 300 es
void main() {
    vec2 corner = vec2(gl_VertexID & 1, gl_VertexID >> 1);
    gl_Position = vec4(corner * 4.0 - 1.0, 0.0, 1.0);
}";

/// Runs `setup` and then expects each of the conditions to hold. `global` goes before `main`.
fn expect(global: &str, setup: &str, conditions: &[&str]) {
    assert!(conditions.len() <= 128);
    let mut source = format!(
        "#version 300 es
        precision highp float;
        precision highp int;
        out uvec4 passed;
        // These hold their own names, but no compiler can know that.
        uniform float zero, one, two;
        uniform int i0, i1, i2;
        uniform uint u3;
        bool near(float a, float b) {{ return abs(a - b) < 0.0001; }}
        bool near(vec2 a, vec2 b) {{ return all(lessThan(abs(a - b), vec2(0.0001))); }}
        bool near(vec3 a, vec3 b) {{ return all(lessThan(abs(a - b), vec3(0.0001))); }}
        bool near(vec4 a, vec4 b) {{ return all(lessThan(abs(a - b), vec4(0.0001))); }}
        {global}
        void main() {{
            passed = uvec4(0) + uint(zero + one + two) * 0u + uint(i0 + i1 + i2) * 0u + u3 * 0u;
            {setup}\n"
    );
    for (index, condition) in conditions.iter().enumerate() {
        let (word, bit) = (index / 32, index % 32);
        source += &format!("if ({condition}) passed[{word}] |= 1u << {bit};\n");
    }
    source += "}";
    let program = common::program(TRIANGLE, &source, &LinkOptions::default()).unwrap();
    common::check_program(&program).unwrap();
    let scene = Scene {
        format: TextureFormat::Rgba32Uint,
        uniforms: vec![bytes(&[0, 1f32.to_bits(), 2f32.to_bits(), 0, 1, 2, 3, 0])],
        ..Scene::new(&program)
    };
    let (pixels, _) = gpu().draw(&scene);
    let failed: Vec<_> = conditions
        .iter()
        .enumerate()
        .filter(|(index, _)| pixels[index / 32] >> (index % 32) & 1 == 0)
        .map(|(_, condition)| condition)
        .collect();
    assert!(failed.is_empty(), "these do not hold: {failed:#?}");
}

#[test]
fn out_parameters() {
    expect(
        "struct S { vec3 a; float b[3]; };
        void set(out float x) { x = 5.0; }
        void both(out vec2 v) { v.y = 1.0; v.x = 2.0; }
        void add(inout float x, float y) { x += y; y = 100.0; }
        void swap(inout float a, inout float b) { float t = a; a = b; b = t; }
        void change(inout S s) { s.a.y = 7.0; s.b[1] += 1.0; }
        int counter = 0;
        int next() { return counter++; }
        void bump(inout int x) { x += 10; counter = 50; }
        void nothing(out float x) {}",
        "vec4 v = vec4(1.0, 2.0, 3.0, 4.0);
        both(v.wy);
        vec4 w = vec4(1.0, 2.0, 3.0, 4.0);
        add(w.z, 10.0);
        swap(w.x, w.y);
        float a[3] = float[3](1.0, 2.0, 3.0);
        add(a[i1], 0.5);
        set(a[next()]);
        S s; s.a = vec3(1.0); s.b = float[3](1.0, 2.0, 3.0);
        change(s);
        mat3 m = mat3(1.0);
        add(m[i2][1], 4.0);
        bump(counter);
        S many[2]; many[0] = s; many[1] = s;
        change(many[i1]);
        float self = 1.0; add(self, self);",
        &[
            "v == vec4(1.0, 1.0, 3.0, 2.0)",
            "w == vec4(2.0, 1.0, 13.0, 4.0)",
            "a == float[3](5.0, 2.5, 3.0)",
            "s.a == vec3(1.0, 7.0, 1.0)",
            "s.b[1] == 3.0",
            "m[2] == vec3(0.0, 4.0, 1.0)",
            "counter == 11",
            "many[0] == s",
            "many[1] != s",
            "many[1].b[1] == 4.0",
            "self == 2.0",
        ],
    );
}

#[test]
fn order_of_evaluation() {
    expect(
        "int calls = 0;
        bool yes() { calls++; return true; }
        bool no() { calls += 100; return false; }
        int seen(int x) { calls += x; return x; }",
        "bool a = i0 > 0 && yes(); int after_a = calls;
        bool b = i1 > 0 || yes(); int after_b = calls;
        bool c = i1 > 0 && no(); int after_c = calls;
        bool d = yes() ^^ yes(); int after_d = calls;
        calls = 0;
        int e = i1 > 0 ? seen(3) : seen(4); int after_e = calls;
        int first = 0; int f = (first, ++first, first + 4);
        int x = 1; int g = x++ + x++; int h = --x + x--;
        int y; int z = y = 4;
        vec2 chosen = i1 > 0 ? vec2(1.0) : vec2(two);
        mat2 matrix = i1 > 5 ? mat2(1.0) : mat2(two);
        vec3 v = vec3(1.0); v++; ++v; v--;
        float q = 1.0; q += q *= 2.0;",
        &[
            "!a && after_a == 0",
            "b && after_b == 0",
            "!c && after_c == 100",
            "!d && after_d == 102",
            "e == 3 && after_e == 3",
            "f == 5",
            "x == 1 && g == 3 && h == 4",
            "y == 4 && z == 4",
            "chosen == vec2(1.0)",
            "matrix == mat2(2.0)",
            "v == vec3(2.0)",
            "q == 4.0",
        ],
    );
}

#[test]
fn control_flow() {
    expect(
        "int falls(int x) {
            int r = 0;
            switch (x) {
                case 0: r += 1;
                case 1: r += 10; break;
                case -5: { r += 100; }
                default: r += 1000;
                case 7: r += 10000; break;
                case 8: return -1;
            }
            return r;
        }
        int empty(uint x) { switch (x) { case 1u: return 5; case 2u: case 3u: return 6; } return 7; }
        int continues() {
            int r = 0;
            for (int i = 0; i < 10; i++) {
                switch (i) {
                    case 3: continue;
                    case 5: break;
                    default: if (i > 7) continue; r += 100;
                }
                r += 1;
            }
            return r;
        }
        int shared_scope(int x) {
            switch (x) { case 0: int a; a = 5; case 1: a = 7; return a; }
            return 0;
        }
        int cut_off(int x) {
            switch (x) { case 0: return 1; default: break; case 2: break; int late; case 3: late = 8; return late; }
            return 0;
        }
        float early(float x) { if (x > 1.0) { return 3.0; } else { return 4.0; } }
        int nested() {
            int n = 0;
            for (int i = 0; i < 4; ++i) {
                for (int j = 0; ; ++j) { if (j == i) break; if (j == 2) { continue; } ++n; }
                if (i == 2) continue;
                n += 10;
            }
            return n;
        }",
        "int d = 0; do { d++; if (d == 3) continue; } while (d < 3);
        int e = 0; do { e++; break; } while (true);
        int w = 0; while (bool go = w < 4) { w++; if (!go) w = 100; }
        int f = 0; for (int i = 0, k = 9; i < k; i += 2, k--) f++;
        int g = 0; for (int i = 0; i < 3; i++) { int fresh; g += fresh; fresh = 5; }
        int h = 0; for (; h < 5;) h++;",
        &[
            "falls(0) == 11",
            "falls(1) == 10",
            "falls(-5) == 11100",
            "falls(42) == 11000",
            "falls(7) == 10000",
            "falls(8) == -1",
            "empty(1u) == 5 && empty(2u) == 6 && empty(3u) == 6 && empty(9u) == 7",
            "continues() == 607",
            "shared_scope(0) == 7 && shared_scope(1) == 7 && shared_scope(2) == 0",
            "cut_off(0) == 1 && cut_off(3) == 8",
            "early(two) == 3.0 && early(one) == 4.0",
            "nested() == 35",
            "d == 3 && e == 1 && w == 4 && f == 3 && g == 0 && h == 5",
        ],
    );
}

#[test]
fn constructors() {
    expect(
        "const vec2 table[3] = vec2[3](vec2(1.0), vec2(2.0, 3.0), vec2(4.0));
        const mat2 fixed_matrix = mat2(2.0);
        const float list[] = float[](1.0, 2.0, 3.0, 4.0);
        struct Inner { int a; bvec2 b; };
        struct Outer { Inner i; vec3 v; };
        const Outer constant = Outer(Inner(4, bvec2(true, false)), vec3(1.0));
        vec2 global = vec2(3.0, 4.0);",
        "mat3 m = mat3(1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0) * one;
        mat4 up = mat4(m); mat2 down = mat2(m); mat2x3 cut = mat2x3(m); mat3x2 wide = mat3x2(m);
        mat4x2 mixed = mat4x2(1.0, vec3(2.0, 3.0, 4.0), vec4(5.0, 6.0, 7.0, 8.0));
        mat2x4 grown = mat2x4(wide);
        vec4 v = vec4(one, vec2(2.0, 3.0), 4);
        const vec2 local_table[2] = vec2[2](vec2(5.0), vec2(6.0, 7.0));
        int long_array[4] = int[](i0, i1, i2, 3);",
        &[
            "up == mat4(1.0, 2.0, 3.0, 0.0, 4.0, 5.0, 6.0, 0.0, 7.0, 8.0, 9.0, 0.0, 0.0, 0.0, 0.0, 1.0)",
            "down == mat2(1.0, 2.0, 4.0, 5.0)",
            "cut == mat2x3(1.0, 2.0, 3.0, 4.0, 5.0, 6.0)",
            "wide == mat3x2(1.0, 2.0, 4.0, 5.0, 7.0, 8.0)",
            "mixed == mat4x2(1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0)",
            "grown == mat2x4(1.0, 2.0, 0.0, 0.0, 4.0, 5.0, 0.0, 0.0)",
            "mat3(two)[1] == vec3(0.0, 2.0, 0.0)",
            "mat2(v) == mat2(1.0, 2.0, 3.0, 4.0)",
            "vec2(v) == vec2(1.0, 2.0)",
            "vec3(m) == vec3(1.0, 2.0, 3.0)",
            "vec4(m) == vec4(1.0, 2.0, 3.0, 4.0)",
            "float(v) == 1.0",
            "vec4(1, true, 2u, one) == vec4(1.0, 1.0, 2.0, 1.0)",
            "ivec3(vec3(-1.5, 1.9, two)) == ivec3(-1, 1, 2)",
            "uint(-1 * i1) == 4294967295u",
            "bvec3(ivec3(i0, i1, -1)) == bvec3(false, true, true)",
            "bool(two) && !bool(zero)",
            "int(true) == 1 && float(i1 > 0) == 1.0",
            "table[i1] == vec2(2.0, 3.0)",
            "local_table[i1].y == 7.0",
            "fixed_matrix[i1] == vec2(0.0, 2.0)",
            "list[i2] == 3.0 && list.length() == 4",
            "constant == Outer(Inner(i1 + 3, bvec2(true, false)), vec3(one))",
            "global.y == 4.0",
            "long_array[i2] == 2 && long_array == int[4](0, 1, 2, 3)",
            "v.wzyx.yx == vec2(3.0, 4.0)",
            "v.wzyx[i1] == 3.0",
        ],
    );
}

#[test]
fn operators() {
    // The virtual graphics card of GitHub's Intel Macs divides wrongly if it knows the first number
    // and not the second: 7 / 2 and -7 / 2 are both 3 there, in plain Metal without our translator.
    let signed = if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "ivec2(i1 * 7, i1 * -7)"
    } else {
        "ivec2(7, -7)"
    };
    expect(
        "",
        &"mat2 a = mat2(1.0, 2.0, 3.0, 4.0) * one; mat2 b = mat2(5.0, 6.0, 7.0, 8.0);
        mat2x3 c = mat2x3(1.0, 2.0, 3.0, 4.0, 5.0, 6.0);
        vec2 v = vec2(one, two); vec4 q = vec4(1.0, 2.0, 3.0, 4.0);
        q.zx *= 2.0; q.yw = q.wy; vec3 left = vec3(1.0, 2.0, 3.0); left.xy *= a;
        ivec2 i = SIGNED; i /= i2; int big = 2147483647; big += i1;
        uvec2 u = uvec2(7u, 9u); u %= 4u; ivec3 s = ivec3(1, 2, -8); s <<= i1; s >>= uvec3(1, 2, 1);
        vec4 z = vec4(0.0); z.yx[i1] = 5.0; z.zw[i0]++;
        mat3 indexed = mat3(0.0); indexed[i1] = vec3(1.0); indexed[i2].y = 3.0; indexed[i0][i2] = 4.0;"
            .replace("SIGNED", signed),
        &[
            "a * b == mat2(23.0, 34.0, 31.0, 46.0)",
            "a * v == vec2(7.0, 10.0)",
            "v * a == vec2(5.0, 11.0)",
            "c * v == vec3(9.0, 12.0, 15.0)",
            "vec3(1.0) * c == vec2(6.0, 15.0)",
            "c * a == mat2x3(9.0, 12.0, 15.0, 19.0, 26.0, 33.0)",
            "a + b == mat2(6.0, 8.0, 10.0, 12.0) && a - b == mat2(-4.0)  + mat2(0.0, -4.0, -4.0, 0.0)",
            "a + 1.0 == mat2(2.0, 3.0, 4.0, 5.0) && 1.0 - a == mat2(0.0, -1.0, -2.0, -3.0)",
            "a * 2.0 == mat2(2.0, 4.0, 6.0, 8.0) && 2.0 * a == a * 2.0",
            "a / 2.0 == mat2(0.5, 1.0, 1.5, 2.0) && 12.0 / a == mat2(12.0, 6.0, 4.0, 3.0)",
            "b / a == mat2(5.0, 3.0, 7.0 / 3.0, 2.0)",
            "-a == a * -1.0 && a != b",
            "q == vec4(2.0, 4.0, 6.0, 2.0)",
            "left == vec3(5.0, 11.0, 3.0)",
            "i == ivec2(3, -3)",
            "-7 % i2 == -1",
            "big == -2147483648",
            "u == uvec2(3u, 1u)",
            "s == ivec3(1, 1, -8)",
            "(6 & i2) == 2 && (4 | i1) == 5 && (7 ^ i2) == 5 && ~i0 == -1",
            "(u3 - 4u) == 4294967295u && -u3 == 4294967293u",
            "ivec2(i1, i2) + 1 == ivec2(2, 3) && 3 - ivec2(i1, i2) == ivec2(2, 1)",
            "1.0 / v == vec2(1.0, 0.5)",
            "z == vec4(5.0, 0.0, 1.0, 0.0)",
            "indexed == mat3(0.0, 0.0, 4.0, 1.0, 1.0, 1.0, 0.0, 3.0, 0.0)",
            "(i1 / i0) * 0 == 0",
            "(i1 / 0) * 0 == 0 && (ivec2(i1) % ivec2(2, 0)).x == 1",
            "(i1 << 33) != 12345",
            "all(not(bvec2(i0 > 0, false)))",
        ],
    );
}

#[test]
fn builtin_functions() {
    // Metal's compiler takes it that no calculation has this result. WebGL allows that.
    let nan = if cfg!(target_os = "macos") {
        "uintBitsToFloat(0x7fc00000u + u3 * 0u)"
    } else {
        "zero / zero"
    };
    expect(
        "",
        &format!("float x = -1.25 * one; float whole; float rest = modf(x, whole);
        mat3 m = mat3(2.0, 0.0, 1.0, 1.0, 3.0, 0.0, 0.0, 1.0, 4.0) * one;
        mat3 back = m * inverse(m); mat2 a = mat2(1.0, 2.0, 3.0, 4.0) * one;
        mat4 n = mat4(2.0, 0.0, 1.0, 5.0, 1.0, 3.0, 0.0, -1.0, 0.0, 1.0, 4.0, 2.0, 7.0, 1.0, 2.0, 1.0);
        mat4 unit = n * one * inverse(n * one);
        float nan = {nan}; float inf = one / zero; vec3 up = vec3(0.0, one, 0.0);"),
        &[
            "whole == -1.0 && rest == -0.25",
            "mod(x, 1.0) == 0.75 && mod(vec2(-1.0, 5.0), 3.0) == vec2(2.0) && mod(5.0, -3.0) == -1.0",
            "floor(x) == -2.0 && ceil(x) == -1.0 && trunc(x) == -1.0 && fract(x) == 0.75",
            "round(2.6 * one) == 3.0 && roundEven(2.5 * one) == 2.0 && sign(x) == -1.0",
            "abs(x) == 1.25 && abs(-i2) == 2 && sign(-i2) == -1",
            "min(vec2(one, 5.0), two) == vec2(1.0, 2.0) && max(ivec2(i1, 5), i2) == ivec2(2, 5)",
            "clamp(vec3(-1.0, 0.5, two), 0.0, 1.0) == vec3(0.0, 0.5, 1.0) && clamp(u3, 0u, 2u) == 2u",
            "mix(vec2(0.0, 2.0), vec2(4.0), 0.5 * one) == vec2(2.0, 3.0)",
            "mix(vec2(1.0), vec2(2.0), bvec2(true, false)) == vec2(2.0, 1.0)",
            "step(1.5, vec2(one, two)) == vec2(0.0, 1.0)",
            "smoothstep(0.0, two, vec2(one, 5.0)) == vec2(0.5, 1.0)",
            "near(atan(one, -1.0), 2.3561945) && near(atan(one), 0.7853982)",
            "near(pow(two, 3.0), 8.0) && near(exp2(3.0 * one), 8.0) && near(log2(8.0 * one), 3.0)",
            "near(asinh(sinh(one)), 1.0) && near(acosh(cosh(two)), 2.0) && near(atanh(tanh(0.5 * one)), 0.5)",
            "near(radians(180.0 * one), 3.1415927) && near(degrees(3.1415927 * one), 180.0)",
            "near(inversesqrt(4.0 * one), 0.5)",
            "isnan(nan) && !isnan(inf) && !isnan(one)",
            "isinf(inf) && isinf(-inf) && !isinf(nan) && !isinf(one)",
            "isnan(vec2(nan, one)) == bvec2(true, false)",
            "floatBitsToInt(one) == 0x3f800000 && floatBitsToUint(-one) == 0xbf800000u",
            "intBitsToFloat(0x40000000 * i1) == 2.0 && isinf(uintBitsToFloat(0x7f800000u))",
            "packHalf2x16(vec2(one, -2.0)) == 0xc0003c00u",
            "unpackHalf2x16(0xc0003c00u) == vec2(1.0, -2.0)",
            "packUnorm2x16(vec2(0.0, one)) == 0xffff0000u && unpackUnorm2x16(0xffff0000u) == vec2(0.0, 1.0)",
            "packSnorm2x16(vec2(-one, one)) == 0x7fff8001u && unpackSnorm2x16(0x7fff8001u) == vec2(-1.0, 1.0)",
            "length(vec2(3.0, 4.0) * one) == 5.0 && length(x) == 1.25 && distance(x, one) == 2.25",
            "dot(up, vec3(two)) == 2.0 && dot(x, two) == -2.5",
            "cross(vec3(one, 0.0, 0.0), up) == vec3(0.0, 0.0, 1.0)",
            "near(normalize(vec2(3.0, 4.0) * one), vec2(0.6, 0.8)) && normalize(x) == -1.0",
            "reflect(vec3(one, -1.0, 0.0), up) == vec3(1.0, 1.0, 0.0) && reflect(x, one) == 1.25",
            "faceforward(up, up, up) == -up && faceforward(one, one, one) == -1.0",
            "near(refract(vec3(0.0, -one, 0.0), up, 0.5), -up) && near(refract(-one, one, 0.5), -1.0)",
            "refract(normalize(vec3(one, -0.1, 0.0)), up, 1.5) == vec3(0.0)",
            "matrixCompMult(a, a) == mat2(1.0, 4.0, 9.0, 16.0)",
            "outerProduct(vec2(one, two), vec3(3.0, 4.0, 5.0)) == mat3x2(3.0, 6.0, 4.0, 8.0, 5.0, 10.0)",
            "transpose(mat2x3(1.0, 2.0, 3.0, 4.0, 5.0, 6.0) * one) == mat3x2(1.0, 4.0, 2.0, 5.0, 3.0, 6.0)",
            "near(determinant(m), 25.0) && near(determinant(a), -2.0)",
            "near(back[0], vec3(1.0, 0.0, 0.0)) && near(back[1], up) && near(back[2], vec3(0.0, 0.0, 1.0))",
            "near(inverse(mat4(two))[3], vec4(0.0, 0.0, 0.0, 0.5))",
            "near(unit[0], vec4(1.0, 0.0, 0.0, 0.0)) && near(unit[1], vec4(0.0, 1.0, 0.0, 0.0))",
            "near(unit[2], vec4(0.0, 0.0, 1.0, 0.0)) && near(unit[3], vec4(0.0, 0.0, 0.0, 1.0))",
            "near((inverse(a) * a)[1], vec2(0.0, 1.0))",
            "any(greaterThan(up, vec3(0.5))) && !all(greaterThanEqual(up, vec3(0.5)))",
            "equal(ivec2(i1, i2), ivec2(1)) == bvec2(true, false) && notEqual(bvec2(true), bvec2(i0 > 0, true)).x",
            "lessThanEqual(uvec2(u3, 1u), uvec2(2u)) == bvec2(false, true)",
        ],
    );
}

#[test]
fn deferred_globals() {
    expect(
        "float base = 2.0; float infinite = 1e39; float computed = one + 1.0;
        vec2 pair[2] = vec2[2](vec2(one), vec2(two));",
        "",
        &[
            "isinf(infinite)",
            "computed == 2.0",
            "pair[i1].x == 2.0",
            "base == two",
        ],
    );
}
