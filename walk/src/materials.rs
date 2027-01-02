//! Pictures of what things are made of. Each repeats without a seam, so it covers any wall.

use glam::{Vec3, Vec4};

/// In the order of the pictures, with how many metres each shows across and down.
pub const NAMES: [(&str, [f32; 2]); COUNT] = [
    ("street", [3., 3.2]),
    ("boards", [2.24, 2.24]),
    ("party", [3., 2.64]),
    ("brick", [2.58, 2.4]),
    ("roof", [2.1, 1.82]),
    ("walk", [3., 2.8]),
    ("stone", [2.4, 2.]),
    ("earth", [3.4, 3.4]),
    ("grass", [3.4, 3.4]),
    ("shop", [7.4, 3.7]),
];
pub const COUNT: usize = 10;

pub struct Materials {
    pub side: u32,
    /// All pictures one after the other, and again at half the size, down to a point.
    pub(crate) levels: Vec<Vec<u8>>,
    /// The mean colour in linear light, and the width in metres. No width: there is no picture.
    pub(crate) about: [Vec4; COUNT],
}

fn linear(value: u8) -> f32 {
    (value as f32 / 255.).powf(2.2)
}

impl Materials {
    pub fn none() -> Self {
        Self {
            side: 1,
            levels: vec![vec![255; COUNT * 4]],
            about: [Vec4::ONE.with_w(0.); COUNT],
        }
    }

    /// Takes the pictures as RGBA, one below the other in the order of `NAMES`, all of them
    /// squares with a side that is a power of two.
    pub fn new(pixels: Vec<u8>, side: u32) -> Option<Self> {
        let each = (side * side * 4) as usize;
        if !side.is_power_of_two() || side > 2048 || pixels.len() != each * COUNT {
            return None;
        }
        let mut about = [Vec4::ZERO; COUNT];
        for (n, about) in about.iter_mut().enumerate() {
            let (mut sum, mut count) = (Vec3::ZERO, 0.);
            for p in pixels[n * each..(n + 1) * each]
                .as_chunks::<4>()
                .0
                .iter()
                .step_by(13)
            {
                sum += Vec3::new(linear(p[0]), linear(p[1]), linear(p[2]));
                count += 1.;
            }
            *about = (sum / count).max(Vec3::splat(0.004)).extend(NAMES[n].1[0]);
        }
        let mut levels = vec![pixels];
        let mut side_now = side as usize;
        while side_now > 1 {
            let last = &levels[levels.len() - 1];
            let half = side_now / 2;
            let mut next = Vec::with_capacity(half * half * 4 * COUNT);
            for layer in 0..COUNT {
                let from = &last[layer * side_now * side_now * 4..];
                for z in 0..half {
                    for x in 0..half {
                        let at = (z * 2 * side_now + x * 2) * 4;
                        for c in 0..4 {
                            let sum = [at, at + 4, at + side_now * 4, at + side_now * 4 + 4]
                                .iter()
                                .map(|n| from[n + c] as u32)
                                .sum::<u32>();
                            next.push((sum / 4) as u8);
                        }
                    }
                }
            }
            levels.push(next);
            side_now = half;
        }
        Some(Self {
            side,
            levels,
            about,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smaller_and_smaller() {
        let mut pixels = vec![255u8; 8 * 8 * 4 * COUNT];
        pixels[8 * 8 * 4..8 * 8 * 8].fill(0);
        let all = Materials::new(pixels, 8).unwrap();
        let sizes: Vec<usize> = all
            .levels
            .iter()
            .map(|level| level.len() / 4 / COUNT)
            .collect();
        assert_eq!(sizes, [64, 16, 4, 1]);
        assert!(all.about[0].x > 0.99 && all.about[1].x < 0.01);
        assert!(Materials::new(vec![0; 9], 8).is_none() && Materials::new(Vec::new(), 7).is_none());
    }
}
