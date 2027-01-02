//! Builds the scene that the renderer traces: the ground of `land`, what grows on it, its water,
//! its sky and the lens. Every tree, flower and blade is made here, from numbers.

use std::f32::consts::TAU;

use sanderling_film::{
    Camera, Grade, Kind as Of, Luck, Mesh, Mist, Scene, Sky, Surface, Thing as Put, V3, hills, make, mix, smooth, v3,
};

use super::{Stage, garden, objects, sea};
use super::land::{FARTHEST, Kind, Land, Thing, WATER};
use super::look::*;
use super::trees::{self, leaf};

/// Where the eyes are, above the ground.
const EYES: f32 = 1.55;
/// Half as wide as the picture, one metre away.
pub const WIDE: f32 = 0.66;
const LENS: f32 = 18.0 / WIDE;

/// From a colour of the screen to light.
pub fn light([red, green, blue]: Rgb) -> V3 {
    v3(red.powf(2.2), green.powf(2.2), blue.powf(2.2))
}

/// A flower on its stem, 1 high, that looks up and a little toward z.
fn flower(seed: u64, color: V3, petals: usize) -> Mesh {
    let mut luck = Luck::new(seed);
    let mut mesh = Mesh::default();
    let green = v3(0.10, 0.20, 0.035);
    let stem = |part: f32| v3(0.05 * (part * 3.0).sin(), part * 0.9, 0.16 * part * part);
    let steps: Vec<_> = (0..=6).map(|step| step as f32 / 6.0).map(|part| (stem(part), 0.013, green)).collect();
    make::tube(&mut mesh, &steps, 5);
    for (at, side) in [(0.25, 1.0), (0.42, -1.0)] {
        let along = v3(side * 0.18, 0.16, 0.04);
        leaf(&mut mesh, stem(at), along, 0.035, along.cross(v3(0.0, 0.0, 1.0)).unit(), V3::UP, green, 4);
    }
    let stems = mesh.triangles.len();
    let up = v3(0.0, 0.88, 0.47).unit();
    let right = v3(1.0, 0.0, 0.0);
    let ahead = right.cross(up);
    for petal in 0..petals {
        let turn = petal as f32 / petals as f32 * TAU + luck.between(-0.08, 0.08);
        let out = right * turn.cos() + ahead * turn.sin();
        let long = luck.between(0.17, 0.205);
        let along = (out + up * luck.between(0.18, 0.42)) * long;
        let face = up.beside(along.unit()).unit();
        let own = luck.between(0.85, 1.1);
        leaf(&mut mesh, stem(1.0), along, long * 2.1 / petals as f32 + 0.012, face, up, color * own, 6);
    }
    let middle = make::ball(7);
    let mut middle = Mesh { color: vec![v3(0.75, 0.42, 0.05); middle.at.len()], ..middle };
    middle.at.iter_mut().for_each(|at| *at = *at * 0.048 + stem(1.0) + up * 0.02);
    mesh.join(&middle);
    mesh.surface.clear();
    mesh.paint(0, 0);
    mesh.paint(stems, 2);
    // Everything before the petals is a stem.
    mesh.surface[..stems].fill(1);
    mesh
}

/// The moon with its seas, and the part of it lit that is lit tonight. `way` is where it stands.
fn moon(way: V3, lit: f32) -> Mesh {
    let mut ball = make::ball(90);
    let (ahead, beside) = (way * -1.0, V3::UP.cross(way).unit());
    let turn = (2.0 * lit - 1.0).clamp(-1.0, 1.0).acos();
    let sun = (ahead * turn.cos() + beside * turn.sin() + V3::UP * 0.15).unit();
    for (color, at) in ball.color.iter_mut().zip(&ball.at) {
        let seas = smooth(0.42, 0.62, hills(*at * 1.7 + v3(4.0, 1.0, 9.0), 4) * 0.5 + 0.5);
        let craters = hills(*at * 9.0, 4);
        let light = smooth(-0.04, 0.28, at.dot(sun) + 0.10 * craters);
        *color = V3::ONE * (light * (mix(1.0, 0.52, seas) + 0.16 * craters).clamp(0.2, 1.1) + 0.012);
    }
    ball
}

/// Whether the renderer can show such a place. Cities are drawn by the shader so far.
pub fn can_show(look: &Look) -> bool {
    look.0[CITY] <= 0.0
}

pub fn scene(look: &Look, seed: u32, month: u32, stage: Stage) -> Scene {
    if look.0[DRY] < 0.5 && look.0[MEADOW] < 0.3 && look.0[SNOW] < 0.5 {
        return sea::scene(look, seed, stage);
    }
    let land = Land::new(look, seed, stage);
    let is_garden = stage == Stage::Garden;
    let mut luck = Luck::new(u64::from(seed) + 1);
    let number = |at: usize| look.0[at];
    let mut scene = Scene::default();

    let ground = scene.surface(Surface { rough: 0.92, shine: 0.5, bump: 0.35, bump_size: 0.05, mottle: 0.25, ..Default::default() });
    let bark = scene.surface(Surface { rough: 0.9, shine: 0.4, bump: 0.8, bump_size: 0.02, mottle: 0.4, ..Default::default() });
    let green = |deep: V3, through: f32| Surface { rough: 0.52, shine: 0.7, through, deep, ..Default::default() };
    let needles = scene.surface(green(v3(0.10, 0.20, 0.03), 0.22));
    let leaves = scene.surface(green(v3(1.0, 1.0, 0.45), 0.42));
    let grass = scene.surface(Surface { soft: 0.55, ..green(v3(1.0, 1.05, 0.30), 0.42) });
    let stems = scene.surface(green(v3(0.2, 0.3, 0.05), 0.3));
    let petals = scene.surface(Surface { rough: 0.55, shine: 0.5, ..green(V3::ONE * 0.9, 0.45) });
    let stone = scene.surface(Surface { rough: 0.85, bump: 0.5, bump_size: 0.06, mottle: 0.5, ..Default::default() });

    // The nearer, the finer.
    for (near, far, cell) in [(-6.0, 26.0, 0.11), (25.5, 120.0, 0.5), (119.0, 300.0, 1.2), (297.0, FARTHEST, if is_garden { 2.4 } else { 1.7 })] {
        let wide = 14.0 + far * (WIDE + 0.12);
        let cells = ((2.0 * wide / cell) as u32, ((far - near) / cell) as u32);
        let mut mesh = make::land((-wide, near), (wide, far), cells, |x, z| {
            let [red, green, blue] = land.color(x, z);
            (land.height(x, z), v3(red, green, blue))
        });
        mesh.paint(0, ground);
        let mesh = scene.mesh(mesh);
        scene.add(Put::new(mesh));
    }
    if number(DRY) < 0.5 {
        let water = scene.surface(Surface {
            kind: Of::Clear,
            rough: 0.03,
            // What a metre of it takes from the light: most of the red.
            deep: v3(0.95, 0.30, 0.24),
            bump: 0.025 + 0.05 * number(SWELL),
            bump_size: 0.35,
            ..Default::default()
        });
        let mut mesh = make::land((-420.0, 4.0), (420.0, 300.0), (2, 2), |_, _| (WATER, V3::ONE));
        mesh.paint(0, water);
        let mesh = scene.mesh(mesh);
        scene.add(Put::new(mesh));
    }

    let mut repaint = |mut mesh: Mesh, to: [u16; 3]| {
        mesh.surface.iter_mut().for_each(|surface| *surface = to[usize::from(*surface)]);
        scene.mesh(mesh)
    };
    let own = u64::from(seed) << 8;
    let things = land.things();
    // Only what grows there is worth growing. They grow side by side.
    let has = |kind: Kind| things.iter().any(|thing| thing.kind == kind);
    let (mut pines, mut rounds, mut large) = (Vec::new(), Vec::new(), 0);
    std::thread::scope(|threads| {
        let spruces: Vec<_> = (0..if has(Kind::Pine) { if is_garden { 2 } else { 4 } } else { 0 }).map(|one| threads.spawn(move || trees::spruce(own + one, 1.0))).collect();
        let habits = [trees::OAK, trees::MAPLE, trees::BIRCH];
        let crowns: Vec<_> = (0..if has(Kind::Round) { if is_garden { 3 } else { 5 } } else { 0 })
            .map(|one| threads.spawn(move || trees::grow(&habits[(seed as usize / 2 + one) % 3], own + 20 + one as u64, if one == 0 { 26 } else { 9 })))
            .collect();
        pines = spruces.into_iter().flat_map(|tree| tree.join()).map(|tree| repaint(tree, [bark, needles, 0])).collect();
        rounds = crowns.into_iter().flat_map(|tree| tree.join()).map(|tree| repaint(tree, [bark, leaves, 0])).collect();
    });
    if !rounds.is_empty() {
        large = rounds.remove(0);
    }
    let blooms = [v3(0.86, 0.86, 0.80), v3(0.90, 0.25, 0.32), v3(0.92, 0.55, 0.07), v3(0.42, 0.24, 0.80)];
    let flowers: [u32; 4] = std::array::from_fn(|one| {
        repaint(flower(one as u64 + 41, blooms[one], [13, 6, 9, 5][one]), [0, stems, petals])
    });
    let blades: [u32; 4] = std::array::from_fn(|one| {
        let mut mesh = make::blade(0.035, 0.22 + 0.14 * one as f32, v3(0.35, 0.42, 0.30), v3(1.25, 1.15, 1.1));
        mesh.paint(0, grass);
        scene.mesh(mesh)
    });
    let stones: [u32; 4] = std::array::from_fn(|one| {
        let mut mesh = make::stone(one as u64 + 61, 28);
        mesh.paint(0, stone);
        scene.mesh(mesh)
    });

    // What the leaves are like in this month.
    let crowns = match month {
        3..=5 => [v3(0.17, 0.30, 0.05), v3(0.72, 0.36, 0.42), v3(0.21, 0.33, 0.06)],
        9..=11 => [v3(0.62, 0.34, 0.04), v3(0.58, 0.15, 0.03), v3(0.34, 0.32, 0.05)],
        _ => [v3(0.11, 0.23, 0.035), v3(0.17, 0.28, 0.045), v3(0.20, 0.27, 0.05)],
    };
    let frost = smooth(0.45, 0.9, number(SNOW));
    for Thing { kind, at, turn, size, own } in things {
        let at = v3(at[0], at[1], at[2]);
        let which = (own * 997.0) as usize;
        let up = (V3::UP + v3(luck.about(), 0.0, luck.about()) * 0.05).unit();
        let ahead = v3(turn.cos(), 0.0, turn.sin());
        let put = |mesh: u32, high: f32, wide: f32| {
            let mut put = Put::new(mesh);
            (put.x, put.y, put.z) = (put.x * wide, put.y * high, put.z * wide);
            put.facing(ahead.beside(up), up).at(at)
        };
        scene.add(match kind {
            Kind::Pine => {
                let tint = v3(0.030, 0.085, 0.030).mix(v3(0.055, 0.115, 0.035), own).mix(v3(0.7, 0.75, 0.82), frost * 0.55);
                put(pines[which % pines.len()], size, size * mix(0.85, 1.2, own)).tint(tint)
            }
            Kind::Round => {
                let mesh = if own == 0.37 { large } else { rounds[which % rounds.len()] };
                let color = if own == 0.37 { crowns[seed as usize / 2 % 3] } else { crowns[which / 3 % 3] };
                put(mesh, size, size * mix(0.95, 1.15, own)).tint(color * mix(0.85, 1.15, own))
            }
            Kind::Flower => put(flowers[flower_of(at, which)], size, size),
            Kind::Rock => {
                let color = light(look.rgb(HILLS)).mix(light(look.rgb(SAND)), 0.3 + 0.4 * own) * mix(0.7, 1.1, own);
                put(stones[which % 4], size * mix(0.55, 0.9, own), size).tint(color)
            }
            Kind::Grass => {
                let [red, green, blue] = land.color(at.x, at.z);
                let mut blade = put(blades[which % 4], size, size * mix(0.8, 1.3, own)).tint(v3(red, green, blue) * mix(1.05, 1.5, own));
                blade.soft = V3::UP;
                blade
            }
        });
    }

    match stage {
        Stage::Land => {}
        Stage::Garden => {
            garden::plant(&mut scene, &land, seed);
            if look.is_night() {
                for (x, z) in [(0.62, 3.0), (-0.62, 4.6), (0.66, 7.2), (-0.66, 8.6)] {
                    objects::lantern(&mut scene, v3(x, land.height(x, z), z));
                }
            }
        }
        Stage::With(object) => {
            let [right, z] = object.place;
            let high = if object.floats { WATER } else { land.height(-right, z) };
            objects::put(&mut scene, object, v3(-right, high, z), 0.0);
            if look.is_night() {
                if object.floats {
                    // Where its seat is.
                    objects::lamp(&mut scene, v3(-right, high + 0.55, z), 0.035, 420.0);
                } else {
                    let at = (1.05 - right, z - 0.35);
                    objects::lantern(&mut scene, v3(at.0, land.height(at.0, at.1), at.1));
                }
            }
        }
    }
    // What somebody has written about stands close, and above the words.
    let (up, horizon, focus) = match stage {
        Stage::Land => (EYES, 0.44, 15.0),
        Stage::Garden => (1.28, 0.64, 5.0),
        Stage::With(object) => (object.eyes, 0.71, object.place[1]),
    };
    let eye = v3(0.0, land.height(0.0, 0.0) + up, 0.0);
    // The woods let little light through.
    air(&mut scene, look, seed, View { eye, turn: 0.0, more_light: if look.is_night() { if stage == Stage::Land { 0.0 } else { 1.0 } } else { 0.9 * smooth(0.95, 1.0, number(TREES)) }, contrast: 1.08, horizon, focus, sun: 1.0 });
    scene
}

/// From where the scene is seen, and which way: 0 is along z.
pub struct View {
    pub eye: V3,
    pub turn: f32,
    pub more_light: f32,
    pub contrast: f32,
    /// How high the horizon is in the picture, from 0 to 1, and how far away it is sharp.
    pub horizon: f32,
    pub focus: f32,
    /// How strong the sun is.
    pub sun: f32,
}

/// The sky, the light, the mist and the lens.
pub fn air(scene: &mut Scene, look: &Look, seed: u32, view: View) {
    let number = |at: usize| look.0[at];
    let around = |way: V3| {
        let (sin, cos) = view.turn.sin_cos();
        v3(way.x * cos + way.z * sin, way.y, way.z * cos - way.x * sin)
    };
    let is_night = look.is_night();
    // As orange as the sun itself, everything would be of one colour.
    let sun = if is_night { light(look.sun()) } else { light(look.sun()).mix(v3(1.0, 0.80, 0.58), 0.6) };
    let horizon = view.horizon;
    // The sun is beside the picture, or the mountains would hide a low one.
    let (side, above) = (number(SUN_X), number(SUN_Y));
    let beside = if side < 0.5 { 1.0 } else { -1.0 };
    let toward = if is_night {
        // Light from the side, as film makers do it. The moon itself is a lamp far away.
        v3(beside * 0.9, 0.62, 0.35).unit()
    } else if above < 0.62 {
        v3(beside * 0.95, 0.34, 0.5).unit()
    } else {
        v3(beside, 0.58, 0.12).unit()
    };
    let strong = if is_night { 0.75 } else { mix(8.5, 8.0, smooth(0.45, 0.8, above)) * view.sun };
    scene.sky = Sky {
        sun: around(toward),
        sun_color: if is_night { sun.times(v3(0.55, 0.75, 1.15)) } else { sun } * strong,
        sun_spread: if is_night { 0.012 } else { 0.016 },
        high: light(look.high()) * if is_night { 1.5 } else { 1.1 },
        low: light(look.low()) * if is_night { 1.5 } else { 1.0 },
        ground: light(look.rgb(HILLS)),
        glow: number(GLOW) * 0.35,
        clouds: number(COVER),
        cloud: light(look.rgb(CLOUD)) * 1.15,
        cloud_seed: (seed % 97) as f32,
        stars: number(STARS),
    };
    scene.mist = Mist {
        dense: 0.0004 + 0.0006 * number(MIST),
        color: light(look.low()).mix(V3::ONE, 0.25).mix(light(look.high()), if above < 0.62 { 0.35 } else { 0.0 }),
        fall: 0.032,
        base: 0.0,
        ahead: 0.62,
    };
    if is_night {
        let size = number(SUN_SIZE).clamp(0.025, 0.05) * WIDE;
        let way = v3(-(2.0 * side - 1.0) * WIDE, ((above - horizon) * 2.0 * WIDE * 0.625).clamp(0.36, 0.40), 1.0);
        let lit = (1.0 - number(MOON)) * 2.0;
        let surface = scene.surface(Surface { color: V3::ONE * 0.05, shine: 0.0, rough: 1.0, glow: sun * 34.0, ..Default::default() });
        let way = around(way);
        let mut moon = moon(way.unit(), lit);
        moon.paint(0, surface);
        let moon = scene.mesh(moon);
        scene.add(Put::new(moon).size(size * 3000.0).at(way * 3000.0));
    }
    let eye = view.eye;
    scene.camera = Camera {
        eye,
        look_at: eye + around(v3(0.0, (0.5 - horizon) * 2.0 * WIDE * 0.625, 1.0)),
        lens: LENS,
        focus: view.focus,
        stop: if view.focus < 10.0 { 5.6 } else { 2.0 },
        blur: 2.2,
        roll: 0.0,
    };
    scene.grade = Grade { exposure: if is_night { 1.5 + view.more_light } else { 0.45 + view.more_light }, bloom: 0.07, contrast: view.contrast, color: 1.08, vignette: 0.22, ..Default::default() };
}

/// Flowers of a kind stand together.
fn flower_of(at: V3, which: usize) -> usize {
    if which % 5 == 0 {
        return which / 5 % 4;
    }
    (sanderling_film::noise(v3(at.x * 0.28, 7.0, at.z * 0.28)) * 7.99) as usize % 4
}
