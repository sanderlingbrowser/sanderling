//! Words to a picture of 512 x 512: MiniT2I by Kaiming He's group (MIT), 258 million numbers, with
//! the text half of FLAN-T5 small by Google (Apache 2.0) in front.

use crate::numbers::{Model, Stopped, add, attend, gelu_tanh, in_parts, silu};

pub const SIDE: usize = 512;
const PATCH: usize = 16;
const PATCHES: usize = SIDE / PATCH;
const WIDE: usize = 768;
const WORD: usize = 512;
/// The model always wants so many words; the rest says "nothing here".
const WORDS: usize = 256;
/// What is not a word comes first: what kind of picture, and how far along it is.
const SIGNS: usize = 20;
const STEPS: usize = 4;

/// Reads the words. A row of 512 for each.
pub fn read(model: &Model, pieces: &[usize]) -> Result<Vec<f32>, Stopped> {
    let pieces = &pieces[..pieces.len().min(WORDS)];
    let n = pieces.len();
    let known = model.get("shared.weight");
    let mut x: Vec<f32> =
        pieces.iter().flat_map(|i| known[i * WORD..][..WORD].iter().copied()).collect();
    const HEADS: usize = 6;
    let near = model
        .get("encoder.block.0.layer.0.SelfAttention.relative_attention_bias.weight");
    let mut bias = vec![0.0; HEADS * n * n];
    for q in 0..n {
        for k in 0..n {
            let far = q.abs_diff(k);
            let class = match far {
                0..8 => far,
                _ => (8 + ((far as f32 / 8.0).ln() / 16f32.ln() * 8.0) as usize).min(15),
            };
            let class = class + if k > q { 16 } else { 0 };
            for h in 0..HEADS {
                bias[(h * n + q) * n + k] = near[class * HEADS + h];
            }
        }
    }
    for b in 0..16 {
        model.go_on()?;
        let at = format!("encoder.block.{b}.layer.0");
        let y = model.scale(&format!("{at}.layer_norm"), &x);
        let [q, k, v] = ["q", "k", "v"]
            .map(|m| model.linear(&format!("{at}.SelfAttention.{m}"), &y, WORD));
        let y = attend(&q, &k, &v, HEADS, 1.0, Some(&bias));
        add(&mut x, &model.linear(&format!("{at}.SelfAttention.o"), &y, HEADS * 64));
        let at = format!("encoder.block.{b}.layer.1");
        let y = model.scale(&format!("{at}.layer_norm"), &x);
        let mut g = model.linear(&format!("{at}.DenseReluDense.wi_0"), &y, WORD);
        let l = model.linear(&format!("{at}.DenseReluDense.wi_1"), &y, WORD);
        g.iter_mut().zip(&l).for_each(|(g, l)| *g = gelu_tanh(*g) * l);
        add(&mut x, &model.linear(&format!("{at}.DenseReluDense.wo"), &g, WORD * 2));
    }
    Ok(model.scale("encoder.final_layer_norm", &x))
}

/// Draws what the words say. Red, green and blue from 0 to 1, row by row.
pub fn draw(
    model: &Model,
    words: &[f32],
    seed: u64,
    mut done: impl FnMut(f32),
) -> Result<Vec<f32>, Stopped> {
    let text = signs(model, words)?;
    let mut x = noise(seed, 3 * SIDE * SIDE);
    x.iter_mut().for_each(|v| *v *= 2.0);
    for s in 0..STEPS {
        done(s as f32 / STEPS as f32);
        let now = 1.0 - s as f32 / STEPS as f32;
        let aim = step(model, &x, text.clone())?;
        let part = 1.0 / now.max(0.05) / STEPS as f32;
        x.iter_mut().zip(&aim).for_each(|(x, a)| *x -= (*x - a) * part);
    }
    let one = SIDE * SIDE;
    Ok((0..one * 3)
        .map(|i| (x[i % 3 * one + i / 3].clamp(-1.0, 1.0) + 1.0) * 0.5)
        .collect())
}

fn level(model: &Model, name: &str, v: f32) -> Vec<f32> {
    let angle = |i: usize| v * (-(10000f32.ln()) * i as f32 / 128.0).exp();
    let waves: Vec<f32> =
        (0..256).map(|i| if i < 128 { angle(i).cos() } else { angle(i - 128).sin() }).collect();
    let mut y = model.linear(&format!("{name}_embedder.mlp.0"), &waves, 256);
    y.iter_mut().for_each(|v| *v = silu(*v));
    model.linear(&format!("{name}_embedder.mlp.2"), &y, WIDE)
}

/// Splits rows of three times 768 into three.
fn split(x: &[f32]) -> [Vec<f32>; 3] {
    [0, 1, 2].map(|i| {
        x.chunks(WIDE * 3).flat_map(|r| r[i * WIDE..][..WIDE].iter().copied()).collect()
    })
}

/// Tells each row where it stands, by turning pairs of its numbers.
fn rotate(x: &mut [f32], from: usize, angle: impl Fn(usize, usize) -> f32 + Sync) {
    in_parts(x.chunks_mut(WIDE).enumerate().skip(from), |(p, row)| {
        let turns: [(f32, f32); 32] = std::array::from_fn(|i| angle(p, i).sin_cos());
        for head in row.as_chunks_mut::<64>().0 {
            for (i, (s, c)) in turns.iter().enumerate() {
                let (a, b) = (head[i], head[i + 32]);
                head[i] = a * c - b * s;
                head[i + 32] = b * c + a * s;
            }
        }
    });
}

fn in_text(p: usize, i: usize) -> f32 {
    p as f32 / 10000f32.powf(2.0 * i as f32 / 64.0)
}

fn mix(model: &Model, name: &str, x: &[f32]) -> Vec<f32> {
    let mut a = model.linear(&format!("{name}.w1"), x, WIDE);
    let b = model.linear(&format!("{name}.w3"), x, WIDE);
    a.iter_mut().zip(&b).for_each(|(a, b)| *a = silu(*a) * b);
    let wide = a.len() / (x.len() / WIDE);
    model.linear(&format!("{name}.w2"), &a, wide)
}

/// The signs and the words, the same for every step.
fn signs(model: &Model, words: &[f32]) -> Result<Vec<f32>, Stopped> {
    let n = words.len() / WORD;
    let mut all = vec![0.0; WORD];
    for row in words.chunks(WORD) {
        all.iter_mut().zip(row).for_each(|(a, b)| *a += b / WORDS as f32);
    }
    let mut all = model.linear("aux_pooled_embedder", &all, WORD);
    let empty = (WORDS - n) as f32 / WORDS as f32;
    let nothing = model.get("pooled_mask_embedding");
    all.iter_mut().zip(&nothing).for_each(|(a, b)| *a += empty * b);
    let mut x = Vec::with_capacity((SIGNS + WORDS) * WIDE);
    let values = [
        ("context", all),
        ("omega", level(model, "omega", 1.0 - 1.0 / 12.0)),
        ("t_min", level(model, "t_min", 0.2)),
        ("t_max", level(model, "t_max", 0.8)),
        ("time", level(model, "h", 1.0 / STEPS as f32)),
    ];
    for (name, value) in &values {
        for row in model.get(&format!("{name}_tokens")).chunks(WIDE) {
            x.extend(row.iter().zip(value).map(|(a, b)| a + b));
        }
    }
    x.extend(model.linear("txt_embedder", words, WORD));
    let nothing = model.get("text_mask_embedding");
    (n..WORDS).for_each(|_| x.extend(&nothing));
    for b in 0..2 {
        model.go_on()?;
        let at = format!("txt_preamble_blocks.{b}");
        let y = model.scale(&format!("{at}.norm1"), &x);
        let [q, k, v] = split(&model.linear(&format!("{at}.qkv"), &y, WIDE));
        let mut q = model.scale(&format!("{at}.q_norm"), &q);
        let mut k = model.scale(&format!("{at}.k_norm"), &k);
        rotate(&mut q, 0, in_text);
        rotate(&mut k, 0, in_text);
        let y = attend(&q, &k, &v, 12, 0.125, None);
        add(&mut x, &model.linear(&format!("{at}.attn_proj"), &y, WIDE));
        let y = model.scale(&format!("{at}.norm2"), &x);
        add(&mut x, &mix(model, &format!("{at}.mlp"), &y));
    }
    Ok(x)
}

/// What the finished picture would be, from one that is still noisy.
fn step(model: &Model, picture: &[f32], mut text: Vec<f32>) -> Result<Vec<f32>, Stopped> {
    let at = |c: usize, i: usize, y: usize, x: usize| {
        let (row, column) = (i / PATCHES * PATCH + y, i % PATCHES * PATCH + x);
        (c * SIDE + row) * SIDE + column
    };
    let mut patches = Vec::with_capacity(picture.len());
    for i in 0..PATCHES * PATCHES {
        for j in 0..3 * PATCH * PATCH {
            patches.push(picture[at(j / (PATCH * PATCH), i, j / PATCH % PATCH, j % PATCH)]);
        }
    }
    let x = model.linear("img_embedder.proj1", &patches, WIDE);
    let mut x = model.linear("img_embedder.proj2", &x, 128);
    for (i, row) in x.chunks_mut(WIDE).enumerate() {
        // The first half is for the column, the second for the row.
        for (half, place) in row.chunks_mut(WIDE / 2).zip([i % PATCHES, i / PATCHES]) {
            for f in 0..192 {
                let angle = place as f32 / 10000f32.powf(f as f32 / 192.0);
                half[f] += angle.sin();
                half[192 + f] += angle.cos();
            }
        }
    }
    let before = text.len() / WIDE;
    let angle = |p: usize, i: usize| match p.checked_sub(before) {
        None => in_text(p, i),
        Some(p) => {
            let place = if i < 16 { p / PATCHES } else { p % PATCHES };
            place as f32 / 10000f32.powf(2.0 * (i % 16) as f32 / 32.0)
        },
    };
    for b in 0..17 {
        model.go_on()?;
        let name = |n: &str| format!("double_blocks.{b}.{n}");
        let t = split(&model.linear(
            &name("txt_qkv"),
            &model.scale(&name("txt_norm1"), &text),
            WIDE,
        ));
        let i = split(&model.linear(&name("img_qkv"), &model.scale(&name("img_norm1"), &x), WIDE));
        let [q, k, v]: [Vec<f32>; 3] = std::array::from_fn(|j| [&t[j][..], &i[j][..]].concat());
        let mut q = model.scale(&name("q_norm"), &q);
        let mut k = model.scale(&name("k_norm"), &k);
        rotate(&mut q, SIGNS, angle);
        rotate(&mut k, SIGNS, angle);
        let y = attend(&q, &k, &v, 12, 0.125, None);
        let (y_text, y_picture) = y.split_at(before * WIDE);
        add(&mut x, &model.linear(&name("img_attn_proj"), y_picture, WIDE));
        add(&mut text, &model.linear(&name("txt_attn_proj"), y_text, WIDE));
        let y = mix(model, &name("img_mlp"), &model.scale(&name("img_norm2"), &x));
        add(&mut x, &y);
        let y = mix(model, &name("txt_mlp"), &model.scale(&name("txt_norm2"), &text));
        add(&mut text, &y);
    }
    let y = model.scale("final_layer.norm_final", &x);
    let y = model.linear("final_layer.linear", &y, WIDE);
    let mut out = vec![0.0; picture.len()];
    for (i, patch) in y.chunks(WIDE).enumerate() {
        for (j, v) in patch.iter().enumerate() {
            out[at(j % 3, i, j / 3 / PATCH, j / 3 % PATCH)] = *v;
        }
    }
    Ok(out)
}

/// Random numbers around 0. The same seed gives the same picture.
fn noise(mut seed: u64, n: usize) -> Vec<f32> {
    let mut next = || {
        seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (seed ^ seed >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ z >> 31) >> 11) as f64 / (1u64 << 53) as f64
    };
    (0..n)
        .map(|_| {
            let far = (-2.0 * (1.0 - next()).ln()).sqrt();
            (far * (std::f64::consts::TAU * next()).cos()) as f32
        })
        .collect()
}
