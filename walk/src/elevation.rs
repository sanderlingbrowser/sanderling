//! Puts squares of open elevation data together for a piece of the Earth.
//!
//! The squares are those of a web map. Red, green and blue are metres above -32,768: 256, 1 and
//! 1/256 each.

use crate::find::{Bounds, Tile};

/// Of a square, in points.
pub const SIDE: usize = 256;
/// So fine is enough: data for most of the world has a point every 30 metres.
const FINEST: u32 = 13;
/// On each side.
const MOST_TILES: u32 = 8;
const GRID: usize = 1024;

pub struct Elevation {
    bounds: Bounds,
    zoom: u32,
    first: (u32, u32),
    count: (u32, u32),
    metres: Vec<f32>,
}

/// Where a place is among the squares of a zoom.
fn square(zoom: u32, longitude: f64, latitude: f64) -> (f64, f64) {
    use std::f64::consts::PI;
    let side = (1u64 << zoom) as f64;
    let north = (PI / 4. + latitude.to_radians() / 2.).tan().ln();
    (
        (longitude / 360. + 0.5) * side,
        (0.5 - north / (2. * PI)) * side,
    )
}

impl Elevation {
    pub fn new(bounds: Bounds) -> Self {
        let mut zoom = FINEST;
        loop {
            let (left, top) = square(zoom, bounds.west, bounds.north);
            let (right, bottom) = square(zoom, bounds.east, bounds.south);
            let most = (1u32 << zoom) - 1;
            let first = ((left as u32).min(most), (top as u32).min(most));
            let count = (
                (right as u32).clamp(first.0, most) - first.0 + 1,
                (bottom as u32).clamp(first.1, most) - first.1 + 1,
            );
            if zoom == 0 || count.0 <= MOST_TILES && count.1 <= MOST_TILES {
                let all = (count.0 * count.1) as usize * SIDE * SIDE;
                return Self {
                    bounds,
                    zoom,
                    first,
                    count,
                    metres: vec![0.; all],
                };
            }
            zoom -= 1;
        }
    }

    /// What is needed.
    pub fn tiles(&self) -> Vec<Tile> {
        (0..self.count.1)
            .flat_map(|z| {
                (0..self.count.0).map(move |x| Tile {
                    zoom: self.zoom,
                    column: self.first.0 + x,
                    row: self.first.1 + z,
                })
            })
            .collect()
    }

    /// Takes one, as RGBA. What is never given is sea.
    pub fn add(&mut self, column: u32, row: u32, pixels: &[u8]) {
        let (Some(x), Some(z)) = (
            column.checked_sub(self.first.0),
            row.checked_sub(self.first.1),
        ) else {
            return;
        };
        if x >= self.count.0 || z >= self.count.1 || pixels.len() != SIDE * SIDE * 4 {
            return;
        }
        let wide = self.count.0 as usize * SIDE;
        for (n, p) in pixels.as_chunks::<4>().0.iter().enumerate() {
            let at = (z as usize * SIDE + n / SIDE) * wide + x as usize * SIDE + n % SIDE;
            self.metres[at] = p[0] as f32 * 256. + p[1] as f32 + p[2] as f32 / 256. - 32_768.;
        }
    }

    /// The heights over the whole piece, how many there are from west to east, and its size.
    pub fn grid(&self) -> (Vec<f32>, usize, (f32, f32)) {
        let (left, top) = square(self.zoom, self.bounds.west, self.bounds.north);
        let (right, bottom) = square(self.zoom, self.bounds.east, self.bounds.south);
        let across = GRID;
        let down =
            ((GRID as f64 * (bottom - top) / (right - left)).round() as usize).clamp(2, GRID * 2);
        let wide = self.count.0 as usize * SIDE;
        let tall = self.count.1 as usize * SIDE;
        let value = |x: isize, z: isize| {
            let x = x.clamp(0, wide as isize - 1) as usize;
            let z = z.clamp(0, tall as isize - 1) as usize;
            self.metres[z * wide + x]
        };
        // Each point with its neighbours, as whole metres make steps.
        let smooth = |x: isize, z: isize| {
            value(x, z) * 0.36
                + (value(x - 1, z) + value(x + 1, z) + value(x, z - 1) + value(x, z + 1)) * 0.12
                + (value(x - 1, z - 1)
                    + value(x + 1, z - 1)
                    + value(x - 1, z + 1)
                    + value(x + 1, z + 1))
                    * 0.04
        };
        let mut out = Vec::with_capacity(across * down);
        for row in 0..down {
            for column in 0..across {
                let x = left + (right - left) * column as f64 / (across - 1) as f64;
                let z = top + (bottom - top) * row as f64 / (down - 1) as f64;
                let x = (x - self.first.0 as f64) * SIDE as f64 - 0.5;
                let z = (z - self.first.1 as f64) * SIDE as f64 - 0.5;
                let (fx, fz) = ((x - x.floor()) as f32, (z - z.floor()) as f32);
                let (x, z) = (x.floor() as isize, z.floor() as isize);
                let upper = smooth(x, z) * (1. - fx) + smooth(x + 1, z) * fx;
                let lower = smooth(x, z + 1) * (1. - fx) + smooth(x + 1, z + 1) * fx;
                // Below the sea there is water.
                out.push((upper * (1. - fz) + lower * fz).max(0.));
            }
        }
        let middle = ((self.bounds.north + self.bounds.south) / 2.)
            .to_radians()
            .cos();
        let metres = 40_075_016.686 * middle / (1u64 << self.zoom) as f64;
        let size = (
            ((right - left) * metres) as f32,
            ((bottom - top) * metres) as f32,
        );
        (out, across, size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slope_stays_a_slope() {
        let bounds = Bounds {
            west: -122.5,
            south: 37.75,
            east: -122.25,
            north: 37.95,
        };
        let mut elevation = Elevation::new(bounds);
        let tiles = elevation.tiles();
        assert!((30..=64).contains(&tiles.len()), "{}", tiles.len());
        let first = tiles[0].column;
        for tile in tiles {
            let mut pixels = vec![128u8; SIDE * SIDE * 4];
            for (n, p) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let high = (tile.column - first) as usize * SIDE + n % SIDE;
                (p[0], p[1], p[2]) = (128 + (high / 256) as u8, (high % 256) as u8, 0);
            }
            elevation.add(tile.column, tile.row, &pixels);
        }
        let (grid, across, size) = elevation.grid();
        assert!((size.0 - 21_970.).abs() < 60., "{size:?}");
        let row = &grid[across * 100..across * 101];
        assert!(row.windows(2).all(|pair| pair[1] > pair[0]));
        // Not one of these squares.
        elevation.add(0, 0, &[0; SIDE * SIDE * 4]);
        elevation.add(first, 0, &[0; 3]);
    }
}
