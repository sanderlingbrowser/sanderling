//! Pages can send anything that ANGLE lets through, and nothing of it may panic.

mod common;

use std::panic::catch_unwind;

use sanderling_shader::*;

const VERTEX: &str = "#version 300 es
struct Light { vec3 at; sampler2D map; float power[2]; };
uniform Light lights[2]; uniform mat3 turn; uniform highp int number;
layout(std140, row_major) uniform Block { mat4 m; vec2 v[3]; } block[2];
layout(location = 1) in vec4 position; in mat2 pair;
out vec3 colour; flat out ivec2 ids; out float list[2];
const vec2 table[2] = vec2[2](vec2(1.0), vec2(2.0, 3.0));
float shift = 1.0;
void move(inout vec4 p, sampler2D map, const in int n) { p.xy += texture(map, table[n & 1]).yx; p.z++; }
void main() {
    vec4 p = block[1].m * position; mat2 q = pair;
    for (int i = 0; i < 2 && number > 0; i++) { if (i == 1) continue; move(p, lights[i].map, i); q[i][1] *= 2.0; }
    switch (number) { case 0: p.x = 1.0; case 1: break; default: { p.y = lights[number].power[1]; } }
    do { shift -= 1.0; } while (shift > 0.0);
    colour = turn * p.xyz; ids = ivec2(gl_VertexID, uint(p.x) >> 2); list[number] = -p.w;
    gl_Position = number > 3 ? p : vec4(q[0], q[1]); gl_PointSize = float(textureSize(lights[0].map, 0).x);
}";

const FRAGMENT: &str = "#version 300 es
precision highp float;
struct Pair { vec2 a; mat2x3 b; };
uniform sampler2D maps[3]; uniform highp usampler3D volume; uniform bvec2 flags;
in vec3 colour; flat in highp ivec2 ids; in float list[2];
layout(location = 0) out vec4 first; layout(location = 2) out uvec4 second[2];
Pair make(float x) { Pair p = Pair(vec2(x), mat2x3(1.0)); p.b[1].yz = p.a; return p; }
void main() {
    Pair p = make(list[1]); vec4 sum = vec4(0.0); float whole;
    for (int i = 0; i < 3; ++i) sum += texture(maps[i], colour.xy, 1.0) + dFdx(sum) * modf(sum.x, whole);
    if (any(flags) || p == make(2.0) && !flags.x) discard;
    first = mix(sum, vec4(p.b[0], 1.0), bvec4(flags, isnan(sum.xy))); gl_FragDepth = gl_FragCoord.z / 2.0;
    second[0] = texture(volume, colour); second[1] = uvec4(ids, gl_PointCoord) % 7u; second[1].x--;
}";

/// Runs the whole translation, and checks that naga takes what it makes.
fn translate(vertex: &str, fragment: &str) -> Result<(), String> {
    let names = ["ids".to_owned(), "list".to_owned()];
    let options = LinkOptions {
        feedback_varyings: &names,
        ..Default::default()
    };
    let program = common::program(vertex, fragment, &options)?;
    common::check_program(&program).map(|_| ())
}

#[test]
fn accepts_originals() {
    translate(VERTEX, FRAGMENT).unwrap();
}

/// Swaps, drops and repeats words at random, in a way that is the same each time.
#[test]
fn survives_changed_sources() {
    let mut random = 12345u32;
    let mut next = |limit: usize| {
        random = random.wrapping_mul(1664525).wrapping_add(1013904223);
        (random >> 8) as usize % limit
    };
    let rounds = std::env::var("SHADER_ROUNDS").map_or(300, |rounds| rounds.parse().unwrap());
    let words: Vec<Vec<&str>> = [VERTEX, FRAGMENT].map(split).into();
    let (mut accepted, mut refused) = (0, 0);
    for _ in 0..rounds {
        let mut changed = words.clone();
        let which = next(2);
        for _ in 0..=next(3) {
            let source = &mut changed[which];
            let (at, other) = (next(source.len()), next(source.len()));
            match next(4) {
                0 => source[at] = source[other],
                1 => source.swap(at, other),
                2 => drop(source.remove(at)),
                _ => source.insert(at, source[other]),
            }
        }
        let sources: Vec<String> = changed.iter().map(|words| words.join(" ")).collect();
        let sources: Vec<String> = sources
            .iter()
            .map(|source| source.replace("#version 300 es", "\n"))
            .collect();
        let result = catch_unwind(|| translate(&sources[0], &sources[1]));
        match result {
            Ok(Ok(())) => accepted += 1,
            Ok(Err(error)) => {
                refused += 1;
                if std::env::var_os("SHADER_ERRORS").is_some() {
                    println!("{error}\n{}", sources[which]);
                }
            }
            Err(_) => panic!("this panics:\n{}", sources.join("\n----\n")),
        }
    }
    println!("{accepted} accepted, {refused} refused");
}

fn split(source: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut rest = source;
    while let Some(first) = rest.chars().next() {
        let word =
            |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.' && first.is_ascii_digit();
        let operator = |c: char| "&|^=<>!+-*/%".contains(c);
        let length = if rest.starts_with('#') {
            rest.find('\n').unwrap()
        } else if operator(first) {
            rest.find(|c| !operator(c)).unwrap()
        } else {
            rest.find(|c| !word(c)).unwrap_or(rest.len()).max(1)
        };
        if !first.is_whitespace() {
            words.push(&rest[..length]);
        }
        rest = &rest[length..];
    }
    words
}

/// Threads have little stack, and a chain of anything must not use it up.
#[test]
fn limits_nesting() {
    // Without optimisation, functions need many times the stack.
    let stack = if cfg!(debug_assertions) {
        64 << 20
    } else {
        1 << 20
    };
    std::thread::Builder::new()
        .stack_size(stack)
        .spawn(nest_deeply)
        .unwrap()
        .join()
        .unwrap();
}

fn nest_deeply() {
    let fragment = |body: String| {
        format!("precision highp float; uniform float x; uniform bool b; void main() {{ {body} }}")
    };
    let vertex = "void main() { gl_Position = vec4(0.0); }";
    let nest = |open: &str, inner: &str, close: &str, depth: usize| {
        fragment(format!(
            "float y = 0.0; {}{inner}{};",
            open.repeat(depth),
            close.repeat(depth)
        ))
    };
    for depth in [90, 250, 100_000] {
        let sources = [
            nest("(", "y", ")", depth),
            nest("(-", "x", ")", depth),
            nest("(y = x + ", "y", ")", depth),
            nest("y = b ? 1.0 : (", "y", ")", depth),
            nest("if (b) {", "y = 1.0;", "}", depth),
            nest("if (b) y = 2.0; else ", "y = 1.0;", "", depth),
            nest("for (int i = 0; i < 2; i++) {", "y += 1.0;", "}", depth),
            nest("{", "y = 1.0;", "}", depth),
            nest("switch (1) { case 1:", "y = 1.0;", "}", depth),
            nest("", "y = x", " + x", depth),
            nest("", "y = 1.0", ", y = 2.0", depth),
        ];
        for source in &sources {
            let result = translate_plain(vertex, source);
            if depth == 90 {
                result.unwrap_or_else(|error| panic!("{error}: {source}"));
            }
        }
    }
}

fn translate_plain(vertex: &str, fragment: &str) -> Result<(), String> {
    let program = common::program(vertex, fragment, &LinkOptions::default())?;
    common::check_program(&program).map(|_| ())
}

#[test]
fn limits_calls_and_sizes() {
    let vertex = "void main() { gl_Position = vec4(0.0); }";
    let mut chain = String::from(
        "precision highp float; uniform sampler2D s[4]; float f0(sampler2D a, sampler2D b) { return 1.0; }",
    );
    for index in 1..60 {
        let before = index - 1;
        chain += &format!(
            "float f{index}(sampler2D a, sampler2D b) {{ return f{before}(b, a) + f{before}(a, a); }}"
        );
    }
    chain += "void main() { gl_FragColor = vec4(f59(s[0], s[1])); }";
    assert!(translate_plain(vertex, &chain).is_err());

    // Plain functions may call each other as deeply as they like.
    let mut chain = String::from("precision highp float; float f0() { return 1.0; }");
    for index in 1..2000 {
        chain += &format!("float f{index}() {{ return f{}() + 1.0; }}", index - 1);
    }
    let source = |last: &str| format!("{chain} void main() {{ gl_FragColor = vec4({last}()); }}");
    common::program(vertex, &source("f1999"), &LinkOptions::default())
        .unwrap()
        .fragment_module(&FragmentVariant::default())
        .unwrap();

    for wrong in [
        "void f(); void g() { f(); } void f() { g(); } void main() { f(); }",
        "void f(); void main() { f(); }",
        "uniform float x[1000000000]; void main() { gl_FragColor = vec4(x[1]); }",
        "struct S { float x[1000000]; }; S s[1000000]; void main() { s[0].x[0] = 1.0; }",
        "uniform sampler2D x[1000000]; void main() { gl_FragColor = texture2D(x[1], vec2(1.0)); }",
        "uniform float x; void main() { x = 1.0; }",
        "void main() { gl_FragColor.xx.yx[9] = 1.0; }",
        "void main() { gl_FragColor = vec4(1.0)[4]; }",
    ] {
        let source = format!("precision highp float; {wrong}");
        assert!(translate_plain(vertex, &source).is_err(), "{wrong}");
    }
}

/// Chains of functions with samplers are built within each other, so their nesting adds up.
#[test]
fn limits_nesting_across_sampler_calls() {
    let stack = if cfg!(debug_assertions) {
        64 << 20
    } else {
        1 << 20
    };
    let chain = |depth: usize| {
        let mut source = String::from(
            "precision highp float; uniform bool b; uniform sampler2D t;
            float f0(sampler2D a) { return texture2D(a, vec2(0.0)).x; }",
        );
        for index in 1..30 {
            source += &format!(
                "float f{index}(sampler2D a) {{ float y = 0.0; {} y = {} f{}(a) {}; {} return y; }}",
                "if (b) {".repeat(depth),
                "sin(1.0 + ".repeat(depth),
                index - 1,
                ")".repeat(depth),
                "}".repeat(depth)
            );
        }
        source + "void main() { gl_FragColor = vec4(f29(t)); }"
    };
    let vertex = "void main() { gl_Position = vec4(0.0); }";
    let run = move || {
        translate_plain(vertex, &chain(3)).unwrap();
        for depth in [5, 7, 50, 90] {
            let _ = translate_plain(vertex, &chain(depth));
        }
        assert!(translate_plain(vertex, &chain(90)).is_err());
    };
    let thread = std::thread::Builder::new().stack_size(stack).spawn(run);
    thread.unwrap().join().unwrap();
}

/// Each constant mentions the one before 16 times, so following all of them never ends.
#[test]
fn limits_time_for_constants() {
    let mut body = String::from("mat4 m0 = mat4(1.0);");
    for index in 1..=12 {
        let parts = vec![format!("float(m{})", index - 1); 16].join(", ");
        body += &format!("mat4 m{index} = mat4({parts});");
    }
    let fragment = format!(
        "precision highp float; uniform int k;
        void main() {{ {body} gl_FragColor = vec4(k / int(m12)); }}"
    );
    translate_plain("void main() { gl_Position = vec4(0.0); }", &fragment).unwrap();
}

#[test]
fn limits_memory() {
    let vertex = "void main() { gl_Position = vec4(0.0); }";
    let refuses = |vertex: &str, fragment: &str, reason: &str| {
        let error = translate_plain(vertex, fragment).unwrap_err();
        assert!(error.contains(reason), "{error}");
    };
    // Samplers take no bytes. Their number used to overflow and pass the check when linking.
    for (inner, outer) in [(1000000, 1000000), (65536, 65536), (1000, 1000)] {
        let source = format!(
            "precision highp float; struct S {{ sampler2D a[{inner}]; }};
            struct T {{ S s[{outer}]; sampler2D b[2]; }}; uniform T t;
            void main() {{ gl_FragColor = texture2D(t.b[1], vec2(0.0)); }}"
        );
        refuses(vertex, &source, "too many samplers");
    }

    let mut blocks = format!(
        "#version 300 es\nprecision highp float; out vec4 c; struct S {{ float {}; }};",
        "n".repeat(1000)
    );
    for index in 0..100 {
        blocks += &format!("layout(std140) uniform B{index} {{ S s[4096]; }} b{index};");
    }
    blocks += "void main() { c = vec4(0.0); }";
    refuses(vertex, &blocks, "names of the uniforms");

    let mut varyings = String::new();
    let mut sum = String::new();
    for index in 0..200 {
        varyings += &format!("varying float v{index}[100];");
        sum += &format!("x += v{index}[0];");
    }
    refuses(
        &format!("{varyings} {vertex}"),
        &format!(
            "precision highp float; {varyings} void main() {{ float x = 0.0; {sum} gl_FragColor = vec4(x); }}"
        ),
        "too many varyings",
    );

    let large = "precision highp float; float a[600000]; uniform int k;
        void main() { float b[600000]; b[k] = a[k]; gl_FragColor = vec4(b[1]); }";
    refuses(vertex, large, "variables are too large");
}
