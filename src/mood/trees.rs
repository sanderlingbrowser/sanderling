//! Trees that grow by rules: a stem puts out boughs, those branches, those twigs, and the twigs
//! leaves. Another seed gives another tree, and no two have a bough in the same place.

use std::f32::consts::{PI, TAU};

use sanderling_film::{Luck, Mesh, V3, make, mix, smooth, v3};

/// How a kind of tree grows. Lengths are parts of its height.
#[derive(Clone, Copy, Debug)]
pub struct Habit {
    /// Where the lowest bough is.
    pub bare: f32,
    pub boughs: usize,
    /// How long the longest are, and their way out of the stem: 0 is up, 1 is flat.
    pub reach: f32,
    pub flat: f32,
    /// How much wood turns up to the light. Below 0 it hangs.
    pub up: f32,
    pub thick: f32,
    /// How crooked it is.
    pub bends: f32,
    /// Where the crown is widest, from 0 at its foot to 1 at its top.
    pub widest: f32,
    pub leaf: f32,
    /// Long and narrow, or nearly round.
    pub leaf_wide: f32,
    pub bark: V3,
}

pub const OAK: Habit = Habit {
    bare: 0.20,
    boughs: 17,
    reach: 0.60,
    flat: 0.95,
    up: 0.22,
    thick: 0.036,
    bends: 0.30,
    widest: 0.36,
    leaf: 0.0135,
    leaf_wide: 0.36,
    bark: v3(0.13, 0.10, 0.075),
};
pub const BIRCH: Habit = Habit {
    bare: 0.20,
    boughs: 28,
    reach: 0.32,
    flat: 0.62,
    up: -0.20,
    thick: 0.019,
    bends: 0.20,
    widest: 0.30,
    leaf: 0.0105,
    leaf_wide: 0.38,
    bark: v3(0.62, 0.59, 0.54),
};
pub const MAPLE: Habit = Habit {
    bare: 0.18,
    boughs: 22,
    reach: 0.48,
    flat: 0.80,
    up: 0.26,
    thick: 0.030,
    bends: 0.20,
    widest: 0.42,
    leaf: 0.0145,
    leaf_wide: 0.46,
    bark: v3(0.16, 0.13, 0.105),
};

pub fn way(luck: &mut Luck) -> V3 {
    let (up, turn) = (luck.between(-1.0, 1.0), luck.between(0.0, TAU));
    let flat = (1.0 - up * up).sqrt();
    v3(flat * turn.cos(), up, flat * turn.sin())
}

/// A leaf or a needle: a band that is lit partly as if it were a piece of a round whole, so that a
/// crown has a light and a dark side.
pub fn leaf(mesh: &mut Mesh, from: V3, along: V3, wide: f32, face: V3, round: V3, color: V3, steps: usize) {
    let first = mesh.at.len();
    let shape: Vec<_> = (0..=steps)
        .map(|step| {
            let part = step as f32 / steps as f32;
            let half = wide * if steps == 1 { 1.0 - part } else { (part * PI).sin().max(0.04) };
            (from + along * part + face * (-0.25 * along.length() * part * part), half, color)
        })
        .collect();
    make::band(mesh, &shape, face);
    for normal in &mut mesh.normal[first..] {
        let side = if normal.dot(round) < 0.0 { -1.0 } else { 1.0 };
        *normal = (*normal * (0.8 * side) + round * 0.7).unit();
    }
}

struct Growing<'a> {
    habit: &'a Habit,
    luck: Luck,
    wood: Mesh,
    leaves: Mesh,
    /// How many of them a twig has, and in how many steps each is bent.
    leafy: usize,
    steps: usize,
    /// Where the crown is, for its light.
    middle: V3,
}

/// A piece of wood: where it starts, where to, how long and thick it is, and what it grew on.
#[derive(Clone, Copy)]
struct Shoot {
    from: V3,
    way: V3,
    long: f32,
    thick: f32,
    level: usize,
}

/// A tree with leaves, 1 high. Surface 0 is its bark and 1 its leaves.
pub fn grow(habit: &Habit, seed: u64, leafy: usize) -> Mesh {
    let mut growing = Growing {
        habit,
        luck: Luck::new(seed),
        wood: Mesh::default(),
        leaves: Mesh::default(),
        leafy,
        steps: if leafy > 15 { 3 } else { 2 },
        middle: V3::UP * (0.5 + habit.bare * 0.5),
    };
    growing.stem();
    let Growing { mut wood, leaves, .. } = growing;
    let first = wood.triangles.len();
    wood.join(&leaves);
    wood.paint(0, 0);
    wood.paint(first, 1);
    wood
}

impl Growing<'_> {
    /// The points of a shoot, which wanders and bends toward the light.
    fn points(&mut self, shoot: &Shoot, steps: usize) -> Vec<(V3, f32)> {
        let habit = self.habit;
        let (mut at, mut heading) = (shoot.from, shoot.way);
        let mut points = vec![(at, shoot.thick)];
        for step in 1..=steps {
            let part = step as f32 / steps as f32;
            let up = if shoot.level == 0 { 0.5 } else { habit.up * if shoot.level > 1 { 0.7 } else { 1.0 } };
            heading = (heading + way(&mut self.luck) * (habit.bends * 1.3 / (steps as f32).sqrt()) + V3::UP * (up / steps as f32 * 1.6)).unit();
            at += heading * (shoot.long / steps as f32);
            points.push((at, shoot.thick * (1.0 - 0.86 * part)));
        }
        points
    }

    fn bark(&mut self, points: &[(V3, f32)], sides: u32) {
        let steps: Vec<_> = points.iter().map(|(at, thick)| (*at, *thick, self.habit.bark * self.luck.between(0.75, 1.2))).collect();
        make::tube(&mut self.wood, &steps, sides);
    }

    fn stem(&mut self) {
        let habit = *self.habit;
        let lean = (V3::UP + way(&mut self.luck) * 0.07).unit();
        let stem = Shoot { from: V3::UP * -0.02, way: lean, long: 0.86, thick: habit.thick, level: 0 };
        let mut points = self.points(&stem, 16);
        for (at, thick) in &mut points {
            // Roots make the foot wider.
            *thick += habit.thick * 0.9 * (-at.y.max(0.0) * 28.0).exp();
        }
        self.bark(&points, 18);
        let mut turn = self.luck.between(0.0, TAU);
        for bough in 0..habit.boughs {
            let part = (bough as f32 + self.luck.between(0.0, 0.9)) / habit.boughs as f32;
            let (from, thick) = along(&points, mix(habit.bare, 0.97, part) / 0.86 * 0.9);
            turn += 2.4 + self.luck.between(-0.5, 0.5);
            // Widest in the middle, and some boughs have had more light than others.
            let side = if part < habit.widest { part / habit.widest } else { (1.0 - part) / (1.0 - habit.widest) };
            let long = habit.reach * (0.30 + 0.70 * (side * PI / 2.0).sin()) * self.luck.between(0.66, 1.18);
            let flat = habit.flat * mix(1.15, 0.45, part) * self.luck.between(0.85, 1.15);
            let way = v3(turn.cos() * flat, 1.0 - 0.72 * flat, turn.sin() * flat).unit();
            let thick = thick * self.luck.between(0.40, 0.58);
            self.shoot(Shoot { from, way, long, thick, level: 1 });
        }
        let (from, thick) = along(&points, 1.0);
        let way = (V3::UP + way(&mut self.luck) * 0.3).unit();
        self.shoot(Shoot { from, way, long: habit.reach * 0.42, thick, level: 1 });
    }

    fn shoot(&mut self, shoot: Shoot) {
        let (steps, sides, children) = match shoot.level {
            1 => (8, 9, (shoot.long * 30.0) as usize + 4),
            2 => (5, 5, (shoot.long * 42.0) as usize + 3),
            _ => (3, 3, 0),
        };
        let points = self.points(&shoot, steps);
        self.bark(&points, sides);
        if shoot.level >= 3 {
            self.leaves(&points, self.leafy);
            return;
        }
        if shoot.level == 2 {
            self.leaves(&points[steps / 2..], self.leafy / 2);
        }
        let mut turn = self.luck.between(0.0, TAU);
        for child in 0..children {
            let part = mix(0.24, 1.0, (child as f32 + self.luck.one()) / children as f32);
            let (from, thick) = along(&points, part);
            let (later, _) = along(&points, (part + 0.1).min(1.0));
            let (sooner, _) = along(&points, part - 0.1);
            let ahead = (later - sooner).unit();
            turn += 2.4 + self.luck.between(-0.6, 0.6);
            let side = v3(0.31, 0.83, 0.46).beside(ahead).unit();
            let side = side * turn.cos() + ahead.cross(side) * turn.sin();
            let way = (ahead * mix(0.62, 1.1, part) + side * 0.85).unit();
            let long = shoot.long * mix(0.56, 0.30, part) * self.luck.between(0.7, 1.25);
            self.shoot(Shoot { from, way, long: long.max(0.022), thick: (thick * 0.55).max(0.0006), level: shoot.level + 1 });
        }
    }

    fn leaves(&mut self, points: &[(V3, f32)], count: usize) {
        let habit = *self.habit;
        for _ in 0..count {
            let part = self.luck.one();
            let (from, _) = along(points, part);
            let out = (from - self.middle).unit();
            let (ahead, _) = along(points, 1.0);
            let ahead = (ahead - points[0].0).unit();
            let long = habit.leaf * self.luck.between(0.7, 1.25);
            let to = (way(&mut self.luck) + ahead * 0.7 + out * 0.25 - V3::UP * 0.35).unit();
            let from = from + way(&mut self.luck) * (habit.leaf * 0.9);
            let face = (V3::UP * 0.7 + out * 0.5 + way(&mut self.luck) * 0.75).beside(to).unit();
            let own = self.luck.between(0.74, 1.22);
            let color = v3(own * self.luck.between(0.88, 1.14), own, own * self.luck.between(0.8, 1.05));
            leaf(&mut self.leaves, from, to * long, long * habit.leaf_wide, face, out, color, self.steps);
        }
    }
}

/// A point of a shoot and how thick it is there.
fn along(points: &[(V3, f32)], part: f32) -> (V3, f32) {
    let place = part.clamp(0.0, 1.0) * (points.len() - 1) as f32;
    let index = (place as usize).min(points.len().saturating_sub(2));
    let (from, to) = (points[index], points[(index + 1).min(points.len() - 1)]);
    let part = place - index as f32;
    (from.0.mix(to.0, part), mix(from.1, to.1, part))
}

/// A spruce, 1 high: boughs that hang and lift their tips, full of twigs with needles. Wind and
/// shade have left some shorter, and a few are gone.
pub fn spruce(seed: u64, dense: f32) -> Mesh {
    let mut luck = Luck::new(seed);
    let mut mesh = Mesh::default();
    let bark = v3(0.11, 0.075, 0.055);
    let bend = v3(luck.about(), 0.0, luck.about()) * 0.012;
    let slim = luck.between(0.78, 1.12);
    let stem = |high: f32| v3(bend.x * (high * 5.0).sin(), high, bend.z * (high * 4.0 + 1.0).sin());
    let steps: Vec<_> = (0..=14)
        .map(|step| {
            let part = step as f32 / 14.0;
            (stem(part * 0.985 - 0.02), 0.017 * (1.0 - part) + 0.0012 + 0.012 * (-part * 20.0).exp(), bark * luck.between(0.8, 1.2))
        })
        .collect();
    make::tube(&mut mesh, &steps, 11);
    let mut boughs = Vec::new();
    let (shade, lowest) = (luck.between(0.0, TAU), luck.between(0.05, 0.13));
    let mut high = lowest;
    let mut turn = luck.between(0.0, TAU);
    while high < 0.985 {
        let part = high;
        // Not in rows: each has its own height.
        high += mix(0.0052, 0.0046, part) * luck.between(0.3, 1.7);
        turn += 2.4 + luck.between(-0.5, 0.5);
        let light = 1.0 - 0.22 * (0.5 + 0.5 * (turn - shade).cos()) * (1.0 - part);
        let long = slim * (0.225 * (1.0 - part).powf(0.86) + 0.010) * luck.between(0.62, 1.16) * light;
        if luck.one() > 0.94 {
            continue;
        }
        boughs.push((part, turn, long * smooth(lowest - 0.03, lowest + 0.06, part).max(0.45)));
    }
    let wood = mesh.triangles.len();
    let mut bare = Mesh::default();
    for (part, turn, long) in boughs {
        let out = v3(turn.cos(), 0.0, turn.sin());
        let side = v3(-turn.sin(), 0.0, turn.cos());
        let hang = mix(0.66, -0.45, part.powf(1.15)) * luck.between(0.7, 1.3);
        let curve = luck.between(-0.12, 0.12);
        let at = |at: f32| {
            let drop = -hang * at + 0.46 * hang.max(0.0) * at * at * at;
            stem(part) + V3::UP * (long * drop) + out * (long * at) + side * (long * curve * at * at)
        };
        let steps: Vec<_> = (0..=4).map(|step| step as f32 / 4.0).map(|part| (at(part), 0.0035 * (1.0 - part) * (0.3 + long * 4.0) + 0.0004, bark)).collect();
        make::tube(&mut bare, &steps, 4);
        let own = luck.between(0.70, 1.20);
        let twigs = (4.0 + 62.0 * long) as usize;
        for twig in 0..=twigs {
            let place = mix(0.16, 1.0, (twig as f32 + luck.between(0.0, 0.5)) / twigs as f32).min(1.0);
            let hand = if twig % 2 == 0 { 1.0 } else { -1.0 };
            let reach = if twig == twigs { long * 0.10 } else { long * 0.36 * (1.08 - place).powf(0.7) * (0.35 + place).min(1.0) * luck.between(0.7, 1.25) };
            let to = if twig == twigs { out } else { (out * 0.85 + side * hand * 0.8).unit() } - V3::UP * (0.22 + 0.25 * hang.max(0.0));
            let from = at(place);
            let needles = ((12.0 + reach * 900.0) * dense) as usize;
            for _ in 0..needles {
                let along = luck.one();
                let base = from + to * (reach * along) - V3::UP * (reach * along * along * 0.15);
                let way = (to * 0.75 + way(&mut luck) * 0.75 + V3::UP * 0.12).unit();
                let length = luck.between(0.0085, 0.0145);
                let round = (out * 0.65 + V3::UP * 0.6 + side * (hand * 0.25)).unit();
                let face = (V3::UP + self::way(&mut luck) * 0.7).beside(way).unit();
                // The youngest needles at the tips are the lightest.
                let young = smooth(0.55, 1.0, place.max(along * 0.9)) * 0.7;
                let color = v3(1.0 + 0.9 * young, 1.0 + 0.75 * young, 1.0 + 0.2 * young) * (own * luck.between(0.72, 1.22));
                leaf(&mut mesh, base, way * length, length * 0.16, face, round, color, 1);
            }
        }
    }
    let needles = mesh.triangles.len();
    mesh.join(&bare);
    mesh.paint(0, 0);
    mesh.paint(wood, 1);
    mesh.surface[needles..].fill(0);
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_two_are_the_same() {
        for habit in [OAK, BIRCH, MAPLE] {
            let (one, other) = (grow(&habit, 1, 6), grow(&habit, 2, 6));
            assert!(one.triangles.len() > 20_000, "{}", one.triangles.len());
            assert_ne!(one.at[200], other.at[200]);
            let top = one.at.iter().fold(0.0, |top: f32, at| top.max(at.y));
            assert!((0.8..1.4).contains(&top), "{top}");
            assert!(one.at.iter().all(|at| at.is_finite()) && one.surface.len() == one.triangles.len());
        }
        assert!(spruce(1, 1.0).triangles.len() > 20_000);
    }
}
