//! Just enough vectors and matrices.

use std::ops::{Add, Mul, Neg, Sub};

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
    pub fn all(v: f32) -> V3 {
        v3(v, v, v)
    }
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
    pub fn unit(self) -> V3 {
        self * (1.0 / self.length().max(1e-9))
    }
    pub fn each(self, o: V3) -> V3 {
        v3(self.x * o.x, self.y * o.y, self.z * o.z)
    }
    pub fn mix(self, o: V3, t: f32) -> V3 {
        self + (o - self) * t
    }
    pub fn abs(self) -> V3 {
        v3(self.x.abs(), self.y.abs(), self.z.abs())
    }
    pub fn min(self, o: V3) -> V3 {
        v3(self.x.min(o.x), self.y.min(o.y), self.z.min(o.z))
    }
    pub fn max(self, o: V3) -> V3 {
        v3(self.x.max(o.x), self.y.max(o.y), self.z.max(o.z))
    }
    pub fn largest(self) -> f32 {
        self.x.max(self.y).max(self.z)
    }
    pub fn mirrored(self) -> V3 {
        v3(-self.x, self.y, self.z)
    }
}

impl Add for V3 {
    type Output = V3;
    fn add(self, o: V3) -> V3 {
        v3(self.x + o.x, self.y + o.y, self.z + o.z)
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
    fn mul(self, s: f32) -> V3 {
        v3(self.x * s, self.y * s, self.z * s)
    }
}
impl Neg for V3 {
    type Output = V3;
    fn neg(self) -> V3 {
        v3(-self.x, -self.y, -self.z)
    }
}

/// A turn, a stretch and a move. `x`, `y` and `z` are the columns.
#[derive(Clone, Copy, Debug)]
pub struct Place {
    pub x: V3,
    pub y: V3,
    pub z: V3,
    pub at: V3,
}

impl Place {
    pub const HERE: Place = Place {
        x: v3(1.0, 0.0, 0.0),
        y: v3(0.0, 1.0, 0.0),
        z: v3(0.0, 0.0, 1.0),
        at: v3(0.0, 0.0, 0.0),
    };

    /// Turned around x, then y, then z, in degrees.
    pub fn turned(degrees: V3) -> Place {
        let (sx, cx) = degrees.x.to_radians().sin_cos();
        let (sy, cy) = degrees.y.to_radians().sin_cos();
        let (sz, cz) = degrees.z.to_radians().sin_cos();
        Place {
            x: v3(cy * cz, cy * sz, -sy),
            y: v3(sx * sy * cz - cx * sz, sx * sy * sz + cx * cz, sx * cy),
            z: v3(cx * sy * cz + sx * sz, cx * sy * sz - sx * cz, cx * cy),
            at: V3::default(),
        }
    }

    /// Turned around a line through the origin, in degrees.
    pub fn around(line: V3, degrees: f32) -> Place {
        let (s, c) = degrees.to_radians().sin_cos();
        let turn = |v: V3| v * c + line.cross(v) * s + line * (line.dot(v) * (1.0 - c));
        Place { x: turn(Place::HERE.x), y: turn(Place::HERE.y), z: turn(Place::HERE.z), at: V3::default() }
    }

    pub fn way(&self, v: V3) -> V3 {
        self.x * v.x + self.y * v.y + self.z * v.z
    }

    pub fn point(&self, v: V3) -> V3 {
        self.way(v) + self.at
    }

    /// Undoes `way` for a turn without a stretch.
    pub fn back(&self, v: V3) -> V3 {
        v3(v.dot(self.x), v.dot(self.y), v.dot(self.z))
    }

    pub fn then(&self, inner: &Place) -> Place {
        Place {
            x: self.way(inner.x),
            y: self.way(inner.y),
            z: self.way(inner.z),
            at: self.point(inner.at),
        }
    }
}

pub fn smooth(from: f32, to: f32, v: f32) -> f32 {
    let t = ((v - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// An unforeseeable number from 0 to 1 for each whole number.
pub fn chance(n: u32) -> f32 {
    let mut h = n.wrapping_mul(0x9E37_79B1) ^ 0x5bd1_e995;
    h ^= h >> 15;
    h = h.wrapping_mul(0x85EB_CA77);
    h ^= h >> 13;
    (h & 0xff_ffff) as f32 / 16_777_215.0
}
