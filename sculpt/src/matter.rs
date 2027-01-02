//! What things are made of: grain, wear, dirt and how light comes back, all worked out from the
//! place on the figure. There are no pictures, so it stays sharp however close somebody looks.

use crate::math::{V3, chance, smooth, v3};
use crate::scene::Surface;

/// A surface where it is seen.
pub(crate) struct Here {
    /// On the figure at rest, so that the grain stays where it is while the figure moves.
    pub at: V3,
    /// The way the grain runs: along a bill, a bone, a plank.
    pub grain: V3,
    /// How wide a point of the picture is there. Finer detail would only flicker.
    pub wide: f32,
    /// How much it sticks out (above 0) or lies in a fold (below 0).
    pub edge: f32,
    /// How much of the sky it sees.
    pub open: f32,
}

/// What the light finds there.
#[derive(Clone, Copy)]
pub(crate) struct Matter {
    pub color: V3,
    /// 0 a mirror, 1 chalk.
    pub rough: f32,
    /// How much comes straight back, in which color.
    pub shine: V3,
    /// Light that goes in and comes out somewhere else.
    pub through: f32,
    /// Fine hairs that catch light at the rim.
    pub fuzz: f32,
    /// A clear layer on top.
    pub coat: f32,
    /// How the surface leans, at rest.
    pub lean: V3,
}

impl Here {
    /// 1 for detail that is large enough to be seen, 0 for what is too fine.
    fn seen(&self, often: f32) -> f32 {
        1.0 - smooth(0.25, 0.7, often * self.wide)
    }

    fn noise(&self, often: f32) -> f32 {
        let seen = self.seen(often);
        if seen <= 0.0 { 0.5 } else { 0.5 + (noise(self.at * often) - 0.5) * seen }
    }

    /// Clouds with ever finer detail in them, around .5.
    fn clouds(&self, often: f32, layers: u32) -> f32 {
        let (mut sum, mut share, mut often, mut all) = (0.0, 0.5, often, 0.0);
        for _ in 0..layers {
            sum += self.noise(often) * share;
            all += share;
            share *= 0.55;
            often *= 2.17;
        }
        sum / all
    }

    /// Clouds that are drawn out along the grain.
    fn streaks(&self, often: f32, long: f32) -> f32 {
        let along = self.at.dot(self.grain);
        let p = self.at - self.grain * (along * (1.0 - 1.0 / long));
        let (a, b) = (self.seen(often), self.seen(often * 2.3));
        let fine = if b > 0.0 { (noise(p * (often * 2.3)) - 0.5) * b } else { 0.0 };
        let rough = if a > 0.0 { (noise(p * often) - 0.5) * a } else { 0.0 };
        0.5 + rough * 0.65 + fine * 0.35
    }
}

pub(crate) fn matter(surface: Surface, color: V3, gloss: f32, here: &Here) -> Matter {
    let plain = Matter {
        color,
        rough: (1.0 - gloss).powf(0.7).clamp(0.05, 1.0),
        shine: V3::all(if gloss > 0.01 { 0.04 } else { 0.0 }),
        through: 0.0,
        fuzz: 0.0,
        coat: 0.0,
        lean: V3::default(),
    };
    let worn = (here.edge * 1.3 - 0.25 + (here.clouds(9.0, 3) - 0.5) * 1.6).clamp(0.0, 1.0);
    let dirt = ((0.62 - here.open) * 1.4 - here.edge * 0.5 + (here.clouds(7.0, 3) - 0.5) * 1.5)
        .clamp(0.0, 1.0);
    match surface {
        Surface::Plain | Surface::Glow => plain,
        Surface::Horn => {
            let s = here.streaks(70.0, 14.0);
            let rings = here.clouds(16.0, 2);
            // Thin horn lets light through, so its streaks are warm.
            let warm = color * 1.7 + v3(0.030, 0.021, 0.013);
            let c = color.mix(warm, ((s - 0.40) * 4.0 + (rings - 0.5) * 2.2).clamp(0.0, 1.0));
            Matter {
                color: c.mix(warm * 1.3, worn * 0.3) * (1.0 - 0.45 * dirt),
                rough: (0.26 + (s - 0.5) * 0.35 + (rings - 0.5) * 0.3 + 0.25 * dirt).clamp(0.12, 0.8),
                shine: V3::all(0.05),
                through: 0.25,
                lean: bumps(here, 0.0011, |h| h.streaks(70.0, 14.0)),
                ..plain
            }
        },
        Surface::Scale => {
            let (height, seam, one) = scales(here.at, here.grain);
            let seen = here.seen(46.0);
            let _ = height;
            let c = color * (0.75 + 0.55 * one * seen) * (1.0 - 0.6 * seam * seen);
            Matter {
                color: c.mix(c * 1.5 + V3::all(0.012), worn * 0.35) * (1.0 - 0.3 * dirt),
                rough: 0.36 + 0.25 * seam * seen + (here.noise(60.0) - 0.5) * 0.2,
                shine: V3::all(0.045),
                through: 0.2,
                lean: bumps(here, 0.0035 * seen, |h| scales(h.at, h.grain).0),
                ..plain
            }
        },
        Surface::Skin => {
            let blotches = here.clouds(8.0, 3);
            let pores = here.noise(95.0);
            let red = v3(1.12, 0.86, 0.8);
            Matter {
                color: color.each(V3::all(1.0).mix(red, (blotches * 1.9 - 0.6).clamp(0.0, 1.0)))
                    * (0.86 + 0.28 * pores),
                rough: 0.46 + (pores - 0.5) * 0.3,
                shine: V3::all(0.032),
                through: 0.7,
                fuzz: 0.12,
                lean: bumps(here, 0.0016, |h| h.clouds(48.0, 3)),
                ..plain
            }
        },
        Surface::Leather => {
            let (cell, seam) = cells(here.at * 58.0);
            let seen = here.seen(58.0);
            let c = color * (0.8 + 0.25 * cell * seen + 0.3 * (here.clouds(5.0, 3) - 0.5));
            Matter {
                color: c.mix(c * 1.7 + V3::all(0.02), worn * 0.6) * (1.0 - 0.28 * seam * seen)
                    * (1.0 - 0.4 * dirt),
                rough: 0.42 + 0.3 * seam * seen - 0.1 * worn + 0.15 * dirt,
                shine: V3::all(0.04),
                fuzz: 0.05,
                lean: bumps(here, 0.003 * seen, |h| 1.0 - cells(h.at * 58.0).1),
                ..plain
            }
        },
        Surface::Cloth => {
            let (thread, over) = weave(here.at);
            let seen = here.seen(120.0);
            let fade = here.clouds(4.0, 3);
            Matter {
                color: color * (0.92 + 0.3 * (fade - 0.5) + (thread - 0.55) * 0.5 * seen)
                    * (1.0 + over * 0.07 * seen) * (1.0 - 0.3 * dirt),
                rough: 0.92,
                shine: V3::all(0.02),
                through: 0.15,
                fuzz: 0.55,
                lean: bumps(here, 0.0022 * seen, |h| weave(h.at).0),
                ..plain
            }
        },
        Surface::Wood => {
            let along = here.at.dot(here.grain);
            let across = here.at - here.grain * along;
            let bend = |o: f32| noise(here.at * 4.0 - here.grain * (along * 2.8) + V3::all(o)) - 0.5;
            let bent = across + v3(bend(0.0), bend(9.0), bend(17.0)) * 0.16 + v3(0.05, 0.11, 0.07);
            let ring = ((bent.length() * 46.0 + along * 2.0 + here.noise(20.0) * 0.4).fract() * here.seen(46.0)).powi(2);
            let pores = here.streaks(110.0, 22.0);
            let c = color * (1.12 - 0.5 * ring) * (0.8 + 0.4 * pores);
            Matter {
                color: c.mix(c * 1.4, worn * 0.4) * (1.0 - 0.5 * dirt),
                rough: (0.72 - gloss * 0.5 + 0.2 * (pores - 0.5)).clamp(0.1, 1.0),
                shine: V3::all(0.035),
                coat: gloss * 0.6,
                lean: bumps(here, 0.0014, |h| h.streaks(110.0, 22.0)),
                ..plain
            }
        },
        Surface::Stone => {
            let big = here.clouds(6.0, 4);
            let fine = here.noise(70.0);
            Matter {
                color: color * (0.55 + 0.6 * big + 0.3 * fine) * (1.0 - 0.4 * dirt),
                rough: 0.9,
                shine: V3::all(0.03),
                lean: bumps(here, 0.006, |h| h.clouds(14.0, 4)),
                ..plain
            }
        },
        Surface::Metal => metal(color, gloss, here, worn, dirt, plain),
        Surface::Paint => {
            // Paint chips off where things knock against it, and shows bare metal there.
            let chip = here.edge * 1.1 - 0.5 + (here.clouds(13.0, 4) - 0.5) * 3.4;
            let bare = smooth(0.28, 0.36, chip);
            let under = metal(v3(0.36, 0.35, 0.34), 0.6, here, worn, dirt, plain);
            let lip = smooth(0.14, 0.28, chip) * (1.0 - bare);
            let dull = here.clouds(5.0, 4);
            let paint = Matter {
                color: color * (0.88 + 0.28 * (dull - 0.5)) * (1.0 - 0.55 * dirt) * (1.0 - 0.5 * lip),
                rough: (0.5 - 0.3 * gloss + (dull - 0.5) * 0.35 + 0.3 * dirt).clamp(0.12, 1.0),
                shine: V3::all(0.04),
                coat: gloss * 0.8 * (1.0 - dirt),
                lean: bumps(here, 0.0009, |h| h.clouds(38.0, 2)),
                ..plain
            };
            if bare > 0.5 { under } else { paint }
        },
        Surface::Glass | Surface::Eye => Matter { rough: 0.04, shine: V3::all(0.045), ..plain },
    }
}

fn metal(color: V3, gloss: f32, here: &Here, worn: f32, dirt: f32, plain: Matter) -> Matter {
    let brushed = here.streaks(120.0, 30.0);
    let stain = here.clouds(6.0, 4);
    // A few long scratches.
    let scratch = smooth(0.80, 0.86, here.streaks(36.0, 9.0) + worn * 0.05);
    let rust = smooth(0.62, 0.8, stain + dirt * 0.35 - worn * 0.2) * 0.5;
    let brown = v3(0.16, 0.085, 0.045);
    Matter {
        color: brown * (rust + dirt * 0.25),
        rough: (0.62 - 0.45 * gloss + (stain - 0.5) * 0.45 + (brushed - 0.5) * 0.25 + 0.5 * rust
            + 0.3 * dirt
            - 0.12 * worn
            - 0.1 * scratch)
            .clamp(0.08, 1.0),
        shine: color * ((0.8 + 0.3 * stain + 0.35 * worn + 0.25 * scratch) * (1.0 - rust) * (1.0 - 0.5 * dirt)),
        lean: bumps(here, 0.0008, |h| h.streaks(120.0, 30.0)),
        ..plain
    }
}

/// How a surface with these heights leans. `high` is the height of the largest bumps.
fn bumps(here: &Here, high: f32, height: impl Fn(&Here) -> f32) -> V3 {
    if high <= 1e-6 {
        return V3::default();
    }
    let step = (here.wide * 0.7).max(0.0008);
    let at = |way: V3| height(&Here { at: here.at + way * step, ..*here });
    let zero = at(V3::default());
    let d = v3(at(v3(1.0, 0.0, 0.0)), at(v3(0.0, 1.0, 0.0)), at(v3(0.0, 0.0, 1.0))) - V3::all(zero);
    let lean = d * (-high / step);
    let much = lean.length();
    if much > 0.9 { lean * (0.9 / much) } else { lean }
}

/// Plates across the front of a bird's leg and small ones around it: height, seam, and a number
/// for each plate.
fn scales(p: V3, grain: V3) -> (f32, f32, f32) {
    let along = p.dot(grain);
    // Wider than they are long.
    let (middle, seam) = cells((p - grain * along) * 17.0 + grain * (along * 44.0));
    let odd = noise(p * 30.0);
    ((1.0 - seam) * (0.35 + 0.65 * middle), seam, odd)
}

/// Threads over and under each other: height, and which way the upper thread runs.
fn weave(p: V3) -> (f32, f32) {
    let often = 120.0;
    let (u, v) = ((p.x + p.z * 0.9) * often, (p.y + p.z * 0.25) * often);
    let over = ((u.floor() as i32 + v.floor() as i32) & 1) as f32 * 2.0 - 1.0;
    let (a, b) = (u.fract().abs() - 0.5, v.fract().abs() - 0.5);
    let (across, along) = if over > 0.0 { (b, a) } else { (a, b) };
    let round = (1.0 - 4.0 * across * across) * (1.0 - 1.8 * along * along);
    (round.max(0.0), over)
}

/// Cells like those of leather: how far from the middle, and how close to a seam.
fn cells(p: V3) -> (f32, f32) {
    let base = v3(p.x.floor(), p.y.floor(), p.z.floor());
    let (mut one, mut two) = (9.0f32, 9.0f32);
    for i in 0..27 {
        let c = base + v3((i % 3) as f32 - 1.0, (i / 3 % 3) as f32 - 1.0, (i / 9) as f32 - 1.0);
        let seed = (c.x as i32 as u32).wrapping_mul(73_856_093)
            ^ (c.y as i32 as u32).wrapping_mul(19_349_663)
            ^ (c.z as i32 as u32).wrapping_mul(83_492_791);
        let middle = c + v3(chance(seed), chance(seed ^ 0x55), chance(seed ^ 0xaa00));
        let far = (middle - p).length();
        if far < one {
            (one, two) = (far, one);
        } else if far < two {
            two = far;
        }
    }
    (1.0 - one.min(1.0), smooth(0.17, 0.0, two - one))
}

/// What stands around the figure, as a shiny surface shows it: sky, ground, and a large window
/// beside the main light. `rough` blurs it.
pub(crate) fn around(way: V3, rough: f32, sky: V3, below: V3, light: V3, sun: V3) -> V3 {
    let blur = 0.05 + rough * 0.9;
    let up = smooth(-blur, blur, way.y);
    let base = below.mix(sky * (1.0 + 0.5 * way.y.max(0.0)), up);
    // Darker just above the horizon, as walls and hills are.
    let wall = (1.0 - ((way.y - 0.08).abs() / (0.22 + blur)).min(1.0)) * 0.45 * (1.0 - rough);
    let side = v3(0.0, 1.0, 0.0).cross(light).unit();
    let high = light.cross(side);
    let soft = 0.06 + rough * 0.9;
    let front = way.dot(light);
    let window = if front > 0.0 {
        let (u, v) = ((way.dot(side) / front).abs(), (way.dot(high) / front).abs());
        smooth(0.42 + soft, 0.42 - soft, u) * smooth(0.55 + soft, 0.55 - soft, v)
    } else {
        0.0
    };
    base * (1.0 - wall) + sun * (window * 1.9 / (1.0 + 5.0 * rough * rough))
}

/// The bright spot of the main light.
pub(crate) fn spot(normal: V3, light: V3, eye: V3, rough: f32) -> f32 {
    let half = (light + eye).unit();
    let a = (rough * rough).max(0.004);
    let a2 = a * a;
    let h = normal.dot(half).max(0.0);
    let d = h * h * (a2 - 1.0) + 1.0;
    let (nl, nv) = (normal.dot(light).max(0.0), normal.dot(eye).max(0.05));
    let k = (rough + 1.0) * (rough + 1.0) / 8.0;
    let hidden = (nl * (1.0 - k) + k) * (nv * (1.0 - k) + k);
    (a2 / (d * d) * nl / (4.0 * hidden)).min(14.0)
}

/// An iris behind a clear dome. Everything is in the directions of the eye: x to its side, y up,
/// z out. Gives the color before reflections.
pub(crate) fn iris(n: V3, eye: V3, light: V3, color: V3, pupil: f32, wide: f32) -> V3 {
    // The dome bends what we see, so the iris lies deep in the eye and moves against it.
    const DEEP: f32 = 0.66;
    const LARGE: f32 = 0.80;
    let wet = v3(0.012, 0.009, 0.008);
    let c = n.dot(eye).clamp(0.0, 1.0);
    let k = 1.0 - (1.0 - c * c) / (1.34 * 1.34);
    let way = n * (c / 1.34 - k.max(0.0).sqrt()) - eye * (1.0 / 1.34);
    if way.z > -0.05 || n.z < 0.1 {
        return wet;
    }
    let far = ((DEEP - n.z) / way.z).max(0.0);
    let (x, y) = (n.x + way.x * far, n.y + way.y * far);
    let r = (x * x + y * y).sqrt() / LARGE;
    let (cx, cy) = if r > 1e-4 { (x / (r * LARGE), y / (r * LARGE)) } else { (1.0, 0.0) };
    let fine = 1.0 - smooth(0.02, 0.08, wide);
    // Fibers run from the pupil outwards, in two layers, with small holes between them.
    let thread = noise(v3(cx * 15.0, cy * 15.0, r * 2.4)) * 0.6
        + noise(v3(cx * 34.0 + 9.0, cy * 34.0, r * 3.1)) * 0.4;
    let holes = smooth(0.62, 0.85, noise(v3(cx * 7.0, cy * 7.0 + 4.0, r * 6.0)));
    let wavy = pupil * (1.0 + 0.05 * (noise(v3(cx * 6.0, cy * 6.0, 1.0)) - 0.5));
    let t = ((r - wavy) / (1.0 - wavy)).clamp(0.0, 1.0);
    let deep = color * 0.38;
    let bright = color.each(v3(1.9, 1.75, 1.45)) + color * 0.3;
    let mut out = deep.mix(bright, ((thread - 0.5) * 2.1 * fine + 0.45).clamp(0.0, 1.0));
    out = out * (1.0 - 0.5 * holes * fine);
    // A paler ring around the pupil, a dark one at the outside.
    out = out.mix(bright.each(v3(1.15, 0.95, 0.7)), smooth(0.34, 0.1, t) * smooth(0.0, 0.08, t) * 0.55);
    out = out * (1.0 - 0.9 * smooth(0.72, 1.0, r));
    // The dome gathers the light on the far side of the iris.
    let across = -(x * light.x + y * light.y) / LARGE;
    let gathered = (0.5 + 0.75 * across).clamp(0.0, 1.0);
    out = out * (0.55 + 1.9 * gathered * gathered);
    let soft = 0.03 + wide;
    out = wet.mix(out, smooth(-soft, soft, r - wavy));
    out.mix(wet, smooth(1.0 - soft, 1.0 + soft, r))
}

pub(crate) fn noise(p: V3) -> f32 {
    let (x, y, z) = (p.x.floor(), p.y.floor(), p.z.floor());
    let s = |v: f32| v * v * (3.0 - 2.0 * v);
    let (fx, fy, fz) = (s(p.x - x), s(p.y - y), s(p.z - z));
    let (x, y, z) = (x as i32 as u32, y as i32 as u32, z as i32 as u32);
    let at = |dx: u32, dy: u32, dz: u32| {
        chance(
            x.wrapping_add(dx).wrapping_mul(73_856_093)
                ^ y.wrapping_add(dy).wrapping_mul(19_349_663)
                ^ z.wrapping_add(dz).wrapping_mul(83_492_791),
        )
    };
    let m = |a: f32, b: f32, t: f32| a + (b - a) * t;
    m(
        m(m(at(0, 0, 0), at(1, 0, 0), fx), m(at(0, 1, 0), at(1, 1, 0), fx), fy),
        m(m(at(0, 0, 1), at(1, 0, 1), fx), m(at(0, 1, 1), at(1, 1, 1), fx), fy),
        fz,
    )
}
