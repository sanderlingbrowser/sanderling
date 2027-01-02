//! One picture to a solid figure with colors: TripoSR by Stability AI and Tripo AI (MIT), 419
//! million numbers. It looks at the picture with DINO by Meta (Apache 2.0).

use crate::numbers::{Model, Stopped, add, attend, each, gelu, in_parts, sigmoid, silu};
use crate::picture::SIDE;

/// It thinks in three flat maps of space, each 64 x 64 with 40 numbers for a place.
const MAP: usize = 64;
const DEEP: usize = 40;
const ROWS: usize = 3 * 32 * 32;
const WIDE: usize = 1024;

/// What it found: a surface. +x looks at us, +y is right, +z is up, all from -1 to 1.
#[derive(Default)]
pub struct Solid {
    pub at: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub colors: Vec<[f32; 3]>,
    pub triangles: Vec<[u32; 3]>,
}

/// From a picture on even gray. Nothing in it gives nothing back.
pub fn build(
    model: &Model,
    picture: &[f32],
    cells: usize,
    mut done: impl FnMut(f32),
) -> Result<Solid, Stopped> {
    let seen = look(model, picture)?;
    done(0.1);
    let maps = think(model, &seen, |part| done(0.1 + 0.75 * part))?;
    let out = surface(model, &maps, cells);
    done(1.0);
    Ok(out)
}

/// What is where in the picture: 1025 rows of 768.
fn look(model: &Model, picture: &[f32]) -> Result<Vec<f32>, Stopped> {
    const WIDE: usize = 768;
    let (middle, spread) = ([0.485, 0.456, 0.406], [0.229, 0.224, 0.225]);
    let mut patches = Vec::with_capacity(picture.len());
    for i in 0..1024 {
        for j in 0..3 * 256 {
            let (y, x, c) = (i / 32 * 16 + j / 16 % 16, i % 32 * 16 + j % 16, j / 256);
            patches.push((picture[(y * SIDE + x) * 3 + c] - middle[c]) / spread[c]);
        }
    }
    let name = |n: &str| format!("image_tokenizer.model.{n}");
    let places = model.get(&name("embeddings.position_embeddings"));
    let mut x = model.get(&name("embeddings.cls_token"));
    add(&mut x, &places[..WIDE]);
    x.extend(model.linear(&name("embeddings.patch_embeddings.projection"), &patches, WIDE));
    // It learned on 14 x 14 patches and now gets 32 x 32.
    let cubic = |i: usize| {
        let at = (i as f32 + 0.5) * 14.0 / 32.1 - 0.5;
        let (f, t) = (at.floor(), at - at.floor());
        const A: f32 = -0.75;
        let near = |x: f32| ((A + 2.0) * x - (A + 3.0)) * x * x + 1.0;
        let far = |x: f32| ((A * x - 5.0 * A) * x + 8.0 * A) * x - 4.0 * A;
        [(-1.0, far(t + 1.0)), (0.0, near(t)), (1.0, near(1.0 - t)), (2.0, far(2.0 - t))]
            .map(|(d, w)| ((f + d).clamp(0.0, 13.0) as usize, w))
    };
    for (i, row) in x.chunks_mut(WIDE).skip(1).enumerate() {
        for (y, a) in cubic(i / 32) {
            for (x, b) in cubic(i % 32) {
                let from = &places[(1 + y * 14 + x) * WIDE..][..WIDE];
                row.iter_mut().zip(from).for_each(|(v, p)| *v += p * a * b);
            }
        }
    }
    for l in 0..12 {
        model.go_on()?;
        let name = |n: &str| name(&format!("encoder.layer.{l}.{n}"));
        let y = model.level(&name("layernorm_before"), &x, 1e-12);
        let [q, k, v] = ["query", "key", "value"]
            .map(|n| model.linear(&name(&format!("attention.attention.{n}")), &y, WIDE));
        let y = attend(&q, &k, &v, 12, 0.125, None);
        add(&mut x, &model.linear(&name("attention.output.dense"), &y, WIDE));
        let y = model.level(&name("layernorm_after"), &x, 1e-12);
        let mut y = model.linear(&name("intermediate.dense"), &y, WIDE);
        each(&mut y, gelu);
        add(&mut x, &model.linear(&name("output.dense"), &y, WIDE * 4));
    }
    Ok(model.level(&name("layernorm"), &x, 1e-12))
}

/// The three maps of space.
fn think(model: &Model, seen: &[f32], mut done: impl FnMut(f32)) -> Result<Vec<f32>, Stopped> {
    let start = model.get("tokenizer.embeddings");
    let mut first = vec![0.0; ROWS * WIDE];
    for (i, row) in first.chunks_mut(WIDE).enumerate() {
        for (c, v) in row.iter_mut().enumerate() {
            *v = start[(i / 1024 * WIDE + c) * 1024 + i % 1024];
        }
    }
    let mut x = first.clone();
    even(&mut x, &model.get("backbone.norm.weight"), &model.get("backbone.norm.bias"));
    let mut x = model.linear("backbone.proj_in", &x, WIDE);
    for l in 0..16 {
        model.go_on()?;
        done(l as f32 / 16.0);
        let name = |n: &str| format!("backbone.transformer_blocks.{l}.{n}");
        for (part, norm) in [("attn1", "norm1"), ("attn2", "norm2")] {
            let y = model.level(&name(norm), &x, 1e-5);
            let (from, wide) = if part == "attn1" { (&y[..], WIDE) } else { (seen, 768) };
            let q = model.linear(&name(&format!("{part}.to_q")), &y, WIDE);
            let [k, v] = ["to_k", "to_v"]
                .map(|n| model.linear(&name(&format!("{part}.{n}")), from, wide));
            let y = attend(&q, &k, &v, 16, 0.125, None);
            add(&mut x, &model.linear(&name(&format!("{part}.to_out.0")), &y, WIDE));
        }
        let y = model.level(&name("norm3"), &x, 1e-5);
        let both = model.linear(&name("ff.net.0.proj"), &y, WIDE);
        let mut y = vec![0.0; ROWS * WIDE * 4];
        in_parts(y.chunks_mut(WIDE * 4).zip(both.chunks(WIDE * 8)), |(y, both)| {
            let (a, b) = both.split_at(WIDE * 4);
            for ((y, a), b) in y.iter_mut().zip(a).zip(b) {
                *y = a * gelu(*b);
            }
        });
        add(&mut x, &model.linear(&name("ff.net.2"), &y, WIDE * 4));
    }
    let mut x = model.linear("backbone.proj_out", &x, WIDE);
    add(&mut x, &first);
    // Each place becomes four.
    let more = model.get("post_processor.upsample.weight");
    let bias = model.get("post_processor.upsample.bias");
    let mut y = vec![0.0; ROWS * DEEP * 4];
    crate::numbers::multiply(&x, WIDE, &more, DEEP * 4, false, &mut y);
    let mut maps = vec![0.0; 3 * MAP * MAP * DEEP];
    for (i, row) in y.chunks(DEEP * 4).enumerate() {
        for (j, v) in row.iter().enumerate() {
            let (c, down, right) = (j / 4, j / 2 % 2, j % 2);
            let (row, column) = (i % 1024 / 32 * 2 + down, i % 32 * 2 + right);
            maps[((i / 1024 * MAP + row) * MAP + column) * DEEP + c] = v + bias[c];
        }
    }
    Ok(maps)
}

/// Brings 32 columns at a time, over all rows, to a middle of 0 and a spread of 1.
fn even(x: &mut [f32], size: &[f32], shift: &[f32]) {
    for from in (0..WIDE).step_by(32) {
        let n = (x.len() / WIDE * 32) as f64;
        let all = || x.chunks(WIDE).flat_map(|r| &r[from..from + 32]).map(|v| *v as f64);
        let middle = all().sum::<f64>() / n;
        let spread = all().map(|v| (v - middle).powi(2)).sum::<f64>() / n;
        let one = 1.0 / (spread + 1e-6).sqrt();
        for row in x.chunks_mut(WIDE) {
            for i in from..from + 32 {
                row[i] = ((row[i] as f64 - middle) * one) as f32 * size[i] + shift[i];
            }
        }
    }
}

struct Layer {
    weight: Vec<f32>,
    bias: Vec<f32>,
}

fn layers(model: &Model) -> Vec<Layer> {
    (0..10)
        .map(|l| Layer {
            weight: model.get(&format!("decoder.layers.{}.weight", l * 2)),
            bias: model.get(&format!("decoder.layers.{}.bias", l * 2)),
        })
        .collect()
}

/// How solid it is at each point, and its color there before it is brought to 0 to 1.
fn ask(layers: &[Layer], maps: &[f32], points: &[[f32; 3]]) -> Vec<[f32; 4]> {
    const SOME: usize = 256;
    let mut out = vec![[0.0; 4]; points.len()];
    in_parts(out.chunks_mut(SOME).zip(points.chunks(SOME)), |(out, points)| {
        let mut x = vec![0f32; points.len() * 3 * DEEP];
        for (x, p) in x.chunks_mut(3 * DEEP).zip(points) {
            let flat = [(p[0], p[1]), (p[0], p[2]), (p[1], p[2])];
            for ((i, (u, v)), x) in flat.into_iter().enumerate().zip(x.chunks_mut(DEEP)) {
                let half = MAP as f32 / 2.0;
                let (u, v) = ((u + 1.0) * half - 0.5, (v + 1.0) * half - 0.5);
                let (left, top) = (u.floor(), v.floor());
                let (r, d) = (u - left, v - top);
                for (a, b, share) in [
                    (left, top, (1.0 - r) * (1.0 - d)),
                    (left + 1.0, top, r * (1.0 - d)),
                    (left, top + 1.0, (1.0 - r) * d),
                    (left + 1.0, top + 1.0, r * d),
                ] {
                    let most = MAP as f32 - 1.0;
                    if a < 0.0 || b < 0.0 || a > most || b > most {
                        continue;
                    }
                    let from = ((i * MAP + b as usize) * MAP + a as usize) * DEEP;
                    for (x, m) in x.iter_mut().zip(&maps[from..from + DEEP]) {
                        *x += m * share;
                    }
                }
            }
        }
        for (l, layer) in layers.iter().enumerate() {
            let (wide, n) = (x.len() / points.len(), layer.bias.len());
            assert!(layer.weight.len() == wide * n);
            let mut y = vec![0.0; points.len() * n];
            // SAFETY: the sizes are checked above, and nobody else has `y`.
            unsafe {
                matrixmultiply::sgemm(
                    points.len(), wide, n, 1.0, x.as_ptr(), wide as isize, 1,
                    layer.weight.as_ptr(), 1, wide as isize, 0.0, y.as_mut_ptr(), n as isize, 1,
                );
            }
            for row in y.chunks_mut(n) {
                add(row, &layer.bias);
                if l + 1 < layers.len() {
                    row.iter_mut().for_each(|v| *v = silu(*v));
                }
            }
            x = y;
        }
        for (o, x) in out.iter_mut().zip(x.as_chunks::<4>().0) {
            *o = *x;
        }
    });
    out
}

/// Surface nets. Where it is solid enough there is something: its makers use 25 for that, but
/// then thin places get holes.
fn surface(model: &Model, maps: &[f32], cells: usize) -> Solid {
    let layers = layers(model);
    let level = 1.0 + 6f32.ln();
    let n = cells + 1;
    let place = |i: f32| i / cells as f32 * 2.0 - 1.0;
    // First roughly, as most of space is empty.
    let rough = n.div_ceil(4) + 1;
    let point = |i: usize, n: usize, step: f32| {
        [i / n / n, i / n % n, i % n].map(|i| place(i as f32 * step).min(1.0))
    };
    let points: Vec<_> = (0..rough.pow(3)).map(|i| point(i, rough, 4.0)).collect();
    let guess: Vec<f32> = ask(&layers, maps, &points).iter().map(|v| v[0] - level).collect();
    let mut wanted = vec![false; n * n * n];
    for i in 0..rough.pow(3) {
        let [x, y, z] = [i / rough / rough, i / rough % rough, i % rough];
        let near = |x: usize| x.saturating_sub(1)..=(x + 1).min(rough - 1);
        let (mut low, mut high) = (f32::MAX, f32::MIN);
        for a in near(x) {
            for b in near(y) {
                for c in near(z) {
                    let v = guess[(a * rough + b) * rough + c];
                    low = low.min(v);
                    high = high.max(v);
                }
            }
        }
        // The surface goes through here, or something thin may hide here.
        if high < -2.5 || low > 2.5 {
            continue;
        }
        for a in x * 4..(x * 4 + 4).min(n) {
            for b in y * 4..(y * 4 + 4).min(n) {
                for c in z * 4..(z * 4 + 4).min(n) {
                    wanted[(a * n + b) * n + c] = true;
                }
            }
        }
    }
    let which: Vec<usize> = (0..n * n * n).filter(|i| wanted[*i]).collect();
    let points: Vec<_> = which.iter().map(|i| point(*i, n, 1.0)).collect();
    let mut solid: Vec<f32> = (0..n * n * n)
        .map(|i| guess[(i / n / n / 4 * rough + i / n % n / 4) * rough + i % n / 4])
        .collect();
    for (i, v) in which.iter().zip(ask(&layers, maps, &points)) {
        solid[*i] = v[0] - level;
    }
    let mut out = net(&solid, n);
    out.at.iter_mut().for_each(|p| *p = p.map(place));
    out.normals = normals(&out.at, &out.triangles);
    // Colors are only sure inside, so look a little under the skin.
    let under: Vec<[f32; 3]> = (out.at.iter().zip(&out.normals))
        .map(|(p, n)| std::array::from_fn(|k| p[k] - n[k] * 0.018))
        .collect();
    out.colors =
        ask(&layers, maps, &under).iter().map(|v| [v[1], v[2], v[3]].map(sigmoid)).collect();
    out
}

/// One corner for each cell that the surface crosses. In cells.
fn net(solid: &[f32], n: usize) -> Solid {
    let id = |x: usize, y: usize, z: usize| (x * n + y) * n + z;
    let mut corner = vec![u32::MAX; solid.len()];
    let mut out = Solid::default();
    for i in 0..solid.len() {
        let [x, y, z] = [i / n / n, i / n % n, i % n];
        if x + 1 >= n || y + 1 >= n || z + 1 >= n {
            continue;
        }
        let at = |i: usize| [i & 1, i >> 1 & 1, i >> 2];
        let v: [f32; 8] = std::array::from_fn(|i| {
            let [a, b, c] = at(i);
            solid[id(x + a, y + b, z + c)]
        });
        let (mut sum, mut crossings) = ([0.0; 3], 0.0);
        for a in 0..8usize {
            for bit in [1, 2, 4] {
                let b = a | bit;
                if b == a || (v[a] > 0.0) == (v[b] > 0.0) {
                    continue;
                }
                let t = v[a] / (v[a] - v[b]);
                for k in 0..3 {
                    let (p, q) = (at(a)[k] as f32, at(b)[k] as f32);
                    sum[k] += p + (q - p) * t;
                }
                crossings += 1.0;
            }
        }
        if crossings > 0.0 {
            corner[i] = out.at.len() as u32;
            let cell = [x, y, z];
            out.at.push(std::array::from_fn(|k| cell[k] as f32 + sum[k] / crossings));
        }
    }
    for i in 0..solid.len() {
        let [x, y, z] = [i / n / n, i / n % n, i % n];
        if x == 0 || y == 0 || z == 0 || x + 1 >= n || y + 1 >= n || z + 1 >= n {
            continue;
        }
        let (sx, sy, sz) = (n * n, n, 1);
        let here = solid[i] > 0.0;
        for (next, four) in [
            (i + sx, [i - sy - sz, i - sz, i, i - sy]),
            (i + sy, [i - sx - sz, i - sx, i, i - sz]),
            (i + sz, [i - sx - sy, i - sy, i, i - sx]),
        ] {
            let [a, b, c, d] = four.map(|i| corner[i]);
            if here == (solid[next] > 0.0) || [a, b, c, d].contains(&u32::MAX) {
                continue;
            }
            let (b, d) = if here { (b, d) } else { (d, b) };
            out.triangles.extend([[a, b, c], [a, c, d]]);
        }
    }
    out
}

fn normals(at: &[[f32; 3]], triangles: &[[u32; 3]]) -> Vec<[f32; 3]> {
    let mut out = vec![[0f32; 3]; at.len()];
    for t in triangles {
        let [a, b, c] = t.map(|i| at[i as usize]);
        let side = |p: [f32; 3]| [p[0] - a[0], p[1] - a[1], p[2] - a[2]];
        let (u, v) = (side(b), side(c));
        let n = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
        for i in t {
            out[*i as usize].iter_mut().zip(n).for_each(|(o, n)| *o += n);
        }
    }
    for n in &mut out {
        let long = n.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-12);
        *n = n.map(|v| v / long);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ball_is_round_and_closed() {
        let n = 33;
        let solid: Vec<f32> = (0..n * n * n)
            .map(|i| {
                let p = [i / n / n, i / n % n, i % n].map(|v| v as f32 - 16.0);
                10.3 - p.iter().map(|v| v * v).sum::<f32>().sqrt()
            })
            .collect();
        let ball = net(&solid, n);
        for (p, n) in ball.at.iter().zip(normals(&ball.at, &ball.triangles)) {
            let p = p.map(|v| v - 16.0);
            let far = p.iter().map(|v| v * v).sum::<f32>().sqrt();
            assert!((far - 10.3).abs() < 0.2);
            // Normals point away from the middle.
            assert!(p.iter().zip(n).map(|(a, b)| a * b).sum::<f32>() > 9.0);
        }
        // Each side of a triangle belongs to exactly two, one in each direction.
        let mut sides = std::collections::HashSet::new();
        for t in &ball.triangles {
            (0..3).for_each(|k| assert!(sides.insert((t[k], t[(k + 1) % 3]))));
        }
        assert!(sides.iter().all(|(a, b)| sides.contains(&(*b, *a))));
    }
}
