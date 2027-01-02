//! A traveller of 1899, as a stand-in for whoever walks: overcoat, scarf and bowler hat.
//!
//! The body is described by soft shapes, turned into a mesh once, and bent by its bones.

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Quat, Vec2, Vec3, Vec3Swizzles};

/// In metres, without the hat.
pub const TALL: f32 = 1.76;

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Point {
    pub at: [f32; 3],
    pub normal: [f32; 3],
    /// The fourth number is how much it shines.
    pub color: [f32; 4],
}

#[derive(Clone, Copy)]
enum Bone {
    Pelvis,
    Chest,
    Head,
    ArmLeft,
    ArmRight,
    HandLeft,
    HandRight,
    ThighLeft,
    ThighRight,
    ShinLeft,
    ShinRight,
    FootLeft,
    FootRight,
}
use Bone::*;

// Joints of who stands still, for a height of 1. The figure looks to -z, its right is +x.
const HIP: Vec3 = Vec3::new(0.052, 0.515, 0.);
const KNEE: Vec3 = Vec3::new(0.054, 0.283, -0.006);
const ANKLE: Vec3 = Vec3::new(0.056, 0.048, 0.010);
const SHOULDER: Vec3 = Vec3::new(0.099, 0.788, 0.004);
const ELBOW: Vec3 = Vec3::new(0.140, 0.630, 0.014);
const WRIST: Vec3 = Vec3::new(0.150, 0.482, -0.012);
const WAIST: Vec3 = Vec3::new(0., 0.575, 0.);
const NECK: Vec3 = Vec3::new(0., 0.850, 0.008);

fn smooth(from: f32, to: f32, x: f32) -> f32 {
    let t = ((x - from) / (to - from)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

fn join(a: f32, b: f32, soft: f32) -> f32 {
    let h = (0.5 + 0.5 * (b - a) / soft).clamp(0., 1.);
    b + (a - b) * h - soft * h * (1. - h)
}

fn limb(p: Vec3, a: Vec3, b: Vec3, ra: f32, rb: f32) -> f32 {
    let (pa, ba) = (p - a, b - a);
    let t = (pa.dot(ba) / ba.length_squared()).clamp(0., 1.);
    (pa - ba * t).length() - (ra + (rb - ra) * t)
}

fn egg(p: Vec3, at: Vec3, size: Vec3) -> f32 {
    let q = (p - at) / size;
    let k = q.length();
    k * (k - 1.) / (q / size).length().max(1e-4)
}

/// A value between those at some heights, smoothly.
fn along<const N: usize>(list: &[(f32, f32); N], y: f32) -> f32 {
    for pair in list.windows(2) {
        if y <= pair[1].0 {
            let t = smooth(pair[0].0, pair[1].0, y);
            return pair[0].1 + (pair[1].1 - pair[0].1) * t;
        }
    }
    list[N - 1].1
}

fn mirror(p: Vec3) -> Vec3 {
    Vec3::new(p.x.abs(), p.y, p.z)
}

fn coat(p: Vec3) -> f32 {
    let wide = along(
        &[
            (0.27, 0.132),
            (0.50, 0.099),
            (0.61, 0.083),
            (0.74, 0.101),
            (0.785, 0.101),
            (0.825, 0.074),
            (0.858, 0.046),
        ],
        p.y,
    );
    let deep = along(
        &[
            (0.27, 0.112),
            (0.50, 0.080),
            (0.61, 0.066),
            (0.74, 0.073),
            (0.785, 0.066),
            (0.825, 0.054),
            (0.858, 0.044),
        ],
        p.y,
    );
    // Folds fall from the waist.
    let round = p.x.atan2(p.z);
    let low = smooth(0.58, 0.30, p.y);
    let fold = 1. + low * 0.05 * (round * 9.).sin() + low * 0.03 * (round * 5. + 1.).cos();
    // Open at the back, as coats for riding are.
    let vent =
        smooth(0.018, 0., p.x.abs()) * smooth(0., 0.05, p.z) * smooth(0.47, 0.40, p.y) * 0.02;
    let q = Vec2::new(p.x / (wide * fold), (p.z - 0.004 * low) / (deep * fold));
    let body = (q.length() - 1.) * wide.min(deep) + vent;
    let body = body.max(0.285 - p.y).max(p.y - 0.858);
    let m = mirror(p);
    let sleeve = join(
        limb(m, SHOULDER, ELBOW, 0.037, 0.031),
        limb(m, ELBOW, WRIST, 0.031, 0.026),
        0.015,
    )
    .max((m - WRIST).dot((WRIST - ELBOW).normalize()) - 0.012);
    let all = join(body, sleeve, 0.028);
    // The collar, turned up against the wind.
    let c = p - Vec3::new(0., 0.853, 0.006);
    let ring = (Vec2::new(c.x / 1.0, c.z / 0.95).length() - 0.050 - c.y * 0.25).abs() - 0.006;
    let collar = ring.max(c.y.abs() - 0.024 - 0.008 * smooth(-0.02, 0.05, c.z));
    join(all, collar, 0.012)
}

fn legs(p: Vec3) -> f32 {
    let m = mirror(p);
    let upper = limb(m, HIP, KNEE, 0.046, 0.041);
    let lower = limb(m, KNEE, ANKLE + Vec3::Y * 0.012, 0.042, 0.033);
    join(upper, lower, 0.02)
        .max(0.036 - p.y)
        // The coat hides the rest.
        .max(p.y - 0.40)
}

fn shoes(p: Vec3) -> f32 {
    let m = mirror(p);
    let heel = egg(
        m,
        ANKLE + Vec3::new(0., -0.018, 0.010),
        Vec3::new(0.026, 0.030, 0.034),
    );
    let toe = egg(
        m,
        ANKLE + Vec3::new(0.004, -0.028, -0.062),
        Vec3::new(0.029, 0.021, 0.052),
    );
    let ankle = limb(m, ANKLE, ANKLE + Vec3::Y * 0.03, 0.027, 0.027);
    join(join(heel, toe, 0.030), ankle, 0.02).max(0.003 - p.y)
}

fn hands(p: Vec3) -> f32 {
    let m = mirror(p);
    let way = (WRIST - ELBOW).normalize();
    let palm = WRIST + way * 0.032;
    let mut d = join(
        limb(m, WRIST - way * 0.01, palm, 0.017, 0.019),
        limb(
            m,
            WRIST,
            palm + Vec3::new(-0.020, -0.006, -0.018),
            0.011,
            0.0085,
        ),
        0.010,
    );
    for n in 0..4 {
        let z = (n as f32 - 1.5) * 0.0115;
        let knuckle = palm + Vec3::new(0., -0.008, z - 0.002);
        let bend = knuckle + Vec3::new(0.002, -0.024, 0.);
        let tip = bend + Vec3::new(-0.014, -0.014, 0.);
        let finger = limb(m, knuckle, bend, 0.0078, 0.0070).min(limb(m, bend, tip, 0.0070, 0.0060));
        d = join(d, finger, 0.006);
    }
    d
}

const SKULL: Vec3 = Vec3::new(0., 0.938, -0.002);

fn head(p: Vec3) -> f32 {
    let m = mirror(p);
    let skull = egg(p, SKULL, Vec3::new(0.0435, 0.056, 0.055));
    let jaw = egg(
        p,
        Vec3::new(0., 0.900, -0.020),
        Vec3::new(0.032, 0.034, 0.034),
    );
    let neck = limb(
        p,
        NECK - Vec3::Y * 0.02,
        NECK + Vec3::Y * 0.045,
        0.031,
        0.030,
    );
    let nose = limb(
        p,
        Vec3::new(0., 0.930, -0.054),
        Vec3::new(0., 0.911, -0.064),
        0.0045,
        0.0078,
    );
    let ear = egg(
        m,
        Vec3::new(0.044, 0.922, 0.004),
        Vec3::new(0.0055, 0.0165, 0.0105),
    );
    join(
        join(join(join(skull, jaw, 0.022), neck, 0.020), nose, 0.009),
        ear,
        0.004,
    )
}

fn hair(p: Vec3) -> f32 {
    let m = mirror(p);
    let cap = egg(
        p,
        SKULL + Vec3::new(0., 0., 0.003),
        Vec3::new(0.0468, 0.060, 0.0575),
    );
    // Not in the face, and short at the neck.
    let cap = cap
        .max(0.898 - p.y + smooth(0., -0.03, p.z) * 0.05)
        .max(-0.016 - p.z);
    let moustache = limb(
        m,
        Vec3::new(0., 0.9015, -0.0575),
        Vec3::new(0.023, 0.8965, -0.047),
        0.0062,
        0.0028,
    );
    cap.min(moustache)
}

fn hat(p: Vec3) -> f32 {
    // It sits a little forward.
    let p = p - Vec3::new(0., 0.966, -0.002);
    let p = Vec3::new(p.x, p.y + p.z * 0.05, p.z);
    let flat = Vec2::new(p.x / 0.90, p.z).length();
    let crown = {
        let q = Vec2::new(flat / 0.0585, (p.y - 0.006).max(0.) / 0.066);
        ((q.x.powf(2.6) + q.y.powf(2.6)).powf(1. / 2.6) - 1.) * 0.055
    };
    let crown = crown.max(-p.y - 0.004);
    // The brim rolls up at the sides.
    let roll = smooth(0.06, 0.098, flat) * (0.006 + 0.016 * (p.x / flat.max(1e-3)).powi(2));
    let brim = Vec2::new((flat - 0.092).max(0.), p.y - roll).length() - 0.0036;
    let brim = brim.max(0.045 - flat);
    join(crown, brim, 0.007)
}

fn scarf(p: Vec3) -> f32 {
    let c = p - Vec3::new(0., 0.868, 0.004);
    let ring = |y: f32, wide: f32, thick: f32| {
        let flat = Vec2::new(c.x, c.z * 1.05).length() - wide;
        Vec2::new(flat, (c.y - y - c.z * 0.12) * 0.8).length() - thick
    };
    join(
        ring(-0.006, 0.044, 0.0135),
        ring(0.014, 0.039, 0.012),
        0.005,
    )
}

fn stick(p: Vec3) -> f32 {
    let grip = WRIST + (WRIST - ELBOW).normalize() * 0.046 + Vec3::new(-0.006, 0., -0.004);
    let knob = egg(p, grip + Vec3::Y * 0.020, Vec3::splat(0.0125));
    let pole = limb(
        p,
        grip + Vec3::Y * 0.018,
        Vec3::new(grip.x + 0.006, 0.006, grip.z - 0.05),
        0.0058,
        0.0042,
    );
    knob.min(pole)
}

type Weights = [(usize, f32); 3];

const fn whole(bone: Bone) -> Weights {
    [(bone as usize, 1.), (0, 0.), (0, 0.)]
}

/// Bends over a joint without a crease.
fn bend(p: Vec3, joint: Vec3, upper: Bone, lower: Bone, soft: f32) -> Weights {
    let t = smooth(joint.y + soft, joint.y - soft, p.y);
    [(upper as usize, 1. - t), (lower as usize, t), (0, 0.)]
}

fn coat_bones(p: Vec3) -> Weights {
    let m = mirror(p);
    let right = p.x > 0.;
    let arm = limb(m, SHOULDER, ELBOW, 0.037, 0.031).min(limb(m, ELBOW, WRIST, 0.031, 0.026));
    if arm < 0.012 && m.x > 0.075 + smooth(0.80, 0.70, p.y) * 0.02 {
        let (upper, lower) = if right {
            (ArmRight, HandRight)
        } else {
            (ArmLeft, HandLeft)
        };
        let t = smooth(ELBOW.y + 0.03, ELBOW.y - 0.03, p.y);
        let body = smooth(0.110, 0.085, m.x) * smooth(0.76, 0.80, p.y);
        return [
            (upper as usize, (1. - t) * (1. - body)),
            (lower as usize, t),
            (Chest as usize, (1. - t) * body),
        ];
    }
    if p.y > 0.53 {
        let t = smooth(0.53, 0.64, p.y);
        return [(Pelvis as usize, 1. - t), (Chest as usize, t), (0, 0.)];
    }
    // The skirt goes along with both legs, more with the nearer one.
    let pull = smooth(0.50, 0.32, p.y) * 0.72;
    let t = smooth(-0.07, 0.07, p.x);
    [
        (Pelvis as usize, 1. - pull),
        (ThighRight as usize, pull * t),
        (ThighLeft as usize, pull * (1. - t)),
    ]
}

fn leg_bones(p: Vec3) -> Weights {
    let (upper, lower) = if p.x > 0. {
        (ThighRight, ShinRight)
    } else {
        (ThighLeft, ShinLeft)
    };
    bend(p, KNEE, upper, lower, 0.03)
}

fn shoe_bones(p: Vec3) -> Weights {
    whole(if p.x > 0. { FootRight } else { FootLeft })
}

fn hand_bones(p: Vec3) -> Weights {
    whole(if p.x > 0. { HandRight } else { HandLeft })
}

struct Part {
    shape: fn(Vec3) -> f32,
    low: Vec3,
    high: Vec3,
    fine: f32,
    color: fn(Vec3) -> (Vec3, f32),
    bones: fn(Vec3) -> Weights,
}

const PARTS: [Part; 8] = [
    Part {
        shape: coat,
        low: Vec3::new(-0.20, 0.27, -0.15),
        high: Vec3::new(0.20, 0.90, 0.15),
        fine: 0.0068,
        color: |p| {
            // The buttons are in front, and the lapels are velvet.
            let m = mirror(p);
            let velvet = p.z < 0. && p.y > 0.70 && (m.x - (p.y - 0.68) * 0.30).abs() < 0.016;
            let buttons = p.z < -0.04
                && (m.x - 0.022).abs() < 0.006
                && ((p.y * 18.).fract() - 0.5).abs() < 0.11
                && p.y < 0.72
                && p.y > 0.50;
            if buttons {
                (Vec3::new(0.30, 0.20, 0.07), 0.8)
            } else if velvet || p.y > 0.838 {
                (Vec3::new(0.016, 0.018, 0.026), 0.1)
            } else {
                (Vec3::new(0.050, 0.060, 0.082), 0.05)
            }
        },
        bones: coat_bones,
    },
    Part {
        shape: legs,
        low: Vec3::new(-0.13, 0.03, -0.09),
        high: Vec3::new(0.13, 0.50, 0.09),
        fine: 0.0070,
        color: |p| {
            // A fine stripe.
            let stripe = ((p.x * 260.).sin() > 0.93) as u8 as f32;
            (Vec3::new(0.052, 0.049, 0.048) * (1. + stripe * 0.8), 0.03)
        },
        bones: leg_bones,
    },
    Part {
        shape: shoes,
        low: Vec3::new(-0.10, -0.006, -0.13),
        high: Vec3::new(0.10, 0.11, 0.06),
        fine: 0.0045,
        color: |_| (Vec3::new(0.018, 0.012, 0.010), 0.75),
        bones: shoe_bones,
    },
    Part {
        shape: hands,
        low: Vec3::new(-0.19, 0.37, -0.07),
        high: Vec3::new(0.19, 0.51, 0.04),
        fine: 0.0034,
        color: |_| (Vec3::new(0.52, 0.30, 0.20), 0.15),
        bones: hand_bones,
    },
    Part {
        shape: head,
        low: Vec3::new(-0.06, 0.83, -0.085),
        high: Vec3::new(0.06, 1.01, 0.07),
        fine: 0.0034,
        color: |p| {
            let m = mirror(p);
            let eye = (m - Vec3::new(0.0165, 0.9285, -0.0505)).length();
            if eye < 0.0052 {
                (Vec3::new(0.02, 0.014, 0.01), 0.9)
            } else {
                let cheek = smooth(0.022, 0., (m - Vec3::new(0.022, 0.912, -0.046)).length());
                (
                    Vec3::new(0.53, 0.31, 0.21).lerp(Vec3::new(0.58, 0.22, 0.15), cheek * 0.6),
                    0.15,
                )
            }
        },
        bones: |_| whole(Head),
    },
    Part {
        shape: hair,
        low: Vec3::new(-0.06, 0.885, -0.075),
        high: Vec3::new(0.06, 1.01, 0.07),
        fine: 0.0032,
        color: |p| {
            let strand = (p.x * 900.).sin() * 0.25 + (p.y * 70.).sin() * 0.1;
            (Vec3::new(0.070, 0.036, 0.018) * (1. + strand), 0.3)
        },
        bones: |_| whole(Head),
    },
    Part {
        shape: hat,
        low: Vec3::new(-0.11, 0.945, -0.11),
        high: Vec3::new(0.11, 1.05, 0.11),
        fine: 0.0036,
        color: |p| {
            let y = p.y - 0.966 + p.z * 0.05;
            let flat = Vec2::new(p.x / 0.90, p.z).length();
            let ribbon = (0.008..0.027).contains(&y) && flat < 0.066;
            if ribbon {
                (Vec3::new(0.010, 0.010, 0.012), 0.5)
            } else {
                (Vec3::new(0.030, 0.026, 0.025), 0.12)
            }
        },
        bones: |_| whole(Head),
    },
    Part {
        shape: scarf,
        low: Vec3::new(-0.075, 0.83, -0.075),
        high: Vec3::new(0.075, 0.92, 0.075),
        fine: 0.0036,
        color: |p| {
            let knit = 0.86 + 0.14 * (p.y * 800. + (p.x.atan2(p.z) * 30.).sin()).sin();
            (Vec3::new(0.46, 0.050, 0.028) * knit, 0.02)
        },
        bones: |p| {
            let t = smooth(0.855, 0.885, p.y) * 0.6;
            [(Chest as usize, 1. - t), (Head as usize, t), (0, 0.)]
        },
    },
];

const STICK: Part = Part {
    shape: stick,
    low: Vec3::new(0.12, -0.002, -0.10),
    high: Vec3::new(0.18, 0.48, 0.02),
    fine: 0.0042,
    color: |p| {
        if p.y > 0.442 {
            (Vec3::new(0.50, 0.47, 0.42), 1.)
        } else {
            (Vec3::new(0.10, 0.040, 0.016), 0.6)
        }
    },
    bones: |_| whole(HandRight),
};

struct Corner {
    at: Vec3,
    normal: Vec3,
    color: [f32; 4],
    bones: Weights,
}

/// The mesh of someone who stands still.
pub struct Body {
    corners: Vec<Corner>,
    pub order: Vec<u32>,
}

impl Body {
    pub fn new() -> Self {
        let mut body = Self {
            corners: Vec::new(),
            order: Vec::new(),
        };
        for part in PARTS.iter().chain([&STICK]) {
            body.add(part);
        }
        body
    }

    pub fn len(&self) -> usize {
        self.corners.len()
    }

    /// Surface nets: one corner in each small cube that the surface passes, near its middle.
    fn add(&mut self, part: &Part) {
        let size = ((part.high - part.low) / part.fine).ceil().as_uvec3() + 1;
        let (nx, ny, nz) = (size.x as usize, size.y as usize, size.z as usize);
        let index = |x: usize, y: usize, z: usize| (z * ny + y) * nx + x;
        let point = |x: usize, y: usize, z: usize| {
            part.low + Vec3::new(x as f32, y as f32, z as f32) * part.fine
        };
        let mut field = Vec::with_capacity(nx * ny * nz);
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    field.push((part.shape)(point(x, y, z)));
                }
            }
        }
        let mut names = vec![u32::MAX; field.len()];
        for z in 0..nz - 1 {
            for y in 0..ny - 1 {
                for x in 0..nx - 1 {
                    let corner = |n: usize| (x + (n & 1), y + (n >> 1 & 1), z + (n >> 2));
                    let value = |n: usize| {
                        let (x, y, z) = corner(n);
                        field[index(x, y, z)]
                    };
                    let (mut sum, mut count) = (Vec3::ZERO, 0.);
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
                        let (u, v) = (value(a), value(b));
                        if (u < 0.) != (v < 0.) {
                            let (p, q) = (corner(a), corner(b));
                            sum += point(p.0, p.1, p.2).lerp(point(q.0, q.1, q.2), u / (u - v));
                            count += 1.;
                        }
                    }
                    if count == 0. {
                        continue;
                    }
                    let at = sum / count;
                    let e = part.fine * 0.6;
                    let slope = |way: Vec3| (part.shape)(at + way * e) - (part.shape)(at - way * e);
                    let normal = Vec3::new(slope(Vec3::X), slope(Vec3::Y), slope(Vec3::Z));
                    let (color, shine) = (part.color)(at);
                    names[index(x, y, z)] = self.corners.len() as u32;
                    self.corners.push(Corner {
                        at,
                        normal: normal.normalize_or(Vec3::Y),
                        color: color.extend(shine).to_array(),
                        bones: (part.bones)(at),
                    });
                }
            }
        }
        for z in 1..nz - 1 {
            for y in 1..ny - 1 {
                for x in 1..nx - 1 {
                    let here = field[index(x, y, z)] < 0.;
                    let mut quad = |there: f32, a: usize, b: usize, c: usize, d: usize| {
                        if here != (there < 0.) {
                            let (a, b, c, d) = (names[a], names[b], names[c], names[d]);
                            if [a, b, c, d].iter().all(|&n| n != u32::MAX) {
                                self.order.extend([a, b, c, a, c, d]);
                            }
                        }
                    };
                    let n = index;
                    quad(
                        field[n(x + 1, y, z)],
                        n(x, y - 1, z - 1),
                        n(x, y, z - 1),
                        n(x, y, z),
                        n(x, y - 1, z),
                    );
                    quad(
                        field[n(x, y + 1, z)],
                        n(x - 1, y, z - 1),
                        n(x, y, z - 1),
                        n(x, y, z),
                        n(x - 1, y, z),
                    );
                    quad(
                        field[n(x, y, z + 1)],
                        n(x - 1, y - 1, z),
                        n(x, y - 1, z),
                        n(x, y, z),
                        n(x - 1, y, z),
                    );
                }
            }
        }
    }

    /// Bends the body for this moment of the walk.
    pub fn pose(
        &self,
        walker: &Walker,
        foot: Vec3,
        ground: impl Fn(Vec2) -> f32,
        time: f32,
        out: &mut Vec<Point>,
    ) {
        let bones = bones(walker, foot, ground, time);
        out.clear();
        out.extend(self.corners.iter().map(|corner| {
            let (mut at, mut normal) = (Vec3::ZERO, Vec3::ZERO);
            for &(bone, weight) in &corner.bones {
                if weight > 0. {
                    at += bones[bone].transform_point3(corner.at) * weight;
                    normal += bones[bone].transform_vector3(corner.normal) * weight;
                }
            }
            Point {
                at: at.to_array(),
                normal: normal.to_array(),
                color: corner.color,
            }
        }));
    }
}

fn flip(p: Vec3) -> Vec3 {
    Vec3::new(-p.x, p.y, p.z)
}

/// Where each bone is, from the place where the figure stands: turns what stands still into the pose.
fn bones(walker: &Walker, foot: Vec3, ground: impl Fn(Vec2) -> f32, time: f32) -> [Mat4; 13] {
    let speed = walker.speed / TALL;
    let run = smooth(1.6, 3.2, speed);
    let go = smooth(0.02, 0.5, speed);
    let phase = walker.stride;
    let world = Mat4::from_rotation_y(-walker.heading) * Mat4::from_scale(Vec3::splat(TALL));
    // For the height of the ground under each foot.
    let uneven = |at: Vec3| {
        let p = foot + world.transform_point3(at);
        ((ground(p.xz()) - foot.y) / TALL).clamp(-0.12, 0.12)
    };

    // The pelvis falls and rises twice in each step, and turns with the legs.
    let turn = phase * std::f32::consts::TAU;
    let bob = -0.020 * go - 0.022 * run - (turn * 2. - 0.7).cos() * (0.011 * go + 0.018 * run);
    let breath = (time * 1.6).sin() * 0.0018 * (1. - go);
    let sway = turn.sin() * 0.011 * go * (1. - run);
    let lean = 0.035 * go + 0.17 * run;
    let twist = turn.cos() * 0.10 * go;
    let base = Vec3::new(sway, bob + uneven(Vec3::ZERO), 0.);
    let at = |joint: Vec3, rotation: Quat, place: Vec3| {
        Mat4::from_translation(place) * Mat4::from_quat(rotation) * Mat4::from_translation(-joint)
    };
    let pelvis = at(
        WAIST,
        Quat::from_rotation_y(twist) * Quat::from_rotation_x(-lean * 0.5),
        WAIST + base,
    );
    let chest_turn = Quat::from_rotation_y(-twist * 1.2) * Quat::from_rotation_x(-lean);
    let chest_place = pelvis.transform_point3(WAIST) + Vec3::Y * breath;
    let chest = at(WAIST, chest_turn, chest_place);
    // The head stays level, and looks around when there is time.
    let look = (time * 0.37).sin() * (time * 0.23).cos() * 0.5 * (1. - go);
    let head = at(
        NECK,
        Quat::from_rotation_y(look) * Quat::from_rotation_x(-0.03 - lean * 0.25),
        chest.transform_point3(NECK),
    );

    let mut all = [Mat4::IDENTITY; 13];
    all[Pelvis as usize] = pelvis;
    all[Chest as usize] = chest;
    all[Head as usize] = head;

    // A foot stands on the ground for part of a step, and goes back just as fast as the ground.
    let stand = 0.62 - 0.27 * run;
    let step = walker.step_length() / TALL;
    for (right, upper, lower, sole) in [
        (true, ThighRight, ShinRight, FootRight),
        (false, ThighLeft, ShinLeft, FootLeft),
    ] {
        let side = |p: Vec3| if right { p } else { flip(p) };
        let t = (phase + if right { 0. } else { 0.5 }).rem_euclid(1.);
        let half = step * stand / 2.;
        let (z, lift, pitch) = if t < stand {
            let s = t / stand;
            // Heel first, then flat, then over the toes.
            let pitch = smooth(0.16, 0., s) * 0.30 - smooth(0.62, 1., s) * (0.55 + 0.25 * run);
            (-half + 2. * half * s, smooth(0.62, 1., s) * 0.045, pitch)
        } else {
            let s = (t - stand) / (1. - stand);
            let ease = s * s * (3. - 2. * s);
            let high =
                (s * std::f32::consts::PI).sin() * (0.050 + 0.17 * run) + 0.045 * (1. - s).powi(3);
            let pitch = -(0.55 + 0.25 * run) * (1. - s).powi(2) + 0.30 * s * s;
            (half - 2. * half * ease, high, pitch)
        };
        let rest = side(ANKLE);
        let mut ankle = rest + Vec3::new(0., lift * go, z * go);
        ankle.x *= 1. - 0.45 * go;
        ankle.y += uneven(Vec3::new(ankle.x, 0., ankle.z));
        let pitch = pitch * go;
        let hip = pelvis.transform_point3(side(HIP));
        // The knee follows from both ends.
        let (thigh, shin) = (HIP.distance(KNEE), KNEE.distance(ANKLE));
        let most = (thigh + shin) * 0.9995;
        let mut to = ankle - hip;
        if to.length() > most {
            to = to.normalize() * most;
            ankle = hip + to;
        }
        let far = to.length();
        let way = to / far;
        let cos = ((thigh * thigh + far * far - shin * shin) / (2. * thigh * far)).clamp(-1., 1.);
        let forward = (Vec3::NEG_Z - way * Vec3::NEG_Z.dot(way)).normalize();
        let knee = hip + (way * cos + forward * (1. - cos * cos).sqrt()) * thigh;
        let turn = |from: Vec3, to: Vec3| Quat::from_rotation_arc(from.normalize(), to.normalize());
        all[upper as usize] = at(side(HIP), turn(side(KNEE) - side(HIP), knee - hip), hip);
        all[lower as usize] = at(side(KNEE), turn(rest - side(KNEE), ankle - knee), knee);
        all[sole as usize] = at(rest, Quat::from_rotation_x(pitch), ankle);
    }
    for (right, upper, lower) in [(true, ArmRight, HandRight), (false, ArmLeft, HandLeft)] {
        let side = |p: Vec3| if right { p } else { flip(p) };
        // Against the leg of the same side.
        let t = (phase + if right { 0.02 } else { 0.52 }) * std::f32::consts::TAU;
        let amount = if right { 0.24 } else { 0.38 };
        let swing = -t.cos() * (amount * go + 0.35 * run) - 0.02;
        let bend = 0.16 + 0.16 * go + 1.15 * run + t.cos().min(0.).abs() * 0.18 * go;
        let sign = if right { 1. } else { -1. };
        let arm = chest_turn * Quat::from_rotation_x(swing) * Quat::from_rotation_z(-0.02 * sign);
        let shoulder = chest.transform_point3(side(SHOULDER));
        all[upper as usize] = at(side(SHOULDER), arm, shoulder);
        let elbow = all[upper as usize].transform_point3(side(ELBOW));
        all[lower as usize] = at(side(ELBOW), arm * Quat::from_rotation_x(bend), elbow);
    }
    all.map(|bone| world * bone)
}

/// How a figure moves over the land.
#[derive(Clone, Copy, Debug)]
pub struct Walker {
    pub place: Vec2,
    /// From north to the east, in radians.
    pub heading: f32,
    /// 0 to 1 for two steps.
    pub stride: f32,
    /// Metres a second.
    pub speed: f32,
}

pub const WALK: f32 = 1.7;
pub const RUN: f32 = 7.;

impl Walker {
    /// The way of two steps, in metres. Who goes faster takes longer and more steps.
    fn step_length(&self) -> f32 {
        0.75 + self.speed * 0.52
    }

    /// `way` is where to go, at most 1 long.
    pub fn step(&mut self, way: Vec2, run: bool, seconds: f32) -> Vec2 {
        let wanted = way.length().min(1.) * if run { RUN } else { WALK };
        self.speed += (wanted - self.speed) * (1. - (-seconds * 5.).exp());
        if way.length() > 0.01 {
            let off = turn_between(self.heading, way.x.atan2(-way.y));
            self.heading += off * (1. - (-seconds * 8.).exp());
        }
        self.stride = (self.stride + self.speed * seconds / self.step_length()).fract();
        Vec2::new(self.heading.sin(), -self.heading.cos()) * self.speed * seconds
    }
}

pub(crate) fn turn_between(from: f32, to: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    (to - from + PI).rem_euclid(TAU) - PI
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feet_that_stand_do_not_slide() {
        let mut walker = Walker {
            place: Vec2::ZERO,
            heading: 0.4,
            stride: 0.,
            speed: WALK,
        };
        let mut last: Option<Vec3> = None;
        let (mut slid, mut steps) = (0f32, 0);
        for _ in 0..200 {
            let by = walker.step(Vec2::new(0.4f32.sin(), -0.4f32.cos()), false, 0.01);
            walker.place += by;
            let foot = Vec3::new(walker.place.x, 0., walker.place.y);
            let bones = bones(&walker, foot, |_| 0., 0.);
            let sole = foot + bones[FootRight as usize].transform_point3(ANKLE);
            let stands = (0.1..0.35).contains(&walker.stride);
            if let (Some(last), true) = (last, stands) {
                slid = slid.max((sole - last).xz().length());
                steps += 1;
            }
            last = stands.then_some(sole);
        }
        assert!(steps > 30);
        assert!(slid < 0.003, "{slid}");
    }

    #[test]
    fn a_body_is_whole() {
        let body = Body::new();
        assert!((20_000..120_000).contains(&body.len()), "{}", body.len());
        assert!(body.order.iter().all(|&n| (n as usize) < body.len()));
        for corner in &body.corners {
            let sum: f32 = corner.bones.iter().map(|(_, weight)| weight).sum();
            assert!((sum - 1.).abs() < 1e-3);
        }
    }
}
