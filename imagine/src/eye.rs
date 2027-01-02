//! Looks at pictures and says how likely they are for adults only: nsfw-image-detection-384 by
//! Marqo (Apache 2.0), 5.8 million numbers. It learned on photos, drawings and generated pictures.
//! It is no judge of hate or gore.

use crate::numbers::{Model, Stopped, add, attend, each, gelu};

const SIDE: usize = 384;
const PATCHES: usize = SIDE / 16;
const WIDE: usize = 192;

/// From 0 to 1. The picture is a square of RGB rows, 0 to 1.
pub fn adult(model: &Model, picture: &[f32]) -> Result<f32, Stopped> {
    let picture = small(picture, SIDE);
    let mut patches = Vec::with_capacity(picture.len());
    for i in 0..PATCHES * PATCHES {
        for j in 0..3 * 256 {
            let (y, x) = (i / PATCHES * 16 + j / 16 % 16, i % PATCHES * 16 + j % 16);
            patches.push(picture[(y * SIDE + x) * 3 + j / 256] * 2.0 - 1.0);
        }
    }
    let mut x = model.get("cls_token");
    x.extend(model.linear("patch_embed.proj", &patches, 768));
    add(&mut x, &model.get("pos_embed"));
    for b in 0..12 {
        model.go_on()?;
        let name = |n: &str| format!("blocks.{b}.{n}");
        let y = model.level(&name("norm1"), &x, 1e-6);
        let y = model.linear(&name("attn.qkv"), &y, WIDE);
        let [q, k, v] = [0, 1, 2].map(|i| -> Vec<f32> {
            y.chunks(WIDE * 3).flat_map(|r| r[i * WIDE..][..WIDE].iter().copied()).collect()
        });
        let y = attend(&q, &k, &v, 3, 0.125, None);
        add(&mut x, &model.linear(&name("attn.proj"), &y, WIDE));
        let y = model.level(&name("norm2"), &x, 1e-6);
        let mut y = model.linear(&name("mlp.fc1"), &y, WIDE);
        each(&mut y, gelu);
        add(&mut x, &model.linear(&name("mlp.fc2"), &y, WIDE * 4));
    }
    let y = model.level("norm", &x[..WIDE], 1e-6);
    let y = model.linear("head", &y, WIDE);
    Ok(crate::numbers::sigmoid(y[0] - y[1]))
}

/// Each new pixel is the middle of what it covers.
pub fn small(picture: &[f32], to: usize) -> Vec<f32> {
    let side = (picture.len() / 3).isqrt();
    let step = side as f32 / to as f32;
    let span = |i: usize| {
        let (from, to) = (i as f32 * step, (i + 1) as f32 * step);
        let last = ((to.ceil() as usize).max(from as usize + 1)).min(side);
        (from as usize..last).map(move |p| {
            (p, ((p + 1) as f32).min(to) - (p as f32).max(from))
        })
    };
    let mut out = Vec::with_capacity(to * to * 3);
    for i in 0..to * to {
        let (mut sum, mut all) = ([0.0; 3], 0.0);
        for (y, a) in span(i / to) {
            for (x, b) in span(i % to) {
                let share = (a * b).max(1e-6);
                let from = (y * side + x) * 3;
                for (s, v) in sum.iter_mut().zip(&picture[from..from + 3]) {
                    *s += v * share;
                }
                all += share;
            }
        }
        out.extend(sum.map(|v| v / all));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_size_becomes_the_right_one() {
        for side in [1, 100, 384, 512, 1000] {
            let picture: Vec<f32> = [0.25, 0.5, 1.0].repeat(side * side);
            let small = small(&picture, SIDE);
            assert_eq!(small.len(), SIDE * SIDE * 3);
            assert!(small.as_chunks::<3>().0.iter().all(|p| (p[1] - 0.5).abs() < 1e-5));
        }
    }
}
