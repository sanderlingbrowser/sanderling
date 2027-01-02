//! Feathers: each one a small bent blade with a shaft, laid over the surface from front to back.

use crate::field::{Field, Look};
use crate::math::{V3, chance};
use crate::mesh::{Corner, Mesh};
use crate::scene::{Eye, Scene};

const MOST_FEATHERS: usize = 14000;
/// How far it is to the nearest eye in the sizes of that eye, from its lids on, that size, and
/// the middle of the eye.
fn nearest_eye(scene: &Scene, at: V3) -> Option<(f32, f32, V3)> {
    let eyes = scene.parts.iter().filter_map(|p| match p.eye {
        Some(Eye::Upper { out, size, .. }) if (at - p.joint).dot(out) > -size * 0.6 => {
            Some((((at - p.joint).length() / size - 1.05).max(0.0), size, p.joint))
        },
        _ => None,
    });
    eyes.min_by(|a, b| a.0.total_cmp(&b.0))
}

/// How wide a feather is along its length, and where the rows of its corners are.
const ROWS: [(f32, f32); 5] = [(0.0, 0.5), (0.35, 0.92), (0.65, 1.0), (0.87, 0.68), (0.97, 0.26)];

pub(crate) struct Ready<'a> {
    pub scene: &'a Scene,
    pub skins: &'a [Field<'a>],
    /// Cells of the surface. Rougher ones get fewer feathers.
    pub cell: f32,
}

/// Where feathers start: no two nearer to each other than their length allows.
pub(crate) fn grow(ready: &Ready, mesh: &mut Mesh, skin_of: &[(usize, usize)]) {
    let mut made = Vec::new();
    let mut seed = 77u32;
    let mut luck = || {
        seed = seed.wrapping_add(1);
        chance(seed.wrapping_mul(0x9E37_79B1))
    };
    for (skin, (from, to)) in skin_of.iter().enumerate() {
        // Every corner in a shuffled order is a place to start; taken places refuse the next.
        let mut starts: Vec<(u32, u32)> = (*from as u32..*to as u32)
            .filter(|c| mesh.corners[*c as usize].plume > 0.004)
            .map(|c| ((luck() * 16_000_000.0) as u32, c))
            .collect();
        starts.sort_unstable();
        let mut taken: std::collections::HashMap<(i32, i32, i32), Vec<(V3, f32)>> =
            Default::default();
        let most = starts.iter().map(|s| mesh.corners[s.1 as usize].plume).fold(0.0, f32::max);
        let grid = (most * 0.5).max(ready.cell);
        for (_, start) in starts {
            let root = mesh.corners[start as usize];
            let mut long = root.plume.max(ready.cell * 2.2);
            // Without a dark middle it is down: thinner, looser and closer together.
            let down = root.feathers < 0.3;
            let lid = ready.scene.parts[root.pulls[0].0 as usize].eye.is_some();
            // Around an eye they are tiny and lie away from it, in rings.
            if let Some((far, size, _)) = nearest_eye(ready.scene, root.at).filter(|_| !lid) {
                if far < 0.02 {
                    continue;
                }
                long = long.min((size * (0.2 + 0.55 * far)).max(ready.cell * 1.6));
            }
            let apart = long * if down { 0.2 } else { 0.36 };
            let cell = |v: f32| (v / grid).floor() as i32;
            let (x, y, z) = (cell(root.at.x), cell(root.at.y), cell(root.at.z));
            let near = |x: i32, y: i32, z: i32| {
                taken.get(&(x, y, z)).is_some_and(|t| {
                    t.iter().any(|(at, other)| (*at - root.at).length() < apart.min(*other))
                })
            };
            if (0..27).any(|i| near(x + i % 3 - 1, y + i / 3 % 3 - 1, z + i / 9 - 1)) {
                continue;
            }
            taken.entry((x, y, z)).or_default().push((root.at, apart));
            made.push((skin, root, long));
            if made.len() == MOST_FEATHERS {
                break;
            }
        }
    }
    for (skin, mut root, long) in made {
        root.open = root.open.max(0.4);
        root.lit = root.lit.max(0.15);
        let field = &ready.skins[skin];
        let away = root.at - ready.scene.parts[root.pulls[0].0 as usize].hair;
        let flow = away - root.normal * away.dot(root.normal);
        if flow.length() < 1e-4 {
            continue;
        }
        let lid = ready.scene.parts[root.pulls[0].0 as usize].eye.is_some();
        let flow = match nearest_eye(ready.scene, root.at).filter(|e| !lid && e.0 < 1.0) {
            Some((far, _, middle)) => {
                let away = root.at - middle;
                let ring = (away - root.normal * away.dot(root.normal)).unit();
                ring.mix(flow.unit(), crate::math::smooth(0.15, 1.0, far))
            },
            None => flow,
        };
        let down = root.feathers < 0.3;
        let stray = (luck() - 0.5) * if down { 0.55 } else { 0.22 };
        let side = root.normal.cross(flow.unit());
        let flow = (flow.unit() + side * stray).unit();
        let long = long * (0.9 + 0.25 * luck());
        let lift = if down { 0.05 + 0.12 * luck() } else { 0.035 + 0.05 * luck() };
        let tone = luck();
        // It follows the surface, and its tip stands off a little.
        let middle = |s: f32| {
            let mut at = root.at + flow * (long * (s - 0.1));
            let normal = field.normal(at, ready.cell * 0.5);
            let high = long * (lift * s + 0.07 * s * s) - long * 0.03 * (1.0 - s);
            at = at - normal * (field.distance(at).clamp(-long, long) - high);
            (at, normal)
        };
        let (half, kind) = if down { (0.17, 2.0) } else { (0.34, 2.5) };
        // A feather of a few pixels needs no bend: three triangles instead of eighteen.
        if long < ready.cell * 8.0 {
            plain(mesh, &root, long * half, tone, kind, middle);
        } else {
            blade(mesh, &root, long * half, tone, kind, middle);
        }
    }
}

/// The long feathers that a figure names one by one.
pub(crate) fn quills(ready: &Ready, mesh: &mut Mesh) {
    for (i, quill) in ready.scene.quills.iter().enumerate() {
        let c = &ready.scene.colors[quill.color];
        let root = Corner {
            at: quill.root,
            pulls: [(quill.part as u8, 1.0), (0, 0.0), (0, 0.0)],
            ..Corner::from(&Look {
                color: c.light,
                second: c.second,
                feathers: c.feathers,
                gloss: c.gloss,
                ..Look::default()
            })
        };
        let way = quill.tip - quill.root;
        let out = (quill.root + way * 0.5) - ready.scene.parts[quill.part].hair;
        let flat = (out - way.unit() * out.dot(way.unit())).unit();
        let long = way.length();
        let middle = |s: f32| {
            let bow = s * (1.0 - s) * 4.0 * long * 0.05;
            (quill.root + way * s + flat * bow, flat)
        };
        // Both sides can be seen.
        blade(mesh, &root, quill.wide * 0.5, chance(i as u32), 3.0, middle);
        let under = |s: f32| {
            let (at, n) = middle(s);
            (at - n * (long * 0.006), -n)
        };
        let pale = V3::all(0.55);
        let root = Corner {
            color: root.color.mix(pale, 0.5),
            second: root.second.mix(pale, 0.35),
            open: root.open * 0.8,
            ..root
        };
        blade(mesh, &root, quill.wide * 0.5, chance(i as u32), 3.0, under);
        // It is still one feather.
        mesh.strands.pop();
    }
}

fn plain(
    mesh: &mut Mesh,
    root: &Corner,
    half: f32,
    tone: f32,
    kind: f32,
    middle: impl Fn(f32) -> (V3, V3),
) {
    let first = mesh.corners.len() as u32;
    let round = if kind < 2.2 { 0.14 } else { 0.38 };
    let (tip, tip_normal) = middle(1.0);
    for (s, wide) in [(0.0, 0.6), (0.72, 0.95)] {
        let (at, normal) = middle(s);
        let side = normal.cross((tip - at).unit()).unit();
        for u in [-1.0f32, 1.0] {
            mesh.corners.push(Corner {
                at: at + side * (u * half * wide),
                normal: (normal + side * (u * round)).unit(),
                blade: (u, s),
                kind,
                long: (tip - middle(0.0).0).length(),
                tone,
                rise: normal * (half * 1.5 * s),
                fur: 0.0,
                plume: 0.0,
                ..*root
            });
        }
    }
    mesh.corners.push(Corner {
        at: tip,
        normal: tip_normal,
        blade: (0.0, 1.0),
        kind,
        long: (tip - middle(0.0).0).length(),
        tone,
        rise: tip_normal * (half * 1.5),
        fur: 0.0,
        plume: 0.0,
        ..*root
    });
    mesh.strands.push(([first, first + 1, first + 4], 1.0 / 0.6));
    for t in [[0, 2, 1], [1, 2, 3], [2, 4, 3]] {
        mesh.triangles.push(t.map(|c| c + first));
    }
}

fn blade(
    mesh: &mut Mesh,
    root: &Corner,
    half: f32,
    tone: f32,
    kind: f32,
    middle: impl Fn(f32) -> (V3, V3),
) {
    let first = mesh.corners.len() as u32;
    let (tip, tip_normal) = middle(1.0);
    for (s, wide) in ROWS {
        let (at, normal) = middle(s);
        let (next, _) = middle(s + 0.05);
        let side = normal.cross((next - at).unit()).unit();
        for u in [-1.0f32, 0.0, 1.0] {
            let drop = if u == 0.0 { 0.0 } else { -half * 0.16 * wide };
            mesh.corners.push(Corner {
                at: at + side * (u * half * wide) + normal * drop,
                // Each feather is a little round across.
                normal: (normal + side * (u * if kind < 2.2 { 0.14 } else { 0.38 })).unit(),
                blade: (u, s),
                kind,
                long: (tip - middle(0.0).0).length(),
                tone,
                rise: normal * (half * 1.5 * s),
                fur: 0.0,
                plume: 0.0,
                ..*root
            });
        }
    }
    mesh.corners.push(Corner {
        at: tip,
        normal: tip_normal,
        blade: (0.0, 1.0),
        kind,
        long: (tip - middle(0.0).0).length(),
        tone,
        rise: tip_normal * (half * 1.5),
        fur: 0.0,
        plume: 0.0,
        ..*root
    });
    let rows = ROWS.len() as u32;
    mesh.strands.push(([first, first + 2, first + rows * 3], 1.0 / ROWS[0].1));
    for r in 0..rows - 1 {
        for u in 0..2 {
            let a = first + r * 3 + u;
            mesh.triangles.push([a, a + 3, a + 1]);
            mesh.triangles.push([a + 1, a + 3, a + 4]);
        }
    }
    let (last, tip) = (first + (rows - 1) * 3, first + rows * 3);
    mesh.triangles.push([last, tip, last + 1]);
    mesh.triangles.push([last + 1, tip, last + 2]);
}
