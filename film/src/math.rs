use std::ops::{Add, AddAssign, Div, Mul, Neg, Sub};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct V3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

pub const fn v3(x: f32, y: f32, z: f32) -> V3 {
    V3 { x, y, z }
}

impl V3 {
    pub const ZERO: V3 = v3(0.0, 0.0, 0.0);
    pub const ONE: V3 = v3(1.0, 1.0, 1.0);
    pub const UP: V3 = v3(0.0, 1.0, 0.0);

    pub fn dot(self, o: V3) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }
    pub fn cross(self, o: V3) -> V3 {
        v3(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }
    pub fn length(self) -> f32 {
        self.dot(self).sqrt()
    }
    /// The same way with length 1. Up, if there is no way.
    pub fn unit(self) -> V3 {
        let l = self.length();
        if l > 1e-20 && l.is_finite() {
            self / l
        } else {
            V3::UP
        }
    }
    pub fn min(self, o: V3) -> V3 {
        v3(self.x.min(o.x), self.y.min(o.y), self.z.min(o.z))
    }
    pub fn max(self, o: V3) -> V3 {
        v3(self.x.max(o.x), self.y.max(o.y), self.z.max(o.z))
    }
    pub fn mix(self, o: V3, t: f32) -> V3 {
        self + (o - self) * t
    }
    pub fn times(self, o: V3) -> V3 {
        v3(self.x * o.x, self.y * o.y, self.z * o.z)
    }
    /// Without the share that points along `n`.
    pub fn beside(self, n: V3) -> V3 {
        self - n * self.dot(n)
    }
    /// Turned around the unit `axis` by `angle` in radians.
    pub fn turned(self, axis: V3, angle: f32) -> V3 {
        let (s, c) = angle.sin_cos();
        self * c + axis.cross(self) * s + axis * (axis.dot(self) * (1.0 - c))
    }
    pub(crate) fn axis(self, i: usize) -> f32 {
        [self.x, self.y, self.z][i]
    }
    pub(crate) fn array(self) -> [f32; 3] {
        [self.x, self.y, self.z]
    }
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

impl Add for V3 {
    type Output = V3;
    fn add(self, o: V3) -> V3 {
        v3(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}
impl AddAssign for V3 {
    fn add_assign(&mut self, o: V3) {
        *self = *self + o;
    }
}
impl Sub for V3 {
    type Output = V3;
    fn sub(self, o: V3) -> V3 {
        v3(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}
impl Mul<f32> for V3 {
    type Output = V3;
    fn mul(self, f: f32) -> V3 {
        v3(self.x * f, self.y * f, self.z * f)
    }
}
impl Div<f32> for V3 {
    type Output = V3;
    fn div(self, f: f32) -> V3 {
        self * (1.0 / f)
    }
}
impl Neg for V3 {
    type Output = V3;
    fn neg(self) -> V3 {
        self * -1.0
    }
}

pub fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// 0 below `a`, 1 above `b`, soft in between.
pub fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The same numbers every time, so that a scene always looks the same.
#[derive(Clone, Debug)]
pub struct Luck(u64);

impl Luck {
    pub fn new(seed: u64) -> Luck {
        Luck(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x1234_5678_9ABC_DEF1)
    }
    /// From 0 up to 1.
    pub fn one(&mut self) -> f32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 24) as f32
    }
    pub fn between(&mut self, a: f32, b: f32) -> f32 {
        mix(a, b, self.one())
    }
    /// From -1 to 1, mostly near 0.
    pub fn about(&mut self) -> f32 {
        self.one() + self.one() - 1.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        ((self.one() * n as f32) as usize).min(n.saturating_sub(1))
    }
}

fn chance(x: i32, y: i32, z: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(73_856_093)
        ^ (y as u32).wrapping_mul(19_349_663)
        ^ (z as u32).wrapping_mul(83_492_791);
    h = (h ^ (h >> 16)).wrapping_mul(0x7feb_352d);
    h = (h ^ (h >> 15)).wrapping_mul(0x846c_a68b);
    ((h ^ (h >> 16)) >> 8) as f32 / 16_777_216.0
}

/// Smooth random hills between 0 and 1, about one for each unit.
pub fn noise(p: V3) -> f32 {
    let (i, j, k) = (p.x.floor(), p.y.floor(), p.z.floor());
    let soft = |t: f32| t * t * (3.0 - 2.0 * t);
    let (x, y, z) = (soft(p.x - i), soft(p.y - j), soft(p.z - k));
    let (i, j, k) = (i as i32, j as i32, k as i32);
    let c =
        |a: i32, b: i32, c: i32| chance(i.wrapping_add(a), j.wrapping_add(b), k.wrapping_add(c));
    mix(
        mix(
            mix(c(0, 0, 0), c(1, 0, 0), x),
            mix(c(0, 1, 0), c(1, 1, 0), x),
            y,
        ),
        mix(
            mix(c(0, 0, 1), c(1, 0, 1), x),
            mix(c(0, 1, 1), c(1, 1, 1), x),
            y,
        ),
        z,
    )
}

/// Hills with smaller hills on them, around 0.5.
pub fn hills(p: V3, layers: u32) -> f32 {
    let (mut sum, mut all, mut size, mut q) = (0.0, 0.0, 1.0, p);
    for _ in 0..layers {
        sum += noise(q) * size;
        all += size;
        size *= 0.5;
        q = q * 2.03 + v3(17.1, 9.2, 5.3);
    }
    sum / all.max(1e-6)
}
