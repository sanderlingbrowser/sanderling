//! How far a point is from the surface of a figure, and what color is there.

use crate::math::{V3, smooth, v3};
use crate::scene::{Form, Scene, Shape, Surface, Use};

/// What the surface looks like at a point.
#[derive(Clone, Copy, Debug, Default)]
pub struct Look {
    pub color: V3,
    pub second: V3,
    pub speckles: f32,
    pub feathers: f32,
    pub gloss: f32,
    pub glow: f32,
    pub surface: Surface,
    pub fur: f32,
    pub plume: f32,
    pub panels: f32,
}

impl Look {
    fn mix(self, o: Look, t: f32) -> Look {
        let m = |a: f32, b: f32| a + (b - a) * t;
        Look {
            color: self.color.mix(o.color, t),
            second: self.second.mix(o.second, t),
            speckles: m(self.speckles, o.speckles),
            feathers: m(self.feathers, o.feathers),
            gloss: m(self.gloss, o.gloss),
            glow: m(self.glow, o.glow),
            surface: if t < 0.5 { self.surface } else { o.surface },
            fur: m(self.fur, o.fur),
            plume: m(self.plume, o.plume),
            panels: m(self.panels, o.panels),
        }
    }
}

impl Shape {
    pub fn distance(&self, point: V3) -> f32 {
        if let Form::Limb { to, thick, thin } = self.form {
            return limb(point, self.at, to, thick, thin);
        }
        if let Form::Rod { to, thick, thin, round } = self.form {
            let way = (to - self.at).unit() * round;
            return rod(point, self.at + way, to - way, thick - round, thin - round) - round;
        }
        if let Form::Web { to, and, thick } = self.form {
            return web(point, self.at, to, and) - thick;
        }
        let p = self.turn.back(point - self.at);
        match self.form {
            Form::Ball { size } => {
                let a = v3(p.x / size.x, p.y / size.y, p.z / size.z);
                let b = v3(a.x / size.x, a.y / size.y, a.z / size.z);
                let (ka, kb) = (a.length(), b.length());
                if kb < 1e-6 {
                    return -size.x.min(size.y).min(size.z);
                }
                ka * (ka - 1.0) / kb
            },
            Form::Box { size, round } => {
                let q = p.abs() - size + V3::all(round);
                q.max(V3::default()).length() + q.largest().min(0.0) - round
            },
            Form::Ring { wide, thick } => {
                let across = (p.x * p.x + p.z * p.z).sqrt() - wide;
                (across * across + p.y * p.y).sqrt() - thick
            },
            Form::Limb { .. } | Form::Rod { .. } | Form::Web { .. } => unreachable!(),
        }
    }

    /// The smallest box around it, without what melting adds.
    pub fn bounds(&self) -> (V3, V3) {
        let size = match self.form {
            Form::Limb { to, thick, thin } | Form::Rod { to, thick, thin, .. } => {
                let (a, b) = (V3::all(thick), V3::all(thin));
                return ((self.at - a).min(to - b), (self.at + a).max(to + b));
            },
            Form::Web { to, and, thick } => {
                let t = V3::all(thick);
                return (self.at.min(to).min(and) - t, self.at.max(to).max(and) + t);
            },
            Form::Ball { size } | Form::Box { size, .. } => size,
            Form::Ring { wide, thick } => v3(wide + thick, thick, wide + thick),
        };
        let t = &self.turn;
        let half = t.x.abs() * size.x + t.y.abs() * size.y + t.z.abs() * size.z;
        (self.at - half, self.at + half)
    }
}

/// A rod with flat ends of two sizes.
fn rod(p: V3, a: V3, b: V3, ra: f32, rb: f32) -> f32 {
    let (ba, pa) = (b - a, p - a);
    let wider = rb - ra;
    let long = ba.dot(ba).max(1e-12);
    let along = pa.dot(ba) / long;
    let x = (pa.dot(pa) - along * along * long).max(0.0).sqrt();
    let end_x = (x - if along < 0.5 { ra } else { rb }).max(0.0);
    let end_y = (along - 0.5).abs() - 0.5;
    let f = ((wider * (x - ra) + along * long) / (wider * wider + long)).clamp(0.0, 1.0);
    let (side_x, side_y) = (x - ra - f * wider, along - f);
    let sign = if side_x < 0.0 && end_y < 0.0 { -1.0 } else { 1.0 };
    let near = (end_x * end_x + end_y * end_y * long).min(side_x * side_x + side_y * side_y * long);
    sign * near.sqrt()
}

/// How far it is to a triangle.
fn web(p: V3, a: V3, b: V3, c: V3) -> f32 {
    let normal = (b - a).cross(c - a);
    let sides = [(a, b), (b, c), (c, a)];
    if sides.iter().all(|(a, b)| (*b - *a).cross(normal).dot(p - *a) <= 0.0) {
        return (p - a).dot(normal).abs() / normal.length().max(1e-9);
    }
    let to_side = |(a, b): (V3, V3)| {
        let (ab, ap) = (b - a, p - a);
        (ap - ab * (ap.dot(ab) / ab.dot(ab).max(1e-12)).clamp(0.0, 1.0)).length()
    };
    sides.map(to_side).into_iter().fold(f32::MAX, f32::min)
}

/// A rod with round ends of two sizes.
fn limb(p: V3, a: V3, b: V3, r1: f32, r2: f32) -> f32 {
    let ba = b - a;
    let l2 = ba.dot(ba);
    let rr = r1 - r2;
    let a2 = l2 - rr * rr;
    // One end swallows the other.
    if a2 <= 1e-9 {
        return ((p - a).length() - r1).min((p - b).length() - r2);
    }
    let il2 = 1.0 / l2;
    let pa = p - a;
    let y = pa.dot(ba);
    let z = y - l2;
    let side = pa * l2 - ba * y;
    let x2 = side.dot(side);
    let y2 = y * y * l2;
    let z2 = z * z * l2;
    let k = rr.signum() * rr * rr * x2;
    if z.signum() * a2 * z2 > k {
        (x2 + z2).sqrt() * il2 - r2
    } else if y.signum() * a2 * y2 < k {
        (x2 + y2).sqrt() * il2 - r1
    } else {
        ((x2 * a2 * il2).sqrt() + y * rr) * il2 - r1
    }
}

/// Some shapes of a scene that share one surface.
pub struct Field<'a> {
    pub shapes: Vec<&'a Shape>,
}

/// The nearer of two distances, melted together. The second number is the share of `b`.
fn melt(a: f32, b: f32, k: f32) -> (f32, f32) {
    if k <= 0.0 {
        return if b < a { (b, 1.0) } else { (a, 0.0) };
    }
    let h = (0.5 + 0.5 * (a - b) / k).clamp(0.0, 1.0);
    (a + (b - a) * h - k * h * (1.0 - h), h)
}

impl Field<'_> {
    pub fn distance(&self, p: V3) -> f32 {
        distance(&self.shapes, p)
    }

    /// Only the shapes that matter within `radius` of a point.
    pub fn near(&self, p: V3, radius: f32) -> Vec<&Shape> {
        let here = self.distance(p);
        self.shapes
            .iter()
            .copied()
            .filter(|s| match s.used {
                Use::Paint => false,
                Use::Add => s.distance(p) <= here + 2.5 * radius + 2.0 * s.blend,
                Use::Cut => s.distance(p) <= radius * 1.5 + s.blend - here.min(0.0),
            })
            .collect()
    }

    pub fn normal(&self, p: V3, step: f32) -> V3 {
        let d = |x, y, z| self.distance(p + v3(x, y, z) * step);
        let (a, b, c, e) =
            (d(1., -1., -1.), d(-1., -1., 1.), d(-1., 1., -1.), d(1., 1., 1.));
        v3(a - b - c + e, -a - b + c + e, -a + b - c + e).unit()
    }

    pub fn look(&self, scene: &Scene, p: V3) -> Look {
        let of = |shape: &Shape| {
            let c = &scene.colors[shape.color];
            Look {
                color: c.light,
                second: c.second,
                speckles: c.speckles,
                feathers: c.feathers,
                gloss: c.gloss,
                glow: c.glow,
                surface: c.surface,
                fur: c.fur,
                plume: c.plume,
                panels: c.panels,
            }
        };
        let mut far = f32::MAX;
        let mut look = Look::default();
        for shape in &self.shapes {
            match shape.used {
                Use::Add if far == f32::MAX => {
                    far = shape.distance(p);
                    look = of(shape);
                },
                Use::Add => {
                    let (d, share) = melt(far, shape.distance(p), shape.blend);
                    far = d;
                    look = look.mix(of(shape), share);
                },
                Use::Cut if shape.color != usize::MAX => {
                    let share = smooth(0.004, -0.004, shape.distance(p) - 0.006);
                    look = look.mix(of(shape), share);
                },
                Use::Cut => {},
                Use::Paint => {
                    let soft = shape.blend.max(0.004);
                    look = look.mix(of(shape), smooth(soft, -soft, shape.distance(p)));
                },
            }
        }
        look
    }

    /// How much each part moves a point: at most three, adding up to 1.
    pub fn pulls(&self, p: V3) -> [(u8, f32); 3] {
        let mut best = [(0u8, f32::MAX); 3];
        let mut soft = 0.02f32;
        for shape in self.shapes.iter().filter(|s| s.used == Use::Add) {
            let d = shape.distance(p).max(0.0);
            soft = soft.max(shape.blend * 0.5);
            let part = shape.part as u8;
            if let Some(known) = best.iter_mut().find(|b| b.0 == part && b.1 < f32::MAX) {
                known.1 = known.1.min(d);
            } else if d < best[2].1 {
                best[2] = (part, d);
            }
            best.sort_by(|a, b| a.1.total_cmp(&b.1));
        }
        let least = best[0].1;
        let mut sum = 0.0;
        for b in &mut best {
            b.1 = if b.1 == f32::MAX { 0.0 } else { (-(b.1 - least) * 3.0 / soft).exp() };
            sum += b.1;
        }
        best.map(|(part, w)| (part, w / sum))
    }
}

pub fn distance(shapes: &[&Shape], p: V3) -> f32 {
    let mut far = f32::MAX;
    for shape in shapes {
        match shape.used {
            Use::Add if far == f32::MAX => far = shape.distance(p),
            Use::Add => far = melt(far, shape.distance(p), shape.blend).0,
            Use::Cut => far = -melt(-far, shape.distance(p), shape.blend).0,
            Use::Paint => {},
        }
    }
    far
}
