//! Fuzzes naga's WGSL front-end and validator for `FUZZ_SECONDS`, watching for panics, for time
//! and for memory. This is the untrusted input of `WebGPURequest::CreateShaderModule` (a page hands
//! the WebGPU process a WGSL `String`); the one documented "known hole" class for naga 31 is
//! *panics* on crafted input (gfx-rs/wgpu#7381), which in Sanderling is a same-site WebGPU-process
//! crash counted by `MOST_CRASHES`, not a memory-safety escape — but we want to surface them before
//! the feature ships to anyone. Needs only the `naga` crate (already at 31.0.1), no graphics card.
//!
//! Needs `--release`, and is best with these set to `true`:
//! `CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS`, `CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS`.
//!
//! The validator is run with every flag and capability on — the broadest surface, a superset of
//! what wgpu enables, so it finds more panics, never fewer, than the shipping configuration.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::panic::catch_unwind;
use std::time::{Duration, Instant};
use std::{env, fs};

/// Counts what each thread has allocated, so a runaway allocation is a finding too.
struct Counter;

thread_local! {
    static LIVE: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.get() + layout.size() as isize;
        LIVE.set(live);
        PEAK.set(PEAK.get().max(live));
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, memory: *mut u8, layout: Layout) {
        LIVE.set(LIVE.get() - layout.size() as isize);
        unsafe { System.dealloc(memory, layout) }
    }
}

#[global_allocator]
static COUNTER: Counter = Counter;

/// WGSL shaders that parse and mostly validate: the seeds the fuzzer mutates.
const SEEDS: &[&str] = &[
    "@vertex fn main() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); }",
    "@fragment fn main() -> @location(0) vec4<f32> { return vec4<f32>(1.0, 0.0, 0.0, 1.0); }",
    "@compute @workgroup_size(8, 8, 1) fn main(@builtin(global_invocation_id) id: vec3<u32>) {}",
    "struct V { @location(0) a: vec2<f32>, @location(1) b: vec4<f32> };\n\
     @vertex fn vs(in: V) -> @builtin(position) vec4<f32> { return in.b; }",
    "@group(0) @binding(0) var<uniform> u: mat4x4<f32>;\n\
     @vertex fn vs(@location(0) p: vec3<f32>) -> @builtin(position) vec4<f32> {\n\
       return u * vec4<f32>(p, 1.0);\n}",
    "@group(0) @binding(0) var<storage, read_write> data: array<u32>;\n\
     @compute @workgroup_size(64) fn cs(@builtin(global_invocation_id) id: vec3<u32>) {\n\
       data[id.x] = data[id.x] + 1u;\n}",
    "@group(0) @binding(0) var t: texture_2d<f32>;\n\
     @group(0) @binding(1) var s: sampler;\n\
     @fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {\n\
       return textureSample(t, s, uv);\n}",
    "var<workgroup> scratch: array<f32, 256>;\n\
     @compute @workgroup_size(256) fn cs(@builtin(local_invocation_index) i: u32) {\n\
       scratch[i] = f32(i); workgroupBarrier();\n}",
    "fn fib(n: i32) -> i32 {\n\
       var a = 0; var b = 1;\n\
       for (var i = 0; i < n; i = i + 1) { let t = a + b; a = b; b = t; }\n\
       return a;\n}\n\
     @compute @workgroup_size(1) fn cs() { let _ = fib(10); }",
    "const PI: f32 = 3.1415927;\n\
     @fragment fn fs() -> @location(0) vec4<f32> {\n\
       var x = 0.0;\n\
       switch (i32(PI)) { case 0: { x = 1.0; } case 1, 2: { x = 2.0; } default: { x = 3.0; } }\n\
       return vec4<f32>(x);\n}",
    "alias Real = f32;\n\
     fn m(p: ptr<function, Real>) { *p = *p * 2.0; }\n\
     @compute @workgroup_size(1) fn cs() { var v: Real = 1.0; m(&v); }",
    "@group(0) @binding(0) var<storage, read_write> a: atomic<u32>;\n\
     @compute @workgroup_size(1) fn cs() { atomicAdd(&a, 1u); let _ = atomicLoad(&a); }",
    "override count: u32 = 4u;\n\
     @compute @workgroup_size(1) fn cs() { var arr: array<f32, 4>; arr[count % 4u] = 1.0; }",
    "@fragment fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {\n\
       let c = clamp(pos.xy, vec2<f32>(0.0), vec2<f32>(1.0));\n\
       return vec4<f32>(mix(c, c.yx, 0.5), 0.0, 1.0);\n}",
];

/// A grab-bag of WGSL tokens to splice in during mutation.
const WORDS: &str = "@vertex @fragment @compute @workgroup_size @builtin @location @group @binding \
position vertex_index instance_index global_invocation_id local_invocation_id \
local_invocation_index workgroup_id num_workgroups front_facing frag_depth sample_index sample_mask \
fn let var const override struct alias return if else for while loop switch case default break \
continue discard fallthrough true false \
bool i32 u32 f32 f16 vec2 vec3 vec4 mat2x2 mat3x3 mat4x4 mat4x2 mat2x4 array atomic ptr sampler \
sampler_comparison texture_1d texture_2d texture_2d_array texture_3d texture_cube texture_depth_2d \
texture_storage_2d texture_multisampled_2d \
function private workgroup uniform storage read write read_write \
textureSample textureLoad textureStore textureDimensions textureNumLayers \
atomicAdd atomicSub atomicLoad atomicStore atomicMax atomicMin atomicExchange atomicCompareExchangeWeak \
dpdx dpdy fwidth workgroupBarrier storageBarrier textureBarrier \
abs min max clamp mix step smoothstep length distance dot cross normalize reflect refract \
sin cos tan pow exp log exp2 log2 sqrt inverseSqrt floor ceil round fract trunc sign \
bitcast select arrayLength \
0 1 2 3 4 8 16 31 32 64 127 128 255 256 1023 1024 65535 65536 4294967295 4294967296 \
0u 1u 255u 4294967295u -1 -2147483648 2147483647 0.0 1.0 -1.0 1e38 1e39 1e-45 0x1p0 0x.8p1 \
. , ; : ( ) [ ] { } < > = == != <= >= && || ! + - * / % << >> & | ^ ~ -> & * \
.x .y .z .w .xy .xyz .xyzw .rgba _ ";

fn split(source: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut last = ' ';
    let kind = |c: char| match c {
        'a'..='z' | 'A'..='Z' | '0'..='9' | '_' => 1,
        '&' | '|' | '^' | '=' | '<' | '>' | '!' | '+' | '-' | '*' | '/' | '%' => 2,
        _ => 0,
    };
    for c in source.chars() {
        if !c.is_whitespace() {
            match words.last_mut() {
                Some(word) if kind(c) != 0 && kind(c) == kind(last) => word.push(c),
                _ => words.push(c.into()),
            }
        }
        last = c;
    }
    words
}

#[test]
#[ignore = "runs for as long as it is told to"]
fn fuzz_wgsl() {
    let seconds = env::var("FUZZ_SECONDS").map_or(10, |seconds| seconds.parse().unwrap());
    let seeds: Vec<Vec<String>> = SEEDS.iter().map(|s| split(s)).collect();
    let extra: Vec<&str> = WORDS.split_whitespace().collect();
    let (seeds, extra) = (&seeds, &extra);
    std::thread::scope(|scope| {
        for seed in 1..=3u64 {
            std::thread::Builder::new()
                .stack_size(4 << 20)
                .spawn_scoped(scope, move || run(seed, seconds, seeds, extra))
                .unwrap();
        }
    });
}

fn run(seed: u64, seconds: u64, seeds: &[Vec<String>], extra: &[&str]) {
    let mut random = seed.wrapping_mul(0x9e3779b97f4a7c15).wrapping_add(1);
    let mut next = |limit: usize| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        (random >> 11) as usize % limit.max(1)
    };
    let last = env::temp_dir().join(format!("wgsl-fuzz-{seed}"));
    let (mut rounds, mut parsed, mut validated, mut panics) = (0u64, 0u64, 0u64, 0u64);
    let (mut slowest, mut largest) = (Duration::ZERO, 0isize);
    let start = Instant::now();
    while start.elapsed().as_secs() < seconds {
        rounds += 1;
        let mut source = seeds[next(seeds.len())].clone();
        for _ in 0..=next(6) {
            if source.is_empty() {
                source.push(";".into());
            }
            let at = next(source.len());
            let other = next(source.len());
            let end = (at + 1 + next(12)).min(source.len());
            match next(12) {
                0 => source[at] = source[other].clone(),
                1 => source.swap(at, other),
                2 => drop(source.remove(at)),
                3 => source.insert(at, source[other].clone()),
                4 => source[at] = extra[next(extra.len())].into(),
                5 => source.insert(at, extra[next(extra.len())].into()),
                6 => {
                    let copy = vec![source[at..end].to_vec(); 1 + next(40)].concat();
                    drop(source.splice(at..at, copy));
                }
                7 => {
                    // Splice a run of another seed in, to make odd but plausible shapes.
                    let from = &seeds[next(seeds.len())];
                    let first = next(from.len());
                    let length = next(20).min(from.len() - first);
                    drop(source.splice(at..at, from[first..first + length].iter().cloned()));
                }
                8 => source.insert(at, "\u{0}\u{7f}\u{80}\u{2028}".into()),
                _ => {
                    let number = |w: &str| w.starts_with(|c: char| c.is_ascii_digit());
                    let numbers: Vec<usize> =
                        (0..source.len()).filter(|&i| number(&source[i])).collect();
                    if !numbers.is_empty() {
                        let limits =
                            ["0", "1", "2u", "255u", "65536", "4294967296", "1e39", "-1"];
                        source[numbers[next(numbers.len())]] = limits[next(limits.len())].into();
                    }
                }
            }
        }
        let text = source.join(" ");
        // The real input is bounded by the page->GPU message size cap, not by naga.
        if text.len() > 1 << 20 {
            continue;
        }
        fs::write(&last, &text).unwrap();
        PEAK.set(LIVE.get());
        let live = LIVE.get();
        let begin = Instant::now();
        let result = catch_unwind(|| match naga::front::wgsl::parse_str(&text) {
            Ok(module) => {
                let mut validator = naga::valid::Validator::new(
                    naga::valid::ValidationFlags::all(),
                    naga::valid::Capabilities::all(),
                );
                (true, validator.validate(&module).is_ok())
            }
            Err(_) => (false, false),
        });
        let (time, memory) = (begin.elapsed(), PEAK.get() - live);
        match result {
            Ok((ok_parse, ok_valid)) => {
                parsed += u64::from(ok_parse);
                validated += u64::from(ok_valid);
            }
            Err(_) => {
                panics += 1;
                println!("PANIC\n{text}");
            }
        }
        if time > Duration::from_secs(1) || memory > 256 << 20 {
            println!("SLOW {time:?} {memory} bytes\n{text}");
        }
        slowest = slowest.max(time);
        largest = largest.max(memory);
    }
    println!(
        "seed {seed}: {rounds} rounds, {parsed} parsed, {validated} validated, {panics} panics, \
        slowest {slowest:?}, most memory {largest} bytes"
    );
    assert_eq!(panics, 0);
}
