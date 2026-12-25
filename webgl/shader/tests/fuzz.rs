//! Changes the shaders of the other tests at random for `FUZZ_SECONDS`, and watches for panics,
//! for time and for memory. Needs `--release`, and is best with these set to `true`:
//! `CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS`, `CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS`.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::panic::catch_unwind;
use std::time::{Duration, Instant};
use std::{env, fs};

use sanderling_shader::*;

/// Counts what each thread has allocated.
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

const WORDS: &str = "0 1 2 3 4 7 31 32 33 255 256 65535 65536 1000000 2147483647 2147483648u \
4294967295u -1 0.0 1.0 1e38 1e39 1e-45 0x7fffffff int uint float bool vec2 vec3 vec4 ivec2 ivec4 \
uvec3 bvec4 mat2 mat3 mat4 mat2x3 mat4x2 sampler2D samplerCube sampler3D sampler2DShadow \
isampler2D sampler2DArray const uniform in out inout flat centroid invariant highp struct void if \
else for while do switch case default break continue return discard ( ) [ ] { } ; , . ? : + - * / \
% << >> & | ^ ~ ! && || ^^ == != < > <= >= = += -= *= /= %= <<= >>= &= |= ^= ++ -- [0] [1] [3] .x \
.xy .wzyx .rgb .length() gl_Position gl_FragCoord gl_FragColor gl_FragData gl_FragDepth \
gl_PointSize gl_PointCoord gl_VertexID gl_InstanceID gl_FrontFacing texture texelFetch textureLod \
textureGrad textureProj textureSize dFdx modf mix clamp smoothstep inverse transpose determinant \
outerProduct matrixCompMult packHalf2x16 unpackSnorm2x16 floatBitsToInt isnan main";

/// The strings in Rust source that look like GLSL.
fn strings(source: &str) -> Vec<String> {
    let parts = source.split('"').skip(1).step_by(2);
    parts
        .filter(|part| part.contains(';') && part.len() > 20)
        .map(|part| {
            let part = part.replace("{{", "{").replace("}}", "}");
            part.replace("\\n", "\n").replace("#version 300 es", "\n")
        })
        .collect()
}

fn split(source: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut last = ' ';
    for c in source.chars() {
        let kind = |c: char| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' => 1,
            '&' | '|' | '^' | '=' | '<' | '>' | '!' | '+' | '-' | '*' | '/' | '%' => 2,
            _ => 0,
        };
        if !c.is_whitespace() {
            match words.last_mut() {
                Some(word) if kind(c) != 0 && kind(c) == kind(last) => word.push(c),
                _ => words.push(c.into()),
            }
        }
        last = c;
    }
    // Numbers keep their fraction.
    let mut joined: Vec<String> = Vec::new();
    for word in words {
        let number = |word: &str| word.chars().all(|c| c.is_ascii_digit() || c == '.');
        match joined.last_mut() {
            Some(before) if number(before) && number(&word) => before.push_str(&word),
            _ => joined.push(word),
        }
    }
    joined
}

#[test]
#[ignore = "runs for as long as it is told to"]
fn fuzz() {
    let seconds = env::var("FUZZ_SECONDS").map_or(10, |seconds| seconds.parse().unwrap());
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests");
    let mut texts = vec!["void main() { gl_Position = vec4(0.0); }".into()];
    for file in ["hostile", "interface", "language"] {
        texts.extend(strings(
            &fs::read_to_string(format!("{folder}/{file}.rs")).unwrap(),
        ));
    }
    let pieces: Vec<_> = texts.iter().map(|text| split(text)).collect();
    // The shaders that work together.
    let mut pairs = Vec::new();
    for vertex in pieces
        .iter()
        .filter(|piece| piece.contains(&"gl_Position".into()))
    {
        for fragment in pieces.iter().filter(|piece| piece.contains(&"main".into())) {
            let program =
                common::program(&vertex.join(" "), &fragment.join(" "), &Default::default());
            if program.is_ok() {
                pairs.push([vertex.clone(), fragment.clone()]);
            }
        }
    }
    println!("{} pairs and {} pieces", pairs.len(), pieces.len());
    let (pairs, pieces) = (&pairs, &pieces);
    std::thread::scope(|scope| {
        for seed in 1..=3u64 {
            std::thread::Builder::new()
                .stack_size(1 << 20)
                .spawn_scoped(scope, move || run(seed, seconds, pairs, pieces))
                .unwrap();
        }
    });
}

fn run(seed: u64, seconds: u64, pairs: &[[Vec<String>; 2]], pieces: &[Vec<String>]) {
    let mut random = seed.wrapping_mul(0x9e3779b97f4a7c15);
    let mut next = |limit: usize| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        (random >> 11) as usize % limit.max(1)
    };
    let extra: Vec<&str> = WORDS.split(' ').collect();
    let last = env::temp_dir().join(format!("shader-fuzz-{seed}"));
    let (mut rounds, mut parsed, mut accepted, mut panics) = (0, 0, 0, 0);
    let (mut slowest, mut largest) = (Duration::ZERO, 0);
    let start = Instant::now();
    while start.elapsed().as_secs() < seconds {
        rounds += 1;
        let mut pair = pairs[next(pairs.len())].clone();
        for _ in 0..=next(3) {
            let source = &mut pair[next(2)];
            let (at, other) = (next(source.len()), next(source.len()));
            let end = (at + 1 + next(12)).min(source.len());
            let kind = |word: &str| {
                let first = word.chars().next().unwrap_or(' ');
                (
                    first.is_ascii_alphabetic(),
                    first.is_ascii_digit(),
                    "(){}[];,.".contains(first),
                )
            };
            match next(16) {
                0 => source[at] = source[other].clone(),
                9.. => {
                    // Something of the same kind keeps more of the shaders correct.
                    let same: Vec<usize> = (0..source.len())
                        .filter(|&other| kind(&source[other]) == kind(&source[at]))
                        .collect();
                    source[at] = source[same[next(same.len())]].clone();
                }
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
                    let from = &pieces[next(pieces.len())];
                    let first = next(from.len());
                    let length = next(30).min(from.len() - first);
                    drop(source.splice(at..at, from[first..first + length].iter().cloned()));
                }
                _ => {
                    let number = |word: &str| word.starts_with(|c: char| c.is_ascii_digit());
                    let numbers: Vec<usize> =
                        (0..source.len()).filter(|&i| number(&source[i])).collect();
                    if !numbers.is_empty() {
                        let limits = ["0", "1", "2", "3", "4", "5", "31", "255", "65536"];
                        source[numbers[next(numbers.len())]] = limits[next(limits.len())].into();
                    }
                }
            }
            if source.is_empty() {
                source.push(";".into());
            }
        }
        let pair = pair.map(|words| words.join(" "));
        fs::write(&last, format!("{}\n----\n{}", pair[0], pair[1])).unwrap();
        let names = ["ids", "list", "colour", "v"].map(str::to_owned);
        let options = LinkOptions {
            feedback_varyings: &names[..next(3)],
            ..Default::default()
        };
        PEAK.set(LIVE.get());
        let live = LIVE.get();
        let begin = Instant::now();
        let result = catch_unwind(|| {
            let good = [(Stage::Vertex, &pair[0]), (Stage::Fragment, &pair[1])]
                .iter()
                .all(|(stage, source)| parse(*stage, source).is_ok());
            let program = common::program(&pair[0], &pair[1], &options);
            (
                good,
                program.and_then(|program| common::check_program(&program)),
            )
        });
        let (time, memory) = (begin.elapsed(), PEAK.get() - live);
        match result {
            Ok((good, result)) => {
                parsed += u32::from(good);
                accepted += u32::from(result.is_ok());
                // The translator should refuse what naga refuses.
                if let Err(error) = result
                    && env::var_os("SHADER_ERRORS").is_some()
                    && error.starts_with("error")
                {
                    println!(
                        "NAGA {}\n{}\n----\n{}\nEND",
                        error.replace('\n', " "),
                        pair[0],
                        pair[1]
                    );
                }
            }
            Err(_) => {
                panics += 1;
                println!("PANIC\n{}\n----\n{}", pair[0], pair[1]);
            }
        }
        if time > Duration::from_secs(1) || memory > 256 << 20 {
            println!(
                "SLOW {time:?} {memory} bytes\n{}\n----\n{}",
                pair[0], pair[1]
            );
        }
        slowest = slowest.max(time);
        largest = largest.max(memory);
    }
    println!(
        "seed {seed}: {rounds} rounds, {parsed} parsed, {accepted} accepted, {panics} panics, \
        slowest {slowest:?}, most memory {largest} bytes"
    );
    assert_eq!(panics, 0);
}
