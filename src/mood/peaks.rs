//! Mountains as rain and rivers carve them: the ground rises, water runs down the steepest way and
//! cuts deeper the more of it comes together, and slopes that are too steep slide. What remains has
//! ridges, side ridges and gullies that fit together, which no noise has.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// A grid of heights in metres.
pub struct Peaks {
    left: f32,
    near: f32,
    cell: f32,
    wide: usize,
    deep: usize,
    high: Vec<f32>,
}

const SIDES: [(isize, isize, f32); 8] = [
    (-1, 0, 1.0),
    (1, 0, 1.0),
    (0, -1, 1.0),
    (0, 1, 1.0),
    (-1, -1, std::f32::consts::SQRT_2),
    (1, -1, std::f32::consts::SQRT_2),
    (-1, 1, std::f32::consts::SQRT_2),
    (1, 1, std::f32::consts::SQRT_2),
];
/// How strongly water cuts with its amount.
const CUTS: f32 = 0.42;

impl Peaks {
    /// Mountains up to `most` metres high. `rises` says for a place from 0 to 1 how fast the ground
    /// rises there, and `hard` how hard the rock is.
    pub fn carve(
        (left, near): (f32, f32),
        (wide, deep): (f32, f32),
        most: f32,
        rises: impl Fn(f32, f32) -> f32,
        hard: impl Fn(f32, f32) -> f32,
    ) -> Self {
        // Large valleys first, on a coarse grid, then the gullies between them.
        let mut peaks = Self::new((left, near), (wide, deep), 8.0);
        peaks.wear(70, &rises, &hard);
        for rounds in [22, 9] {
            peaks = peaks.finer();
            peaks.wear(rounds, &rises, &hard);
        }
        let top = peaks.high.iter().fold(0.1, |top: f32, high| top.max(*high));
        peaks.high.iter_mut().for_each(|high| *high *= most / top);
        peaks
    }

    fn new((left, near): (f32, f32), (wide, deep): (f32, f32), cell: f32) -> Self {
        let (wide, deep) = ((wide / cell) as usize + 1, (deep / cell) as usize + 1);
        Self { left, near, cell, wide, deep, high: vec![0.0; wide * deep] }
    }

    fn finer(&self) -> Self {
        let cell = self.cell / 2.0;
        let (wide, deep) = (self.wide * 2 - 1, self.deep * 2 - 1);
        let high = (0..wide * deep)
            .map(|at| self.at(self.left + (at % wide) as f32 * cell, self.near + (at / wide) as f32 * cell))
            .collect();
        Self { cell, wide, deep, high, ..*self }
    }

    fn wear(&mut self, rounds: usize, rises: &impl Fn(f32, f32) -> f32, hard: &impl Fn(f32, f32) -> f32) {
        let count = self.high.len();
        let place = |at: usize| (self.left + (at % self.wide) as f32 * self.cell, self.near + (at / self.wide) as f32 * self.cell);
        let rises: Vec<f32> = (0..count).map(|at| place(at)).map(|(x, z)| rises(x, z)).collect();
        let hard: Vec<f32> = (0..count).map(|at| place(at)).map(|(x, z)| hard(x, z)).collect();
        let (mut order, mut to) = (Vec::with_capacity(count), vec![(0, 1.0); count]);
        let mut water = vec![0.0; count];
        for _ in 0..rounds {
            self.find_ways(&mut order, &mut to);
            water.fill(self.cell * self.cell);
            for &at in order.iter().rev() {
                let (next, _) = to[at];
                if next != at {
                    water[next] += water[at];
                }
            }
            for &at in &order {
                let (next, far) = to[at];
                if next == at {
                    continue;
                }
                let far = far * self.cell;
                let cut = 0.10 / hard[at] * f32::powf(water[at], CUTS) / far;
                let high = (self.high[at] + 9.0 * rises[at] + cut * self.high[next]) / (1.0 + cut);
                // Steeper than this, it slides down.
                self.high[at] = high.min(self.high[next] + far * 1.25 * hard[at]);
            }
        }
    }

    /// Where the water of each place goes, and an order in which every place comes after the one
    /// that its water goes to. Water leaves over the edges.
    fn find_ways(&self, order: &mut Vec<usize>, to: &mut [(usize, f32)]) {
        // The number of the height keeps the order of heights, as none is below 0.
        let key = |at: usize| self.high[at].max(0.0).to_bits();
        let mut is_seen = vec![false; self.high.len()];
        let mut is_done = is_seen.clone();
        let mut edge = BinaryHeap::new();
        order.clear();
        for at in 0..self.high.len() {
            let (x, z) = (at % self.wide, at / self.wide);
            if x == 0 || z == 0 || x + 1 == self.wide || z + 1 == self.deep {
                edge.push(Reverse((key(at), at)));
                is_seen[at] = true;
                to[at] = (at, 1.0);
            }
        }
        while let Some(Reverse((level, at))) = edge.pop() {
            order.push(at);
            is_done[at] = true;
            if to[at].0 != at {
                // Down the steepest way, if there is one. Otherwise over the rim of its hollow.
                let mut steepest = 0.0;
                for (x, z, far) in SIDES {
                    let other = at.wrapping_add_signed(x + z * self.wide as isize);
                    let down = (self.high[at] - self.high[other]) / far;
                    // A hollow next to it that is still to come gets its water from there.
                    if down > steepest && is_done[other] {
                        (steepest, to[at]) = (down, (other, far));
                    }
                }
            }
            let (column, row) = ((at % self.wide) as isize, (at / self.wide) as isize);
            for (x, z, far) in SIDES {
                let (x, z) = (column + x, row + z);
                if x < 0 || z < 0 || x >= self.wide as isize || z >= self.deep as isize {
                    continue;
                }
                let other = (z * self.wide as isize + x) as usize;
                if !is_seen[other] {
                    is_seen[other] = true;
                    to[other] = (at, far);
                    edge.push(Reverse((key(other).max(level), other)));
                }
            }
        }
    }

    /// The height at a place, and 0 outside.
    pub fn at(&self, x: f32, z: f32) -> f32 {
        let (x, z) = ((x - self.left) / self.cell, (z - self.near) / self.cell);
        if x < 0.0 || z < 0.0 || x > (self.wide - 1) as f32 || z > (self.deep - 1) as f32 {
            return 0.0;
        }
        let (column, row) = ((x as usize).min(self.wide - 2), (z as usize).min(self.deep - 2));
        let (across, along) = (x - column as f32, z - row as f32);
        let high = |x: usize, z: usize| self.high[(row + z) * self.wide + column + x];
        let near = high(0, 0) + (high(1, 0) - high(0, 0)) * across;
        let far = high(0, 1) + (high(1, 1) - high(0, 1)) * across;
        near + (far - near) * along
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn water_finds_its_way_down() {
        let middle = |x: f32, z: f32| (1.0 - (x - 150.0).hypot(z - 150.0) / 150.0).max(0.0) + 0.02 * (x * 1.3 + z * 0.7).sin();
        let peaks = Peaks::carve((0.0, 0.0), (300.0, 300.0), 100.0, middle, |_, _| 1.0);
        assert!(peaks.high.iter().all(|high| high.is_finite() && *high <= 100.01));
        assert!(peaks.at(150.0, 150.0) > 40.0 && peaks.at(2.0, 150.0) < 20.0);
        let (mut order, mut to) = (Vec::new(), vec![(0, 1.0); peaks.high.len()]);
        peaks.find_ways(&mut order, &mut to);
        assert_eq!(order.len(), peaks.high.len());
        let mut when = vec![0; order.len()];
        order.iter().enumerate().for_each(|(turn, at)| when[*at] = turn);
        assert!(order.iter().all(|at| to[*at].0 == *at || when[to[*at].0] < when[*at]));
    }
}
