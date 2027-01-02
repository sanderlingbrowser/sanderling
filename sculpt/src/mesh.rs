//! Turns the shapes into triangles, once. Done away from the window's thread.

use crate::field::{Field, Look, distance};
use crate::math::{V3, v3};
use crate::scene::{Scene, Surface, Use};

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Corner {
    pub at: V3,
    pub normal: V3,
    pub color: V3,
    pub second: V3,
    pub speckles: f32,
    pub feathers: f32,
    pub gloss: f32,
    pub glow: f32,
    pub surface: Surface,
    pub fur: f32,
    pub plume: f32,
    /// On a feather: across from -1 to 1, and along from 0 to 1.
    pub blade: (f32, f32),
    /// 0 is surface, 2 a feather, 3 a long one.
    pub kind: f32,
    /// How long that feather is.
    pub long: f32,
    /// Differs from feather to feather.
    pub tone: f32,
    /// Where it goes when feathers stand up.
    pub rise: V3,
    pub panels: f32,
    /// How much of the sky it sees, and of the main light.
    pub open: f32,
    pub lit: f32,
    /// How much it sticks out, above 0, or lies in a fold, below 0.
    pub edge: f32,
    pub pulls: [(u8, f32); 3],
}

impl From<&Look> for Corner {
    fn from(look: &Look) -> Corner {
        Corner {
            color: look.color,
            second: look.second,
            speckles: look.speckles,
            feathers: look.feathers,
            gloss: look.gloss,
            glow: look.glow,
            surface: look.surface,
            fur: look.fur,
            plume: look.plume,
            panels: look.panels,
            open: 1.0,
            lit: 1.0,
            ..Corner::default()
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Mesh {
    pub corners: Vec<Corner>,
    pub triangles: Vec<[u32; 3]>,
    /// Hairs and feathers: both sides of the root, the tip, and how wide the widest place is
    /// compared to the root.
    pub strands: Vec<([u32; 3], f32)>,
}

const BLOCK: usize = 8;

/// One processor stays free for whoever waits for the figure.
fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1).max(1))
}

/// The cells of a figure along its longest side.
pub(crate) fn build(scene: &Scene, detail: usize) -> (Mesh, Option<Ground>) {
    let detail = detail.clamp(16, 200);
    // Everything that melts together first, then each part with its own surface.
    let mut skins = vec![Field {
        shapes: scene.shapes.iter().filter(|s| !scene.parts[s.part].loose).collect(),
    }];
    for (at, part) in scene.parts.iter().enumerate() {
        if part.loose {
            skins.push(Field { shapes: scene.shapes.iter().filter(|s| s.part == at).collect() });
        }
    }
    skins.retain(|f| f.shapes.iter().any(|s| s.used == Use::Add));
    let boxes: Vec<(V3, V3)> = skins.iter().map(bounds).collect();
    let (mut low, mut high) = boxes[0];
    for b in &boxes {
        low = low.min(b.0);
        high = high.max(b.1);
    }
    let whole = (high - low).largest();
    let mut mesh = Mesh::default();
    let mut skin_of = Vec::new();
    for (skin, (low, high)) in skins.iter().zip(&boxes) {
        let before = mesh.corners.len();
        let size = (*high - *low).largest();
        // Small things, such as eyes, get finer cells, but not as many as the body.
        let cells = ((size / whole).sqrt() * detail as f32).clamp(14.0, detail as f32);
        cover(scene, skin, *low, *high, size / cells, &mut mesh);
        skin_of.push((before, mesh.corners.len()));
    }
    let reach = whole * 0.16;
    let open = |p: V3, n: V3, own: f32| {
        let mut hidden = 0.0;
        let mut weight = 1.0;
        for i in 1..=5 {
            let far = reach * i as f32 / 5.0;
            let q = p + n * (far + own);
            let mut d = skins.iter().map(|f| f.distance(q)).fold(f32::MAX, f32::min);
            if scene.ground.is_some() {
                d = d.min(q.y.max(0.0));
            }
            hidden += (far - d.min(far)).max(0.0) / far * weight;
            weight *= 0.75;
        }
        (1.0 - hidden / 3.05 * 1.15).clamp(0.05, 1.0)
    };
    let lit = |p: V3, n: V3, soft: f32| {
        let mut free = 1.0f32;
        let mut far = whole * 0.03;
        let from = p + n * (whole * 0.012);
        for _ in 0..28 {
            let d = skins
                .iter()
                .map(|f| f.distance(from + scene.light * far))
                .fold(f32::MAX, f32::min);
            free = free.min(0.5 + 0.5 * soft * d / far);
            if free <= 0.0 || far > whole * 1.5 {
                break;
            }
            far += d.clamp(whole * 0.012, whole * 0.15);
        }
        let free = free.clamp(0.0, 1.0);
        free * free * (3.0 - 2.0 * free)
    };
    let ready = crate::plume::Ready { scene, skins: &skins, cell: whole / detail as f32 };
    let bare = mesh.corners.len();
    crate::plume::quills(&ready, &mut mesh);
    for (skin, (from, to)) in skins.iter().zip(&skin_of) {
        let step = whole * 0.018;
        let corners = &mut mesh.corners[*from..*to];
        let each = corners.len().div_ceil(threads()).max(1);
        std::thread::scope(|scope| {
            for corners in corners.chunks_mut(each) {
                scope.spawn(move || {
                    for c in corners {
                        if matches!(c.surface, Surface::Plain | Surface::Eye) {
                            continue;
                        }
                        let side = c.normal.cross(if c.normal.y.abs() < 0.8 { v3(0., 1., 0.) } else { v3(1., 0., 0.) });
                        let side = side.unit();
                        let other = c.normal.cross(side);
                        let around = [side, -side, other, -other].map(|w| skin.distance(c.at + w * step));
                        c.edge = (around.iter().sum::<f32>() / (4.0 * step)).clamp(-1.0, 1.0);
                    }
                });
            }
        });
    }
    // By far the most work, and each corner is on its own.
    let each = mesh.corners.len().div_ceil(threads()).max(1);
    std::thread::scope(|scope| {
        for corners in mesh.corners.chunks_mut(each) {
            let (open, lit) = (&open, &lit);
            scope.spawn(move || {
                for corner in corners {
                    corner.open = open(corner.at, corner.normal, 0.0);
                    corner.lit = lit(corner.at, corner.normal, 7.0);
                }
            });
        }
    });
    // Feathers on the surface take the light of their root, so they come after it.
    for c in &mut mesh.corners[bare..] {
        c.open = c.open.max(0.4);
        c.lit = c.lit.max(0.15);
    }
    crate::plume::grow(&ready, &mut mesh, &skin_of);
    crate::fur::grow(scene, &mut mesh, whole / detail as f32);
    let ground = scene.ground.map(|(color, radius)| {
        const SIDE: usize = 56;
        let c = &scene.colors[color];
        let mut ground = Mesh::default();
        for j in 0..=SIDE {
            for i in 0..=SIDE {
                let at = v3(
                    (i as f32 / SIDE as f32 * 2.0 - 1.0) * radius,
                    0.0,
                    (j as f32 / SIDE as f32 * 2.0 - 1.0) * radius,
                );
                let up = v3(0.0, 1.0, 0.0);
                ground.corners.push(Corner {
                    at,
                    normal: up,
                    color: c.light,
                    second: c.second,
                    speckles: c.speckles,
                    gloss: c.gloss,
                    open: ground_open(&skins, at, whole),
                    lit: lit(at, up, 5.0),
                    ..Corner::default()
                });
                if i < SIDE && j < SIDE {
                    let a = (j * (SIDE + 1) + i) as u32;
                    let b = a + SIDE as u32 + 1;
                    ground.triangles.push([a, b, a + 1]);
                    ground.triangles.push([a + 1, b, b + 1]);
                }
            }
        }
        Ground { mesh: ground, radius }
    });
    (mesh, ground)
}

pub(crate) struct Ground {
    pub mesh: Mesh,
    pub radius: f32,
}

fn ground_open(skins: &[Field], at: V3, whole: f32) -> f32 {
    let mut hidden = 0.0;
    let mut weight = 1.0;
    for i in 1..=5 {
        let far = whole * 0.3 * i as f32 / 5.0;
        let d = skins
            .iter()
            .map(|f| f.distance(at + v3(0.0, far, 0.0)))
            .fold(f32::MAX, f32::min);
        hidden += (far - d.min(far)).max(0.0) / far * weight;
        weight *= 0.8;
    }
    (1.0 - hidden / 3.4).clamp(0.05, 1.0)
}

fn bounds(field: &Field) -> (V3, V3) {
    let mut low = V3::all(f32::MAX);
    let mut high = V3::all(-f32::MAX);
    let mut blend = 0.0f32;
    for shape in field.shapes.iter().filter(|s| s.used == Use::Add) {
        let (a, b) = shape.bounds();
        low = low.min(a);
        high = high.max(b);
        blend = blend.max(shape.blend);
    }
    let more = V3::all(blend * 0.25 + (high - low).largest() * 0.03);
    (low - more, high + more)
}

/// Surface nets: one corner for each cell that the surface crosses, moved onto it exactly.
fn cover(scene: &Scene, field: &Field, low: V3, high: V3, cell: f32, mesh: &mut Mesh) {
    let count = |v: f32| ((v / cell).ceil() as usize + 2).div_ceil(BLOCK) * BLOCK;
    let size = high - low;
    let (nx, ny, nz) = (count(size.x), count(size.y), count(size.z));
    let point = |x: usize, y: usize, z: usize| {
        low + v3(x as f32 - 0.5, y as f32 - 0.5, z as f32 - 0.5) * cell
    };
    let index = |x: usize, y: usize, z: usize| (z * (ny + 1) + y) * (nx + 1) + x;
    let mut far = vec![0.0f32; (nx + 1) * (ny + 1) * (nz + 1)];
    let radius = cell * (BLOCK as f32 * 0.5 + 0.5) * 1.75;
    // Slabs of blocks, taken by whoever is free: where the figure is, there is more to do.
    let layer = (nx + 1) * (ny + 1);
    let slabs = std::sync::Mutex::new(far.chunks_mut(layer * BLOCK).enumerate());
    std::thread::scope(|scope| {
        for _ in 0..threads() {
            scope.spawn(|| {
                loop {
                    let Some((slab, far)) = slabs.lock().unwrap().next() else { return };
                    let bz = slab * BLOCK;
                    for by in (0..=ny).step_by(BLOCK) {
                        for bx in (0..=nx).step_by(BLOCK) {
                            let middle = low + v3(bx as f32, by as f32, bz as f32) * cell
                                + V3::all(cell * (BLOCK as f32 * 0.5 - 1.0));
                            let here = field.distance(middle);
                            let crossed = here.abs() < radius * 1.5;
                            let near =
                                if crossed { field.near(middle, radius) } else { Vec::new() };
                            for z in bz..(bz + BLOCK).min(nz + 1) {
                                for y in by..(by + BLOCK).min(ny + 1) {
                                    for x in bx..(bx + BLOCK).min(nx + 1) {
                                        far[index(x, y, z - bz)] = if crossed {
                                            distance(&near, point(x, y, z))
                                        } else {
                                            here
                                        };
                                    }
                                }
                            }
                        }
                    }
                }
            });
        }
    });
    let mut corner_of = vec![u32::MAX; far.len()];
    let layer_of = |z: usize| {
        let mut made = Vec::new();
        for y in 0..ny {
            for x in 0..nx {
                let mut d = [0.0; 8];
                let mut inside = 0;
                for (i, d) in d.iter_mut().enumerate() {
                    *d = far[index(x + (i & 1), y + (i >> 1 & 1), z + (i >> 2))];
                    inside += (*d < 0.0) as usize;
                }
                if inside == 0 || inside == 8 {
                    continue;
                }
                let mut sum = V3::default();
                let mut crossings = 0.0;
                for i in 0..8usize {
                    for axis in [1, 2, 4] {
                        let j = i | axis;
                        if i & axis != 0 || (d[i] < 0.0) == (d[j] < 0.0) {
                            continue;
                        }
                        let t = d[i] / (d[i] - d[j]);
                        let at = |i: usize| {
                            v3((i & 1) as f32, (i >> 1 & 1) as f32, (i >> 2) as f32)
                        };
                        sum = sum + at(i).mix(at(j), t);
                        crossings += 1.0;
                    }
                }
                let start = point(x, y, z) + sum * (cell / crossings);
                let mut at = start;
                for _ in 0..2 {
                    let normal = field.normal(at, cell * 0.25);
                    let step = field.distance(at).clamp(-cell * 0.5, cell * 0.5);
                    at = at - normal * step;
                }
                let look = field.look(scene, at);
                made.push((index(x, y, z), Corner {
                    at,
                    normal: field.normal(at, cell * 0.35),
                    pulls: field.pulls(at),
                    ..Corner::from(&look)
                }));
            }
        }
        made
    };
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut layers: Vec<(usize, Vec<(usize, Corner)>)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads())
            .map(|_| {
                scope.spawn(|| {
                    let mut own = Vec::new();
                    loop {
                        let z = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if z >= nz {
                            return own;
                        }
                        own.push((z, layer_of(z)));
                    }
                })
            })
            .collect();
        workers.into_iter().flat_map(|worker| worker.join().unwrap()).collect()
    });
    // In the same order as one thread would make them.
    layers.sort_by_key(|(z, _)| *z);
    for (cell, corner) in layers.into_iter().flat_map(|(_, made)| made) {
        corner_of[cell] = mesh.corners.len() as u32;
        mesh.corners.push(corner);
    }
    let mut four = |a: usize, b: usize, c: usize, d: usize, turned: bool| {
        let q = [corner_of[a], corner_of[b], corner_of[c], corner_of[d]];
        if q.contains(&u32::MAX) {
            return;
        }
        let q = if turned { q } else { [q[0], q[3], q[2], q[1]] };
        mesh.triangles.push([q[0], q[1], q[2]]);
        mesh.triangles.push([q[0], q[2], q[3]]);
    };
    for z in 1..nz {
        for y in 1..ny {
            for x in 1..nx {
                let here = far[index(x, y, z)] < 0.0;
                let i = index(x, y, z);
                let (sx, sy, sz) = (1, nx + 1, (nx + 1) * (ny + 1));
                if here != (far[i + sx] < 0.0) {
                    four(i, i - sy, i - sy - sz, i - sz, here);
                }
                if here != (far[i + sy] < 0.0) {
                    four(i, i - sz, i - sz - sx, i - sx, here);
                }
                if here != (far[i + sz] < 0.0) {
                    four(i, i - sx, i - sx - sy, i - sy, here);
                }
            }
        }
    }
}
