//! The shape of the land.

use glam::{Vec2, Vec3};

/// Heights in metres on an even grid. East is +x, south is +z, and the north-west corner is 0, 0.
pub struct Land {
    pub across: usize,
    pub down: usize,
    /// The size of the whole piece in metres.
    pub size: Vec2,
    pub heights: Vec<f32>,
}

impl Land {
    /// `None` if the numbers do not fit together.
    pub fn new(across: usize, down: usize, size: Vec2, heights: Vec<f32>) -> Option<Self> {
        let fits = (2..=4096).contains(&across)
            && (2..=4096).contains(&down)
            && heights.len() == across * down
            && size.is_finite()
            && size.min_element() > 1.
            && heights.iter().all(|height| height.is_finite());
        fits.then_some(Self {
            across,
            down,
            size,
            heights,
        })
    }

    /// Metres between two points of the grid.
    pub fn step(&self) -> Vec2 {
        self.size / Vec2::new((self.across - 1) as f32, (self.down - 1) as f32)
    }

    fn at(&self, x: usize, z: usize) -> f32 {
        self.heights[z.min(self.down - 1) * self.across + x.min(self.across - 1)]
    }

    pub fn height(&self, place: Vec2) -> f32 {
        let last = Vec2::new((self.across - 1) as f32, (self.down - 1) as f32);
        let p = (place / self.step()).clamp(Vec2::ZERO, last);
        let (x, z) = (p.x as usize, p.y as usize);
        let part = p.fract();
        // Two triangles lie between four points, as they are drawn. Anything smoother would leave
        // feet in the air or in the ground.
        let (east, south) = (self.at(x + 1, z), self.at(x, z + 1));
        if part.x + part.y < 1. {
            let here = self.at(x, z);
            here + (east - here) * part.x + (south - here) * part.y
        } else {
            let other = self.at(x + 1, z + 1);
            other + (south - other) * (1. - part.x) + (east - other) * (1. - part.y)
        }
    }

    /// For each point: the slope to the east and to the south, how much sun gets there, and
    /// whether it is land. `relief` is by how much heights are stretched.
    pub fn light(&self, sun: Vec3, relief: f32) -> Vec<u8> {
        let step = self.step();
        let mut lit = vec![255u8; self.across * self.down * 4];
        // Walk from each point towards the sun, and see by how much the land stays below.
        let along = Vec2::new(sun.x, sun.z);
        let stride = step.min_element() * 1.5;
        let way = along.normalize_or_zero();
        let rise = sun.y / along.length().max(1e-3);
        let highest = self.heights.iter().copied().fold(0., f32::max) * relief;
        for z in 0..self.down {
            for x in 0..self.across {
                let here = self.at(x, z);
                let slope = Vec2::new(
                    self.at(x + 1, z) - self.at(x.saturating_sub(1), z),
                    self.at(x, z + 1) - self.at(x, z.saturating_sub(1)),
                ) * relief
                    / (2. * step);
                let normal = Vec3::new(-slope.x, 1., -slope.y).normalize();
                let start = Vec2::new(x as f32, z as f32) * step;
                let mut open = 1f32;
                let mut far = stride;
                while open > 0. {
                    let ray = here * relief + far * rise;
                    let place = start + way * far;
                    if ray > highest
                        || place.cmplt(Vec2::ZERO).any()
                        || place.cmpgt(self.size).any()
                    {
                        break;
                    }
                    let gap = ray - self.height(place) * relief;
                    open = open.min(0.5 + gap / (far * 0.05 + 2.));
                    far += stride * (1. + far / 800.);
                }
                let byte = |value: f32| (value.clamp(0., 1.) * 255.).round() as u8;
                let out = &mut lit[(z * self.across + x) * 4..][..4];
                out[0] = byte(normal.x * 0.5 + 0.5);
                out[1] = byte(normal.z * 0.5 + 0.5);
                out[2] = byte(open);
                out[3] = byte((here - 0.3) / 1.5);
            }
        }
        lit
    }

    /// Where a ray meets the land.
    pub fn hit(&self, from: Vec3, way: Vec3, relief: f32) -> Option<Vec2> {
        let mut far = 0.;
        for _ in 0..4000 {
            let at = from + way * far;
            let above = at.y - self.height(Vec2::new(at.x, at.z)) * relief;
            if above < 0.1 {
                let place = Vec2::new(at.x, at.z);
                let inside = place.cmpge(Vec2::ZERO).all() && place.cmple(self.size).all();
                return inside.then_some(place);
            }
            if far > 200_000. {
                return None;
            }
            far += (above * 0.4).max(0.1);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slope() -> Land {
        let heights = (0..64 * 64).map(|n| (n % 64) as f32).collect();
        Land::new(64, 64, Vec2::splat(630.), heights).unwrap()
    }

    #[test]
    fn refuses_what_does_not_fit() {
        assert!(Land::new(2, 2, Vec2::splat(10.), vec![0.; 3]).is_none());
        assert!(Land::new(2, 2, Vec2::splat(10.), vec![f32::NAN; 4]).is_none());
        assert!(Land::new(2, 2, Vec2::new(0., 10.), vec![0.; 4]).is_none());
        assert!(Land::new(1, 4, Vec2::splat(10.), vec![0.; 4]).is_none());
    }

    #[test]
    fn heights_between_points() {
        let land = slope();
        assert!((land.height(Vec2::new(105., 300.)) - 10.5).abs() < 1e-3);
        // Beyond the edge it goes on level.
        assert_eq!(land.height(Vec2::new(9e9, -5.)), 63.);
        assert_eq!(
            land.height(Vec2::new(f32::NAN, 0.)),
            land.height(Vec2::ZERO)
        );
    }

    #[test]
    fn the_ground_is_as_it_is_drawn() {
        // One raised corner: the triangle on the other side of the diagonal stays level.
        let land = Land::new(2, 2, Vec2::splat(20.), vec![0., 0., 0., 8.]).unwrap();
        assert_eq!(land.height(Vec2::splat(9.)), 0.);
        assert_eq!(land.height(Vec2::splat(10.)), 0.);
        assert!((land.height(Vec2::splat(15.)) - 4.).abs() < 1e-4);
    }

    #[test]
    fn finds_the_ground_under_a_ray() {
        let land = slope();
        let place = land
            .hit(Vec3::new(300., 500., 300.), Vec3::NEG_Y, 1.)
            .unwrap();
        assert!(place.distance(Vec2::splat(300.)) < 0.1);
        assert!(land.hit(Vec3::new(300., 500., 300.), Vec3::Y, 1.).is_none());
    }
}
