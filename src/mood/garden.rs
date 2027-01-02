//! A garden that somebody has planted: beds with tulips and roses on both sides of a stone path, a
//! picket fence with an arch, a shed and a watering can. The land is only its background.

use std::f32::consts::{PI, TAU};

use sanderling_film::{Luck, Mesh, Scene, Surface, Thing, V3, make, mix, v3};

use super::land::{BEDS, FENCE, Land};
use super::trees::leaf;

const LEAF: V3 = v3(0.085, 0.20, 0.045);
const STEM: V3 = v3(0.13, 0.25, 0.06);
const PAINT: V3 = v3(0.80, 0.79, 0.75);

/// To the right as it is seen, up, and away.
fn at(right: f32, up: f32, away: f32) -> V3 {
    v3(-right, up, away)
}

/// A petal as a part of an egg around `up`, that bends outward at its tip by `flare`.
struct Petal {
    turn: f32,
    round: f32,
    long: f32,
    /// How far it reaches around the egg to each side.
    half: f32,
    flare: f32,
    low: V3,
    high: V3,
}

fn petal(mesh: &mut Mesh, root: V3, up: V3, petal: &Petal) {
    const ACROSS: u32 = 6;
    const ALONG: u32 = 8;
    let right = up.cross(if up.x.abs() < 0.8 { v3(1.0, 0.0, 0.0) } else { v3(0.0, 0.0, 1.0) }).unit();
    let ahead = right.cross(up);
    let first = mesh.at.len() as u32;
    for step in 0..=ALONG {
        let part = step as f32 / ALONG as f32;
        let round = petal.round * (PI * (0.10 + 0.66 * part)).sin() * (1.0 + petal.flare * part * part * part);
        let half = petal.half * (PI * (0.20 + 0.79 * part)).sin().max(0.0).powf(0.55);
        for column in 0..=ACROSS {
            let side = column as f32 / ACROSS as f32 * 2.0 - 1.0;
            let turn = petal.turn + side * half;
            let out = right * turn.cos() + ahead * turn.sin();
            // The sides of the tip are a bit lower than its middle.
            let high = petal.long * (part - 0.10 * side * side * part);
            let place = root + up * high + out * round;
            let color = petal.low.mix(petal.high, part) * mix(1.0, 0.86, side.abs());
            mesh.corner(place, (out + up * 0.15).unit(), color);
        }
    }
    for step in 0..ALONG {
        for column in 0..ACROSS {
            let a = first + step * (ACROSS + 1) + column;
            mesh.triangles.push([a, a + 1, a + ACROSS + 1]);
            mesh.triangles.push([a + 1, a + ACROSS + 2, a + ACROSS + 1]);
        }
    }
}

/// Surface 0 is green, and 1 is petals. Half a metre high.
fn tulip(seed: u64, color: V3) -> Mesh {
    let mut luck = Luck::new(seed);
    let mut mesh = Mesh::default();
    let lean = v3(luck.about(), 0.0, luck.about()) * 0.05;
    let stem = |part: f32| lean * (part * part) + V3::UP * (0.42 * part);
    let steps: Vec<_> = (0..=7).map(|step| step as f32 / 7.0).map(|part| (stem(part), 0.0048, STEM)).collect();
    make::tube(&mut mesh, &steps, 6);
    for one in 0..3 {
        let turn = one as f32 * 2.2 + luck.between(-0.4, 0.4);
        let out = v3(turn.cos(), 0.0, turn.sin());
        let along = out * luck.between(0.10, 0.17) + V3::UP * luck.between(0.24, 0.32);
        let face = V3::UP.beside(along.unit()).unit();
        leaf(&mut mesh, stem(0.04 + 0.05 * one as f32), along, 0.055, face, out, v3(0.10, 0.215, 0.085), 9);
    }
    let green = mesh.triangles.len();
    let up = (lean * 2.5 + V3::UP).unit();
    let open = luck.between(-0.10, 0.28);
    for one in 0..6 {
        let outer = one % 2 == 0;
        petal(&mut mesh, stem(1.0), up, &Petal {
            turn: one as f32 * TAU / 6.0 + luck.between(-0.07, 0.07),
            round: if outer { 0.0335 } else { 0.029 },
            long: luck.between(0.066, 0.076),
            half: 0.80,
            flare: open,
            low: color.mix(v3(0.85, 0.72, 0.25), 0.35),
            high: color * luck.between(0.9, 1.1),
        });
    }
    mesh.surface = vec![1; mesh.triangles.len()];
    mesh.surface[..green].fill(0);
    mesh
}

fn rose(mesh: &mut Mesh, root: V3, up: V3, size: f32, color: V3, luck: &mut Luck) {
    let turn = luck.between(0.0, TAU);
    for one in 0..17 {
        let part = one as f32 / 16.0;
        petal(mesh, root + up * (size * 0.16 * (1.0 - part)), up, &Petal {
            turn: turn + one as f32 * 2.4,
            round: size * mix(0.10, 0.52, part.powf(0.8)),
            long: size * mix(0.62, 0.42, part),
            half: mix(1.25, 0.72, part),
            flare: mix(0.0, 0.85, part * part),
            low: color * mix(0.55, 0.9, part),
            high: color * mix(0.85, 1.12, part),
        });
    }
}

/// Five small leaves on a twig, as roses have them.
fn rose_leaf(mesh: &mut Mesh, root: V3, along: V3, round: V3, luck: &mut Luck) {
    let color = LEAF * luck.between(0.75, 1.35);
    let side = along.cross(V3::UP).unit();
    for (place, turn) in [(0.35, 1.0), (0.35, -1.0), (0.7, 1.0), (0.7, -1.0), (1.0, 0.0)] {
        let way = (along.unit() * if turn == 0.0 { 1.0 } else { 0.55 } + side * turn + V3::UP * luck.between(-0.2, 0.25)).unit();
        let long = along.length() * luck.between(0.42, 0.55);
        leaf(mesh, root + along * place, way * long, long * 0.34, V3::UP.beside(way).unit(), round, color, 5);
    }
}

/// A rose bush, about 1 high.
fn bush(seed: u64, color: V3) -> Mesh {
    let mut luck = Luck::new(seed);
    let mut mesh = Mesh::default();
    let mut tips = Vec::new();
    for one in 0..11 {
        let turn = one as f32 * 2.4 + luck.between(-0.3, 0.3);
        let out = v3(turn.cos(), 0.0, turn.sin()) * mix(0.06, 0.44, (one as f32 / 10.0).sqrt()) * luck.between(0.85, 1.1);
        let high = mix(0.98, 0.58, one as f32 / 10.0) * luck.between(0.88, 1.04);
        let way = |part: f32| out * part.powf(0.8) + V3::UP * (high * part);
        let steps: Vec<_> = (0..=6).map(|step| step as f32 / 6.0).map(|part| (way(part), mix(0.011, 0.004, part), v3(0.11, 0.13, 0.045))).collect();
        make::tube(&mut mesh, &steps, 5);
        tips.push(way(1.0));
    }
    for _ in 0..210 {
        // On the outside of a round whole, a few inside of it.
        let turn = luck.between(0.0, TAU);
        let high = luck.between(-0.55, 1.0);
        let wide = (1.0 - high * high).max(0.0).sqrt();
        let round = v3(turn.cos() * wide, high, turn.sin() * wide);
        let root = V3::UP * 0.52 + round.times(v3(0.44, 0.40, 0.44)) * luck.between(0.62, 1.0);
        let along = (round + V3::UP * 0.2 + v3(luck.about(), luck.about(), luck.about()) * 0.5).unit() * luck.between(0.09, 0.14);
        rose_leaf(&mut mesh, root, along, round, &mut luck);
    }
    let green = mesh.triangles.len();
    for tip in tips.iter().copied() {
        let up = (v3(tip.x, 0.0, tip.z) * 1.5 + V3::UP * 0.7 + v3(luck.about(), 0.0, luck.about()) * 0.3).unit();
        rose(&mut mesh, tip + up * 0.01, up, luck.between(0.085, 0.115), color, &mut luck);
    }
    for _ in 0..16 {
        let turn = luck.between(0.0, TAU);
        let high = luck.between(-0.1, 0.9);
        let wide = (1.0 - high * high).sqrt();
        let round = v3(turn.cos() * wide, high, turn.sin() * wide);
        let root = V3::UP * 0.52 + round.times(v3(0.46, 0.42, 0.46));
        rose(&mut mesh, root, (round + V3::UP * 0.35).unit(), luck.between(0.06, 0.11), color, &mut luck);
    }
    mesh.surface = vec![1; mesh.triangles.len()];
    mesh.surface[..green].fill(0);
    mesh
}

/// A board: a flat outline that is `thick` along `deep`. Points go around it, from `origin` along
/// `right` and `up`.
fn board(mesh: &mut Mesh, origin: V3, right: V3, up: V3, outline: &[[f32; 2]], thick: f32, color: V3) {
    let deep = right.cross(up).unit();
    let place = |[x, y]: [f32; 2], side: f32| origin + right * x + up * y + deep * (side * thick / 2.0);
    for side in [-1.0, 1.0] {
        let first = mesh.at.len() as u32;
        for point in outline {
            mesh.corner(place(*point, side), deep * side, color);
        }
        for one in 1..outline.len() as u32 - 1 {
            mesh.triangles.push(if side > 0.0 { [first, first + one, first + one + 1] } else { [first, first + one + 1, first + one] });
        }
    }
    for (one, from) in outline.iter().enumerate() {
        let to = outline[(one + 1) % outline.len()];
        let normal = (right * (to[1] - from[1]) - up * (to[0] - from[0])).unit();
        let first = mesh.at.len() as u32;
        for (point, side) in [(*from, -1.0), (to, -1.0), (to, 1.0), (*from, 1.0)] {
            mesh.corner(place(point, side), normal, color * 0.96);
        }
        mesh.triangles.push([first, first + 1, first + 2]);
        mesh.triangles.push([first, first + 2, first + 3]);
    }
}

fn square(wide: f32, high: f32) -> [[f32; 2]; 4] {
    [[0.0, 0.0], [wide, 0.0], [wide, high], [0.0, high]]
}

const X: V3 = v3(1.0, 0.0, 0.0);
const Z: V3 = v3(0.0, 0.0, 1.0);

/// How long a piece of the fence is.
const PIECE: f32 = 1.8;

fn fence(seed: u64) -> Mesh {
    let mut luck = Luck::new(seed);
    let mut mesh = Mesh::default();
    for high in [0.26, 0.70] {
        board(&mut mesh, v3(0.0, high, 0.03), X, V3::UP, &square(PIECE, 0.07), 0.03, PAINT * 0.92);
    }
    board(&mut mesh, v3(-0.045, 0.0, 0.055), X, V3::UP, &[[0.0, 0.0], [0.09, 0.0], [0.09, 1.03], [0.045, 1.09], [0.0, 1.03]], 0.09, PAINT * 0.95);
    for one in 0..13 {
        let left = 0.085 + one as f32 * 0.131;
        let high = 0.93 + luck.about() * 0.008;
        let lean = luck.about() * 0.008;
        let outline = [[0.0, 0.05], [0.078, 0.05], [0.078, high - 0.06], [0.039, high], [0.0, high - 0.06]];
        board(&mut mesh, v3(left, 0.0, 0.0), X, (V3::UP + X * lean).unit(), &outline, 0.02, PAINT * luck.between(0.90, 1.0));
    }
    mesh
}

/// Over the path where it leaves the garden, with roses on it. Surface 0 is wood, 1 green, 2 petals.
fn arch(seed: u64) -> Mesh {
    let mut luck = Luck::new(seed);
    let mut mesh = Mesh::default();
    let (half, side, deep) = (0.78, 1.65, 0.28);
    let line = |part: f32| {
        // Up, over in half a round, and down.
        let (up, over) = (side, PI * half);
        let far = part * (2.0 * up + over);
        match far {
            far if far < up => (v3(-half, far, 0.0), v3(-1.0, 0.0, 0.0)),
            far if far < up + over => {
                let turn = (far - up) / half;
                let out = v3(-turn.cos(), turn.sin(), 0.0);
                (v3(0.0, up, 0.0) + out * half, out)
            }
            far => (v3(half, 2.0 * up + over - far, 0.0), v3(1.0, 0.0, 0.0)),
        }
    };
    for z in [-deep, deep] {
        let steps: Vec<_> = (0..=60).map(|step| (line(step as f32 / 60.0).0 + Z * z, 0.026, PAINT)).collect();
        make::tube(&mut mesh, &steps, 8);
    }
    for step in 1..30 {
        let (place, _) = line(step as f32 / 30.0);
        make::tube(&mut mesh, &[(place - Z * deep, 0.013, PAINT), (place + Z * deep, 0.013, PAINT)], 6);
    }
    let wood = mesh.triangles.len();
    for _ in 0..1100 {
        let part = luck.one();
        // More of them where they have grown longest.
        let (place, out) = line(part);
        let root = place + Z * luck.between(-deep, deep) * 1.15 + out * luck.between(-0.05, 0.13) + v3(luck.about(), luck.about(), 0.0) * 0.05;
        let along = (out * 0.8 + v3(luck.about(), luck.about(), luck.about())).unit() * luck.between(0.09, 0.15);
        rose_leaf(&mut mesh, root, along, out, &mut luck);
    }
    let green = mesh.triangles.len();
    for _ in 0..150 {
        let (place, out) = line(luck.one());
        let z = luck.between(-1.0, 1.0);
        let up = (out + Z * (z * 1.3) + V3::UP * 0.2).unit();
        rose(&mut mesh, place + Z * (z * deep * 1.1) + out * 0.11, up, luck.between(0.08, 0.12), v3(0.88, 0.42, 0.50), &mut luck);
    }
    mesh.surface = vec![2; mesh.triangles.len()];
    mesh.surface[..green].fill(1);
    mesh.surface[..wood].fill(0);
    mesh
}

/// 2.2 wide and 1.9 deep, with its door toward -z. Surface 0 is wood, and 1 is glass.
fn shed(seed: u64) -> Mesh {
    let mut luck = Luck::new(seed);
    let mut mesh = Mesh::default();
    let (wide, deep, wall, top) = (2.2f32, 1.9f32, 1.85f32, 2.65f32);
    let paint = v3(0.075, 0.145, 0.135);
    let planks = 16;
    let plank = wide / planks as f32;
    for z in [0.0, deep] {
        for one in 0..planks {
            let left = one as f32 * plank;
            let roof = |x: f32| wall + (top - wall) * (1.0 - (2.0 * x / wide - 1.0).abs());
            let right = left + plank - 0.008;
            let outline = [[left, 0.0], [right, 0.0], [right, roof(right)], [left, roof(left)]];
            board(&mut mesh, v3(-wide / 2.0, 0.0, z), X, V3::UP, &outline, 0.025, paint * luck.between(0.82, 1.15));
        }
    }
    for x in [-wide / 2.0, wide / 2.0] {
        for one in 0..14 {
            let plank = deep / 14.0;
            board(&mut mesh, v3(x, 0.0, one as f32 * plank), Z, V3::UP, &square(plank - 0.008, wall), 0.025, paint * luck.between(0.82, 1.15));
        }
    }
    // Shingles, row over row.
    let long = ((top - wall).powi(2) + (wide / 2.0).powi(2)).sqrt() + 0.16;
    for side in [-1.0, 1.0] {
        let down = v3(side * wide / 2.0, wall - top, 0.0).unit();
        let out = v3(side * (top - wall), wide / 2.0, 0.0).unit();
        for row in 0..11 {
            let mut z = -0.16 - luck.between(0.0, 0.1);
            while z < deep + 0.16 {
                let across = luck.between(0.10, 0.19);
                let start = v3(0.0, top + 0.02, z) + down * (row as f32 * long / 11.0) + out * 0.028;
                let tone = v3(0.20, 0.155, 0.125) * luck.between(0.65, 1.2);
                board(&mut mesh, start, Z, (down - out * 0.10).unit(), &square(across - 0.006, long / 11.0 + 0.05 + luck.about() * 0.008), 0.016, tone);
                z += across;
            }
        }
    }
    let trim = PAINT * 0.9;
    let front = -0.025;
    for (left, low, across, high) in [(-0.80, 0.0, 0.07, 1.78), (-0.03, 0.0, 0.07, 1.78), (-0.80, 1.71, 0.84, 0.07), (0.30, 0.92, 0.62, 0.05), (0.30, 1.47, 0.62, 0.05), (0.30, 0.92, 0.05, 0.60), (0.87, 0.92, 0.05, 0.60), (0.585, 0.92, 0.03, 0.58), (0.30, 1.19, 0.62, 0.03), (-1.13, 0.0, 0.08, 1.87), (1.05, 0.0, 0.08, 1.87)] {
        board(&mut mesh, v3(left, low, front), X, V3::UP, &square(across, high), 0.03, trim);
    }
    for one in 0..5 {
        board(&mut mesh, v3(-0.725 + one as f32 * 0.139, 0.03, front), X, V3::UP, &square(0.133, 1.67), 0.02, v3(0.34, 0.20, 0.10) * luck.between(0.85, 1.15));
    }
    make::tube(&mut mesh, &[(v3(-0.12, 0.92, -0.05), 0.022, v3(0.05, 0.05, 0.05)), (v3(-0.12, 0.92, -0.085), 0.026, v3(0.05, 0.05, 0.05))], 10);
    let wood = mesh.triangles.len();
    board(&mut mesh, v3(0.34, 0.96, front + 0.008), X, V3::UP, &square(0.54, 0.52), 0.006, v3(0.10, 0.12, 0.13));
    mesh.surface = vec![1; mesh.triangles.len()];
    mesh.surface[..wood].fill(0);
    mesh
}

/// Of zinc, about 0.36 high, with its spout toward x.
fn watering_can() -> Mesh {
    let mut mesh = Mesh::default();
    let zinc = v3(0.42, 0.46, 0.48);
    let around = |mesh: &mut Mesh, steps: &[(f32, f32)]| {
        let steps: Vec<_> = steps.iter().map(|(high, round)| (V3::UP * *high, *round, zinc)).collect();
        make::tube(mesh, &steps, 40);
    };
    around(&mut mesh, &[(0.0, 0.118), (0.008, 0.122), (0.016, 0.118), (0.024, 0.116), (0.10, 0.114), (0.106, 0.119), (0.112, 0.114), (0.22, 0.110), (0.228, 0.115), (0.236, 0.110), (0.262, 0.088), (0.268, 0.080)]);
    let bow = |from: V3, over: V3, to: V3, round: f32, mesh: &mut Mesh, end: f32| {
        let steps: Vec<_> = (0..=18)
            .map(|step| step as f32 / 18.0)
            .map(|part| (from.mix(over, part).mix(over.mix(to, part), part), mix(round, end, part), zinc))
            .collect();
        make::tube(mesh, &steps, 14);
    };
    bow(v3(0.10, 0.05, 0.0), v3(0.22, 0.10, 0.0), v3(0.34, 0.33, 0.0), 0.030, &mut mesh, 0.014);
    make::tube(&mut mesh, &[(v3(0.335, 0.322, 0.0), 0.014, zinc), (v3(0.362, 0.364, 0.0), 0.045, zinc), (v3(0.368, 0.373, 0.0), 0.046, zinc)], 24);
    bow(v3(-0.105, 0.06, 0.0), v3(-0.30, 0.20, 0.0), v3(-0.09, 0.245, 0.0), 0.009, &mut mesh, 0.009);
    bow(v3(-0.075, 0.26, 0.0), v3(0.0, 0.47, 0.0), v3(0.075, 0.26, 0.0), 0.009, &mut mesh, 0.009);
    bow(v3(0.09, 0.24, 0.0), v3(0.16, 0.25, 0.0), v3(0.27, 0.235, 0.0), 0.006, &mut mesh, 0.006);
    mesh
}

pub fn plant(scene: &mut Scene, land: &Land, seed: u32) {
    let mut luck = Luck::new(u64::from(seed) + 77);
    let green = scene.surface(Surface { rough: 0.45, shine: 0.9, through: 0.38, deep: v3(1.0, 1.0, 0.40), ..Default::default() });
    let petals = scene.surface(Surface { rough: 0.50, shine: 0.55, through: 0.42, deep: V3::ONE, soft: 0.0, ..Default::default() });
    let wood = scene.surface(Surface { rough: 0.62, shine: 0.7, bump: 0.25, bump_size: 0.012, mottle: 0.18, ..Default::default() });
    let glass = scene.surface(Surface { rough: 0.05, shine: 2.0, ..Default::default() });
    let zinc = scene.surface(Surface { rough: 0.33, metal: 0.9, bump: 0.10, bump_size: 0.03, mottle: 0.30, ..Default::default() });
    let stone = scene.surface(Surface { rough: 0.8, bump: 0.45, bump_size: 0.02, mottle: 0.45, ..Default::default() });
    let mut keep = |mut mesh: Mesh, surfaces: &[u16]| {
        match mesh.surface.is_empty() {
            true => mesh.paint(0, surfaces[0]),
            false => mesh.surface.iter_mut().for_each(|surface| *surface = surfaces[usize::from(*surface)]),
        }
        scene.mesh(mesh)
    };
    let own = u64::from(seed);
    let reds = [v3(0.80, 0.035, 0.03), v3(0.92, 0.55, 0.03), v3(0.88, 0.25, 0.33), v3(0.86, 0.84, 0.76), v3(0.30, 0.05, 0.28), v3(0.90, 0.22, 0.03)];
    let tulips: Vec<[u32; 3]> = reds
        .iter()
        .enumerate()
        .map(|(kind, color)| std::array::from_fn(|one| keep(tulip(own + (kind * 3 + one) as u64, *color), &[green, petals])))
        .collect();
    let bushes: Vec<u32> = [v3(0.70, 0.02, 0.035), v3(0.88, 0.40, 0.46), v3(0.90, 0.80, 0.62), v3(0.90, 0.36, 0.14)]
        .into_iter()
        .enumerate()
        .map(|(one, color)| keep(bush(own + 40 + one as u64, color), &[green, petals]))
        .collect();
    let pieces: [u32; 3] = std::array::from_fn(|one| keep(fence(own + 50 + one as u64), &[wood]));
    let arch = keep(arch(own + 60), &[wood, green, petals]);
    let shed = keep(shed(own + 61), &[wood, glass]);
    let can = keep(watering_can(), &[zinc]);
    let stones: [u32; 5] = std::array::from_fn(|one| keep(make::stone(own + 70 + one as u64, 22), &[stone]));

    let on = |right: f32, away: f32| at(right, land.height(-right, away), away);
    let turned = |mesh: u32, turn: f32| Thing::new(mesh).facing(v3(turn.sin(), 0.0, turn.cos()), V3::UP);
    let gray = |luck: &mut Luck| v3(0.20, 0.18, 0.155).mix(v3(0.13, 0.13, 0.135), luck.one()) * luck.between(0.75, 1.2);

    for (one, bed) in BEDS.iter().enumerate() {
        let [left, right, near, far] = *bed;
        // A border of stones.
        let around = 2.0 * (right - left + far - near);
        let count = (around / 0.17) as usize;
        for index in 0..count {
            let way = index as f32 / count as f32 * around;
            let (wide, deep) = (right - left, far - near);
            let (x, z) = match way {
                way if way < wide => (left + way, near),
                way if way < wide + deep => (right, near + way - wide),
                way if way < 2.0 * wide + deep => (right - (way - wide - deep), far),
                way => (left, far - (way - 2.0 * wide - deep)),
            };
            let size = luck.between(0.085, 0.125);
            let mut put = turned(stones[luck.below(5)], luck.between(0.0, TAU)).tint(gray(&mut luck));
            (put.x, put.y, put.z) = (put.x * size, put.y * size * 0.85, put.z * size);
            let place = on(x + luck.about() * 0.015, z + luck.about() * 0.015);
            scene.add(put.at(place + V3::UP * 0.01));
        }
        let mut row = 0;
        let mut z = near + 0.20;
        while z < far - 0.12 {
            // Roses at the back of one bed and all along the middle of the other, tulips before them.
            let is_roses = if one == 0 { z > far - 1.5 } else { z > near + 1.25 };
            if is_roses {
                let mut x = left + 0.45;
                while x < right - 0.3 {
                    let size = luck.between(0.86, 1.10);
                    let bush = bushes[(row / 2 + one + luck.below(2)) % bushes.len()];
                    scene.add(turned(bush, luck.between(0.0, TAU)).size(size).at(on(x + luck.about() * 0.06, z + 0.3 + luck.about() * 0.06)));
                    x += 0.92;
                }
                z += 0.95;
                row += 2;
                continue;
            }
            let color = (row / 2 + one * 3) % tulips.len();
            let mut x = left + 0.17;
            while x < right - 0.12 {
                let size = luck.between(0.92, 1.18);
                let tulip = tulips[color][luck.below(3)];
                scene.add(turned(tulip, luck.between(0.0, TAU)).size(size).at(on(x + luck.about() * 0.03, z + luck.about() * 0.03)).tint(V3::ONE * luck.between(0.88, 1.1)));
                x += 0.135;
            }
            z += 0.19;
            row += 1;
        }
    }

    // Flat stones with room between them.
    let mut z = 0.5;
    let mut side = 1.0;
    while z < FENCE + 3.0 {
        let size = luck.between(0.27, 0.36);
        let mut put = turned(stones[luck.below(5)], luck.between(0.0, TAU)).tint(gray(&mut luck) * 1.15);
        (put.x, put.y, put.z) = (put.x * size, put.y * 0.05, put.z * size);
        scene.add(put.at(on(side * luck.between(0.15, 0.27), z) + V3::UP * 0.012));
        side = -side;
        z += luck.between(0.33, 0.42);
    }

    let edge = 7.2;
    let piece = |scene: &mut Scene, luck: &mut Luck, right: f32, away: f32, along: V3| {
        let mut put = Thing::new(pieces[luck.below(3)]);
        (put.x, put.z) = (along, along.cross(V3::UP));
        scene.add(put.at(on(right, away)));
    };
    for one in 0..4 {
        for side in [-1.0, 1.0] {
            let right = side * (0.80 + one as f32 * PIECE);
            piece(scene, &mut luck, right, FENCE, at(side, 0.0, 0.0));
        }
    }
    for one in 0..6 {
        for side in [-1.0, 1.0] {
            piece(scene, &mut luck, side * (edge + 0.8), FENCE - one as f32 * PIECE, v3(0.0, 0.0, -1.0));
        }
    }
    scene.add(Thing::new(arch).at(on(0.0, FENCE)));
    scene.add(turned(shed, 0.42).at(on(4.9, FENCE - 2.3)));
    scene.add(turned(can, 0.5).size(1.1).at(on(0.36, 3.7) + V3::UP * 0.03));
}
