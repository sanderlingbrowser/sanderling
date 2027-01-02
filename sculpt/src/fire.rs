//! Fire: a soft cloud of light that is worked out for each pixel, without a mesh.
//!
//! The flames are a flat sheet through the middle of the fire that always faces the camera. Two
//! layers, one behind the figure and one in front, make them look deep.

use crate::math::{V3, chance, smooth, v3};

#[derive(Clone, Copy, Debug)]
pub struct Fire {
    /// The part it burns on.
    pub part: usize,
    /// The middle of what burns.
    pub at: V3,
    /// How far what burns reaches around its middle.
    pub size: f32,
    /// How high the flames go above the middle.
    pub high: f32,
}

fn value(x: f32, y: f32, z: f32) -> f32 {
    let (fx, fy, fz) = (x.floor(), y.floor(), z.floor());
    let s = |v: f32| v * v * (3.0 - 2.0 * v);
    let (u, v, w) = (s(x - fx), s(y - fy), s(z - fz));
    let (x, y, z) = (fx as i32 as u32, fy as i32 as u32, fz as i32 as u32);
    let at = |i: u32, j: u32, k: u32| {
        chance(
            x.wrapping_add(i).wrapping_mul(73_856_093)
                ^ y.wrapping_add(j).wrapping_mul(19_349_663)
                ^ z.wrapping_add(k).wrapping_mul(83_492_791),
        )
    };
    let m = |a: f32, b: f32, t: f32| a + (b - a) * t;
    m(
        m(m(at(0, 0, 0), at(1, 0, 0), u), m(at(0, 1, 0), at(1, 1, 0), u), v),
        m(m(at(0, 0, 1), at(1, 0, 1), u), m(at(0, 1, 1), at(1, 1, 1), u), v),
        w,
    )
}

/// Heat from 0 to 1. `x` and `y` are in sizes of what burns, from its middle.
pub(crate) fn heat(x: f32, y: f32, high: f32, time: f32, front: bool) -> f32 {
    let r = (x * x + y * y).sqrt();
    // In front, flames lick around the edge and leave the middle free.
    let rim = if front { smooth(0.5, 1.02, r + 0.16 * y.max(0.0)) } else { 1.0 };
    if rim <= 0.0 || y > high {
        return 0.0;
    }
    let up = (y / high).clamp(0.0, 1.0);
    let other = if front { 37.0 } else { 0.0 };
    // Everything streams up, and sways more the higher it is.
    let sway = (value(x * 0.7 + other, y * 0.8 - time * 2.1, time * 0.4) - 0.5) * (0.15 + 1.5 * up);
    let curl = (value(x * 2.6 - other, y * 2.1 - time * 3.4, time * 0.7) - 0.5) * 0.34;
    let px = x + sway + curl;
    let edge = if y > 0.0 {
        1.0 - px.abs() / (1.36 * (1.0 - up).powf(0.75)).max(0.05)
    } else {
        1.0 - (px * px + y * y * 1.5).sqrt() / 1.36
    };
    if edge <= -0.4 {
        return 0.0;
    }
    // Long tongues, and thin bright threads in them.
    let tongue = value(px * 3.1 + other, y * 0.95 - time * 3.0, time * 0.7);
    let thread = value(px * 6.5 - other, y * 2.0 - time * 4.6, time * 1.1);
    let fine = value(px * 14.0 + other, y * 5.2 - time * 7.5, time * 1.9);
    let thread = 1.0 - (2.0 * thread - 1.0).abs();
    let n = tongue * 0.56 + thread * 0.28 + fine * 0.16;
    let open = 0.36 + 0.34 * up + if front { 0.1 } else { 0.0 };
    ((edge.min(0.55) * 0.95 + (n - open) * 1.75) * 1.25).clamp(0.0, 1.0)
        * rim
        * smooth(-0.4, 0.0, edge)
        * smooth(1.0, 0.86, up)
}

/// Linear light and how much it covers.
pub(crate) fn glow(heat: f32) -> (V3, f32) {
    if heat <= 0.004 {
        return (V3::default(), 0.0);
    }
    let part = |from: f32, to: f32| ((heat - from) / (to - from)).clamp(0.0, 1.0);
    let color = v3(1.0, 0.05, 0.005)
        .mix(v3(2.9, 0.42, 0.02), part(0.0, 0.34))
        .mix(v3(4.2, 1.5, 0.12), part(0.3, 0.7))
        .mix(v3(5.0, 3.9, 1.7), part(0.68, 1.0));
    (color, smooth(0.0, 0.42, heat) * 0.97)
}

/// Embers that rise and go out: where, how large and how hot.
pub(crate) fn embers(high: f32, time: f32) -> impl Iterator<Item = (f32, f32, f32, f32)> {
    (0..26u32).map(move |i| {
        let life = 0.9 + 1.1 * chance(i * 31 + 7);
        let turn = time / life + chance(i * 17 + 3);
        let (round, age) = (turn.floor() as i32 as u32, turn.fract());
        let luck = |n: u32| chance(round.wrapping_mul(7919) ^ (i * 101 + n));
        let x = (luck(1) - 0.5) * 1.9 * (1.0 - age * 0.35)
            + 0.16 * (age * 9.0 + luck(2) * 6.3).sin() * age;
        let y = -0.2 + age * (high * (0.55 + 0.6 * luck(3)) + 0.2);
        (x, y, 0.008 + 0.013 * luck(4), (1.0 - age).powf(0.7) * (age * 9.0).min(1.0))
    })
}
