//! A beach with the waves of a moment that the water really had: they have run for a while over the
//! sand before the picture is taken.

use std::f32::consts::{PI, TAU};

use sanderling_film::water::{Beach, Fan, Sea, Shore, Water, Wind, clear, white};
use sanderling_film::{Luck, Scene, Surface, Thing, V3, hills, make, mix, smooth, v3};

use super::film::{View, WIDE, air, light};
use super::look::*;
use super::{Stage, objects};

const LONG: f32 = 24.0;

/// The sand without its small marks. Still water has the height 0.
fn sand(x: f32, z: f32, own: f32) -> f32 {
    let around = x / LONG * TAU;
    let slope = if z > 0.0 { z * 0.115 - (z * z * 0.0035).min(z * 0.06) } else { z * 0.082 };
    // A bar further out, where the waves break first, and soft bows along the water's edge.
    let bar = 0.13 * (-(z + 8.5).powi(2) / 5.0).exp();
    let bows = 0.040 * (around * 2.0 + own).sin() * (-(z - 0.5).powi(2) / 14.0).exp()
        + 0.03 * (around * 3.0 + z * 0.3 + own * 2.0).cos() * (-(z + 7.0).powi(2) / 20.0).exp();
    (slope + bar + bows).max(-4.0)
}

/// What wind and feet have left where it is dry, and the grain everywhere.
fn marks(x: f32, z: f32) -> f32 {
    let dry = smooth(1.5, 4.5, z);
    let at = v3(x, 0.0, z);
    (hills(at * 1.3, 4) - 0.35) * 0.08 * dry + (hills(at * 24.0, 3) - 0.3) * 0.007
}

pub fn scene(look: &Look, seed: u32, stage: Stage) -> Scene {
    let number = |at: usize| look.0[at];
    let mut luck = Luck::new(u64::from(seed) + 3);
    let own = luck.between(0.0, TAU);
    let swell = number(SWELL).clamp(0.0, 1.0);
    let ground = |x: f32, z: f32| sand(x, z, own);

    let beach = Beach { wide: LONG, land: 8.0, cells: (256, 232), swell: mix(0.20, 0.40, swell), period: 5.0, foam: 2.8, seed: u64::from(seed), ..Beach::default() };
    let shore = Shore::ready(beach, ground, luck.between(17.0, 21.0));
    let wind = Wind { speed: mix(3.5, 9.0, swell), turn: luck.between(-0.6, 0.6), seed: u64::from(seed) + 9, ..Wind::default() };
    let mut sea = Sea::new(wind);
    sea.at_time(shore.time);

    // Along the water's edge, and out to sea.
    // With the dry sand on the right, where something stands.
    let side = if number(SUN_X) < 0.5 && !matches!(stage, Stage::With(_)) { 1.0 } else { -1.0 };
    let high = if let Stage::With(_) = stage { 1.4 } else { 1.75 };
    let eye = v3(luck.between(0.0, LONG), high, 4.3);
    let turn = PI + side * 0.82;
    let fan = Fan { x: eye.x, z: eye.z, way: turn, half: WIDE.atan() + 0.08, near: 0.9, far: 2600.0, cells: (900, 900) };
    let under = Fan { far: 900.0, cells: (600, 450), ..fan };

    let mut scene = Scene::default();
    let dry = scene.surface(Surface { rough: 0.85, shine: 0.5, bump: 0.35, bump_size: 0.004, mottle: 0.12, ..Default::default() });
    let (clear, white) = (scene.surface(clear()), scene.surface(white()));
    let water = Water { shore: &shore, sea: &sea };
    let color = light(look.rgb(SAND)).mix(v3(0.66, 0.60, 0.52), 0.75);
    for (mut mesh, surface) in [(water.sand(&under, ground, marks, color), dry), (water.mesh(&fan), clear), (water.foam(&fan), white)] {
        mesh.paint(0, surface);
        let mesh = scene.mesh(mesh);
        scene.add(Thing::new(mesh));
    }
    // Stones that the sea has left, on the side away from the light.
    let stone = scene.surface(Surface { rough: 0.55, bump: 0.5, bump_size: 0.03, mottle: 0.5, ..Default::default() });
    let stones: [u32; 3] = std::array::from_fn(|one| {
        let mut mesh = make::stone(u64::from(seed) + one as u64, 40);
        mesh.paint(0, stone);
        scene.mesh(mesh)
    });
    let (ahead, beside) = (v3(turn.sin(), 0.0, turn.cos()), v3(turn.cos(), 0.0, -turn.sin()));
    for one in 0..9 {
        let far = luck.between(5.5, 13.0);
        let at = eye + ahead * far - beside * (far * luck.between(0.30, 0.62) * side);
        let size = luck.between(0.10, 0.55);
        let mut put = Thing::new(stones[one % 3]);
        (put.x, put.y, put.z) = (put.x * size * 1.3, put.y * size * 0.8, put.z * size);
        let tint = v3(0.16, 0.15, 0.14).mix(light(look.rgb(HILLS)), 0.3) * luck.between(0.6, 1.1);
        scene.add(put.facing(v3(luck.about(), 0.0, luck.about()).unit(), V3::UP).at(v3(at.x, ground(at.x, at.z) + size * 0.1, at.z)).tint(tint));
    }
    if let Stage::With(object) = stage {
        let at = eye + ahead * object.place[1] - beside * object.place[0];
        objects::put(&mut scene, object, v3(at.x, ground(at.x, at.z) + marks(at.x, at.z), at.z), turn);
        if look.is_night() {
            let at = at + beside * 0.8 - ahead * 0.3;
            objects::lantern(&mut scene, v3(at.x, ground(at.x, at.z) + marks(at.x, at.z), at.z));
        }
    }
    air(&mut scene, look, seed, View { eye, turn, more_light: if look.is_night() { 0.0 } else { -0.45 }, contrast: 1.15, horizon: if let Stage::With(_) = stage { 0.71 } else { 0.48 }, focus: if let Stage::With(object) = stage { object.place[1] } else { 15.0 }, sun: 0.8 });
    scene.mist.dense *= 0.35;
    scene
}
