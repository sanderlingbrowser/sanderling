//! Ready meshes: balls, land, feathers, grass, and a skin over melted shapes.

use crate::math::{Luck, V3, hills, mix, smooth, v3};
use crate::scene::Mesh;

/// A ball with radius 1.
pub fn ball(rings: u32) -> Mesh {
    lump(rings, |_| 1.0)
}

/// A ball whose radius depends on the way from its middle.
pub fn lump(rings: u32, far: impl Fn(V3) -> f32) -> Mesh {
    let mut m = Mesh::default();
    let (rows, sides) = (rings.max(3), rings.max(3) * 2);
    for j in 0..=rows {
        let a = j as f32 / rows as f32 * std::f32::consts::PI;
        for i in 0..sides {
            let b = i as f32 / sides as f32 * std::f32::consts::TAU;
            let d = v3(a.sin() * b.cos(), a.cos(), a.sin() * b.sin());
            m.corner(d * far(d), d, V3::ONE);
        }
    }
    for j in 0..rows {
        for i in 0..sides {
            let (a, b) = (j * sides + i, j * sides + (i + 1) % sides);
            if j > 0 {
                m.triangles.push([a, b, a + sides]);
            }
            if j + 1 < rows {
                m.triangles.push([b, b + sides, a + sides]);
            }
        }
    }
    m.smooth();
    // All corners at a pole are one point.
    for (i, n) in m.normal.iter_mut().enumerate() {
        if (i as u32) < sides {
            *n = V3::UP;
        } else if i as u32 >= rows * sides {
            *n = -V3::UP;
        }
    }
    m
}

/// Ground from `low` to `high` (x and z) with `cells` along x and z. `look` gives the height and
/// the color at x and z.
pub fn land(
    low: (f32, f32),
    high: (f32, f32),
    cells: (u32, u32),
    look: impl Fn(f32, f32) -> (f32, V3) + Sync,
) -> Mesh {
    let (w, h) = (cells.0.max(1), cells.1.max(1));
    let mut m = Mesh::default();
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
    let each = (h + 1).div_ceil(threads);
    let rows: Vec<Vec<(V3, V3)>> = std::thread::scope(|s| {
        let look = &look;
        let made: Vec<_> = (0..threads)
            .map(|t| {
                s.spawn(move || {
                    let mut out = Vec::new();
                    for j in (t * each).min(h + 1)..((t + 1) * each).min(h + 1) {
                        for i in 0..=w {
                            let x = mix(low.0, high.0, i as f32 / w as f32);
                            let z = mix(low.1, high.1, j as f32 / h as f32);
                            let (y, c) = look(x, z);
                            out.push((v3(x, y, z), c));
                        }
                    }
                    out
                })
            })
            .collect();
        made.into_iter()
            .map(|t| t.join().unwrap_or_default())
            .collect()
    });
    for (at, c) in rows.into_iter().flatten() {
        m.corner(at, V3::UP, c);
    }
    for j in 0..h {
        for i in 0..w {
            let a = j * (w + 1) + i;
            m.triangles.push([a, a + w + 1, a + 1]);
            m.triangles.push([a + 1, a + w + 1, a + w + 2]);
        }
    }
    m.smooth();
    m
}

/// A flat band along `way`, seen from both sides. Each step has a point, a half width and a color.
pub fn band(m: &mut Mesh, steps: &[(V3, f32, V3)], face: V3) {
    let first = m.at.len() as u32;
    for (i, (at, half, color)) in steps.iter().enumerate() {
        let before = steps[i.saturating_sub(1)].0;
        let after = steps[(i + 1).min(steps.len() - 1)].0;
        let along = (after - before).unit();
        let side = along.cross(face).unit();
        let normal = side.cross(along).unit();
        m.corner(*at - side * *half, (normal - side * 0.5).unit(), *color);
        m.corner(*at + side * *half, (normal + side * 0.5).unit(), *color);
    }
    for i in 0..steps.len() as u32 - 1 {
        let a = first + i * 2;
        m.triangles.push([a, a + 1, a + 2]);
        m.triangles.push([a + 1, a + 3, a + 2]);
    }
}

/// A round tube through points with radii, closed at both ends.
pub fn tube(m: &mut Mesh, steps: &[(V3, f32, V3)], sides: u32) {
    if steps.len() < 2 {
        return;
    }
    let first = m.at.len() as u32;
    let mut across = V3::ZERO;
    for (i, (at, r, color)) in steps.iter().enumerate() {
        let before = steps[i.saturating_sub(1)].0;
        let after = steps[(i + 1).min(steps.len() - 1)].0;
        let along = (after - before).unit();
        across = across.beside(along);
        if across.length() < 1e-3 {
            across = along.cross(if along.y.abs() < 0.9 {
                V3::UP
            } else {
                v3(1.0, 0.0, 0.0)
            });
        }
        across = across.unit();
        let up = along.cross(across);
        for k in 0..sides {
            let (s, c) = (k as f32 / sides as f32 * std::f32::consts::TAU).sin_cos();
            let n = across * c + up * s;
            m.corner(*at + n * *r, n, *color);
        }
    }
    let n = steps.len() as u32;
    for j in 0..n - 1 {
        for k in 0..sides {
            let a = first + j * sides + k;
            let b = first + j * sides + (k + 1) % sides;
            m.triangles.push([a, b, a + sides]);
            m.triangles.push([b, b + sides, a + sides]);
        }
    }
    for (j, turn) in [(0, true), (n - 1, false)] {
        let (at, _, color) = steps[j as usize];
        let out = if turn {
            steps[0].0 - steps[1].0
        } else {
            at - steps[j as usize - 1].0
        };
        let middle = m.corner(at, out.unit(), color);
        for k in 0..sides {
            let a = first + j * sides + k;
            let b = first + j * sides + (k + 1) % sides;
            m.triangles
                .push(if turn { [middle, b, a] } else { [middle, a, b] });
        }
    }
}

/// How a feather grows. It is 1 long, along z, lies on y = 0 and bends down toward its tip.
#[derive(Clone, Copy, Debug)]
pub struct Feather {
    /// Half its width.
    pub wide: f32,
    /// Barbs on each side.
    pub barbs: u32,
    /// How far the tip bends down.
    pub bend: f32,
    /// 0 holds the barbs together as on a wing, 1 is down.
    pub loose: f32,
    /// How blunt the tip is, 0 to 1.
    pub blunt: f32,
    pub shaft: V3,
    pub inner: V3,
    pub edge: V3,
    /// How wide the edge is, 0 to 1.
    pub edge_wide: f32,
    pub seed: u64,
}

/// A feather with every barb as a thin curved band.
pub fn feather(f: &Feather) -> Mesh {
    let mut m = Mesh::default();
    let mut luck = Luck::new(f.seed);
    let spine = |t: f32| {
        v3(
            0.0,
            0.10 * f.bend * (t * 3.0).sin() * 0.5 - f.bend * t * t,
            t,
        )
    };
    let stem: Vec<_> = (0..=7)
        .map(|i| {
            let t = i as f32 / 7.0;
            (
                spine(t * 0.96) + V3::UP * 0.006,
                mix(0.016, 0.003, t),
                f.shaft,
            )
        })
        .collect();
    band(&mut m, &stem, V3::UP);
    let gap = 1.0 / f.barbs as f32;
    for side in [-1.0f32, 1.0] {
        for i in 0..f.barbs {
            let t = (i as f32 + 0.5 + luck.about() * 0.3) * gap;
            // The outline: narrow at the root, widest past the middle.
            let round = (t.powf(0.55) * (1.0 - t.powf(mix(2.2, 7.0, f.blunt))))
                .max(0.0)
                .sqrt();
            let reach = f.wide * mix(round, 1.0, 0.06) * (1.0 + luck.about() * 0.10 * f.loose);
            let reach = reach * if luck.one() < 0.04 { 0.7 } else { 1.0 };
            let rise = mix(1.05, 0.55, t) + luck.about() * 0.12 * (0.3 + f.loose);
            let root = spine(t * 0.97);
            let curl = luck.about() * 0.4 * f.loose;
            let drop = 0.10 + 0.25 * f.loose * luck.one();
            let along = (spine((t + 0.05).min(1.0)) - spine((t - 0.05).max(0.0))).unit();
            let tone = 1.0 + luck.about() * 0.10;
            let steps: Vec<_> = (0..=4)
                .map(|k| {
                    let s = k as f32 / 4.0;
                    let x = side * reach * s;
                    let z = reach * rise * (s * 0.75 + s * s * 0.55);
                    let y = -drop * reach * s * s + curl * reach * s * s;
                    let past = smooth(
                        1.0 - f.edge_wide,
                        1.0 - f.edge_wide * 0.55,
                        s * round.max(t * t),
                    );
                    let color = f.inner.mix(f.edge, past) * tone;
                    let half = gap * mix(0.62, 0.34, f.loose) * mix(1.0, 0.22, s * s);
                    (root + v3(x, y, 0.0) + along * z, half, color)
                })
                .collect();
            band(&mut m, &steps, v3(0.0, 1.0, 0.12 * side));
        }
    }
    m
}

/// A blade of grass, 1 high, that leans toward z.
pub fn blade(wide: f32, lean: f32, root: V3, tip: V3) -> Mesh {
    let mut m = Mesh::default();
    let steps: Vec<_> = (0..=6)
        .map(|i| {
            let t = i as f32 / 6.0;
            let half = wide * (1.0 - t * t).max(0.02) * mix(0.75, 1.0, smooth(0.0, 0.3, t));
            (
                v3(0.0, t - 0.25 * lean * t * t, lean * t * t),
                half,
                root.mix(tip, t),
            )
        })
        .collect();
    band(&mut m, &steps, v3(0.0, 0.0, 1.0));
    m
}

/// A pebble or a grain, about 1 in radius.
pub fn stone(seed: u64, rings: u32) -> Mesh {
    let mut luck = Luck::new(seed);
    let by = v3(luck.one() * 50.0, luck.one() * 50.0, luck.one() * 50.0);
    let size = v3(1.0, luck.between(0.55, 0.9), luck.between(0.7, 1.0));
    let mut m = lump(rings, |d| {
        let d = (d.times(size)) * (0.72 + 0.56 * hills(d * 1.3 + by, 3));
        d.length()
    });
    m.smooth();
    m
}

/// The skin where `inside` is 0: below 0 is in, above 0 is out, in about the metres to the skin.
/// `cell` is the size of its triangles.
pub fn skin(low: V3, high: V3, cell: f32, inside: impl Fn(V3) -> f32 + Sync) -> Mesh {
    let size = high - low;
    let n = [size.x, size.y, size.z].map(|s| ((s / cell).ceil() as usize + 1).clamp(2, 512));
    let (w, h, d) = (n[0], n[1], n[2]);
    let point = |i: usize, j: usize, k: usize| low + v3(i as f32, j as f32, k as f32) * cell;
    let mut values = vec![0.0f32; w * h * d];
    std::thread::scope(|s| {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        let each = d.div_ceil(threads);
        for (t, part) in values.chunks_mut(each * w * h).enumerate() {
            let (inside, point) = (&inside, &point);
            s.spawn(move || {
                for (i, v) in part.iter_mut().enumerate() {
                    *v = inside(point(i % w, i / w % h, t * each + i / (w * h)));
                }
            });
        }
    });
    let at = |i: usize, j: usize, k: usize| k * w * h + j * w + i;
    let mut m = Mesh::default();
    let mut names = vec![u32::MAX; w * h * d];
    for k in 0..d - 1 {
        for j in 0..h - 1 {
            for i in 0..w - 1 {
                let c = |a: usize| values[at(i + (a & 1), j + (a >> 1 & 1), k + (a >> 2))];
                let (mut sum, mut cuts) = (V3::ZERO, 0.0);
                for (a, b) in [
                    (0, 1),
                    (2, 3),
                    (4, 5),
                    (6, 7),
                    (0, 2),
                    (1, 3),
                    (4, 6),
                    (5, 7),
                    (0, 4),
                    (1, 5),
                    (2, 6),
                    (3, 7),
                ] {
                    let (p, q) = (c(a), c(b));
                    if (p < 0.0) != (q < 0.0) {
                        let t = p / (p - q);
                        let corner =
                            |a: usize| v3((a & 1) as f32, (a >> 1 & 1) as f32, (a >> 2) as f32);
                        sum += corner(a).mix(corner(b), t);
                        cuts += 1.0;
                    }
                }
                if cuts > 0.0 {
                    let p = point(i, j, k) + sum * (cell / cuts);
                    let e = cell * 0.5;
                    let slope = |d: V3| inside(p + d * e) - inside(p - d * e);
                    let normal = v3(
                        slope(v3(1.0, 0.0, 0.0)),
                        slope(V3::UP),
                        slope(v3(0.0, 0.0, 1.0)),
                    );
                    names[at(i, j, k)] = m.corner(p, normal.unit(), V3::ONE);
                }
            }
        }
    }
    for k in 1..d - 1 {
        for j in 1..h - 1 {
            for i in 1..w - 1 {
                let here = values[at(i, j, k)] < 0.0;
                for (next, four) in [
                    (
                        at(i + 1, j, k),
                        [(0, 0, 0), (0, 1, 0), (0, 1, 1), (0, 0, 1)],
                    ),
                    (
                        at(i, j + 1, k),
                        [(0, 0, 0), (0, 0, 1), (1, 0, 1), (1, 0, 0)],
                    ),
                    (
                        at(i, j, k + 1),
                        [(0, 0, 0), (1, 0, 0), (1, 1, 0), (0, 1, 0)],
                    ),
                ] {
                    if here == (values[next] < 0.0) {
                        continue;
                    }
                    let q = four.map(|(a, b, c)| names[at(i - a, j - b, k - c)]);
                    if q.contains(&u32::MAX) {
                        continue;
                    }
                    let [a, b, c, e] = q;
                    if here {
                        m.triangles.push([a, b, c]);
                        m.triangles.push([a, c, e]);
                    } else {
                        m.triangles.push([a, c, b]);
                        m.triangles.push([a, e, c]);
                    }
                }
            }
        }
    }
    m
}
