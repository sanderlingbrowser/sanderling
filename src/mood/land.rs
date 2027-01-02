//! The ground of a scene in metres, for the renderer that traces it: how high it is, what it is
//! made of, and what grows on it. Another seed gives another land.
//!
//! The eyes are above the origin and look along z; y is up.

use super::Stage;
use super::look::*;
use super::peaks::Peaks;

type Vec2 = [f32; 2];

/// Where the water of a lake or the sea stands.
pub const WATER: f32 = -2.5;
/// How far the ground goes.
pub const FARTHEST: f32 = 760.0;
/// Nothing smaller than a tree is worth it beyond this.
const GRASS_ENDS: f32 = 70.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Grass,
    Flower,
    Pine,
    /// A tree with leaves.
    Round,
    Rock,
}

/// Something that stands on the ground.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Thing {
    pub kind: Kind,
    pub at: [f32; 3],
    /// Around the y axis.
    pub turn: f32,
    /// How high it is.
    pub size: f32,
    /// From 0 to 1, for a colour and a shape of its own.
    pub own: f32,
}

/// Of a garden: how far away its fence is, and its beds: left, right, near and far, as they are seen.
pub const FENCE: f32 = 9.6;
pub const BEDS: [[f32; 4]; 4] = [[-3.7, -0.72, 2.2, 8.2], [0.72, 3.7, 1.5, 7.4], [-6.9, -4.6, 3.6, 8.2], [0.62, 1.9, 0.9, 1.35]];

pub struct Land {
    stage: Stage,
    seed: f32,
    peaks: f32,
    rough: f32,
    stepped: f32,
    snow: f32,
    meadow: f32,
    flowers: f32,
    trees: f32,
    leaves: f32,
    has_water: bool,
    sand: Rgb,
    hills: Rgb,
    /// Where the path and the large tree are, left or right.
    side: f32,
    carved: Option<Peaks>,
}

fn smooth(from: f32, to: f32, at: f32) -> f32 {
    let part = ((at - from) / (to - from)).clamp(0.0, 1.0);
    part * part * (3.0 - 2.0 * part)
}

fn mix(a: f32, b: f32, part: f32) -> f32 {
    a + (b - a) * part
}

fn mix3(a: Rgb, b: Rgb, part: f32) -> Rgb {
    std::array::from_fn(|i| mix(a[i], b[i], part))
}

/// From 0 to 1, and another one for each place.
fn chance(x: i32, z: i32, kind: u32) -> f32 {
    let mut mixed = (x as u32).wrapping_mul(0x9e37_79b1) ^ (z as u32).wrapping_mul(0x85eb_ca77) ^ kind.wrapping_mul(0xc2b2_ae3d);
    mixed = (mixed ^ (mixed >> 15)).wrapping_mul(0x2c1b_3c6d);
    mixed = (mixed ^ (mixed >> 12)).wrapping_mul(0x297a_2d39);
    ((mixed ^ (mixed >> 15)) >> 8) as f32 / (1 << 24) as f32
}

fn noise([x, z]: Vec2) -> f32 {
    let (left, near) = (x.floor(), z.floor());
    let ease = |part: f32| part * part * part * (part * (part * 6.0 - 15.0) + 10.0);
    let (across, along) = (ease(x - left), ease(z - near));
    let (left, near) = (left as i32, near as i32);
    let at = |x, z| chance(left + x, near + z, 0);
    mix(mix(at(0, 0), at(1, 0), across), mix(at(0, 1), at(1, 1), across), along)
}

fn turned([x, z]: Vec2) -> Vec2 {
    [0.8 * x - 0.6 * z, 0.6 * x + 0.8 * z]
}

impl Land {
    pub fn new(look: &Look, seed: u32, stage: Stage) -> Self {
        let number = |at: usize| look.0[at];
        let mut land = Self {
            stage,
            // Small enough for the numbers after the point to stay exact.
            seed: (seed % 1021) as f32 * 7.3,
            peaks: number(PEAKS),
            rough: number(ROUGH),
            stepped: number(STEPPED),
            snow: number(SNOW),
            meadow: number(MEADOW),
            flowers: number(FLOWERS),
            trees: number(TREES),
            leaves: number(LEAVES),
            has_water: number(DRY) < 0.5,
            sand: look.rgb(SAND),
            hills: look.rgb(HILLS),
            side: if seed % 2 == 0 { 1.0 } else { -1.0 },
            carved: None,
        };
        if land.peaks > 0.05 && land.stepped < 0.3 {
            let rises = |x: f32, z: f32| {
                // Two or three summits, and lower ridges between them.
                let far = smooth(250.0, 470.0, z) * smooth(1000.0, 800.0, z) * smooth(820.0, 600.0, x.abs());
                let summits = smooth(0.35, 0.80, land.noise([x, z], 0.0052, 50.0));
                far * (0.22 + 0.78 * summits) * (0.55 + 0.9 * land.noise([x, z], 0.06, 51.0)) + 0.004
            };
            let hard = |x: f32, z: f32| mix(0.62, 1.55, land.noise([x, z], 0.013, 52.0)) * mix(0.85, 1.15, land.noise([x, z], 0.11, 53.0));
            let peaks = Peaks::carve((-820.0, 236.0), (1640.0, 770.0), 360.0 * land.peaks, rises, hard);
            land.carved = Some(peaks);
        }
        land
    }

    fn noise(&self, [x, z]: Vec2, scale: f32, kind: f32) -> f32 {
        noise([x * scale + self.seed + kind, z * scale + kind * 1.7])
    }

    /// 1 where somebody has made room, in the garden or around the tent, and the ground is level. 0
    /// away from it.
    fn garden(&self, x: f32, z: f32) -> f32 {
        match self.stage {
            Stage::Garden => (1.0 - smooth(FENCE + 1.0, FENCE + 14.0, z)) * (1.0 - smooth(9.0, 20.0, x.abs())),
            Stage::With(object) if !object.floats => {
                let far = (x + object.place[0]).hypot(z - object.place[1]);
                1.0 - smooth(object.level * 0.8, object.level * 0.8 + 4.0, far)
            }
            _ => 0.0,
        }
    }

    /// 1 where there is earth to plant in.
    fn bed(&self, x: f32, z: f32) -> f32 {
        if self.stage != Stage::Garden {
            return 0.0;
        }
        let inside = |[left, right, near, far]: [f32; 4]| (-x - left).min(right + x).min(z - near).min(far - z);
        smooth(-0.02, 0.05, BEDS.into_iter().map(inside).fold(f32::MIN, f32::max))
    }

    /// Where the path goes.
    fn path(&self, z: f32) -> f32 {
        if self.stage == Stage::Garden {
            return -self.side * 3.0 * smooth(FENCE + 1.0, FENCE + 22.0, z) * (1.0 + (z * 0.06).sin());
        }
        if let Stage::With(_) = self.stage {
            // On the other side of what stands there.
            return 2.1 + 2.4 * (z * 0.07).sin();
        }
        self.side * (3.2 * (z * 0.075 + 0.6).sin() - 1.0)
    }

    /// 0 on the path and 1 away from it. Only meadows have one.
    fn off_path(&self, at: Vec2) -> f32 {
        if self.meadow < 0.5 || self.snow > 0.5 {
            return 1.0;
        }
        smooth(0.45, 1.0, (at[0] - self.path(at[1])).abs() + 0.35 * (self.noise(at, 3.0, 5.0) - 0.5))
    }

    pub fn height(&self, x: f32, z: f32) -> f32 {
        let at = [x, z];
        let side = smooth(3.0, 46.0, (x - self.path(z)).abs());
        let calm = mix(1.0, 0.45, self.stepped);
        let mut high = 0.75 * (self.noise(at, 0.11, 3.0) - 0.5)
            + calm * side * (15.0 * side * self.noise(at, 0.021, 9.0) + 6.0 * (self.noise(at, 0.045, 2.0) - 0.25));
        if self.has_water {
            high -= 2.3 * smooth(7.0, 36.0, z) * smooth(260.0, 130.0, z);
            high -= 2.6 * smooth(27.0, 46.0, z) * smooth(165.0, 120.0, z) * (1.0 - 0.9 * smooth(26.0, 70.0, x.abs()));
        }
        high += smooth(95.0, 230.0, z) * (34.0 * self.noise(at, 0.0095, 1.3) + 9.0 * self.noise(at, 0.031, 4.0)) * mix(0.35, 1.0, self.peaks.min(0.5) * 2.0);
        let garden = self.garden(x, z);
        if garden > 0.0 {
            let bed = self.bed(x, z);
            let earth = bed * (0.07 + 0.05 * self.noise(at, 9.0, 80.0) + 0.025 * self.noise(at, 31.0, 81.0));
            high = mix(high, 0.03 * self.noise(at, 1.4, 82.0) + earth, garden);
            if let Stage::With(object) = self.stage
                && self.snow > 0.5
            {
                // Snow has gathered around it.
                let far = (x + object.place[0]).hypot(z - object.place[1]) + 0.1 * self.noise(at, 4.0, 85.0);
                high += 0.07 * smooth(0.75, 0.1, far);
            }
        }
        if let Stage::With(object) = self.stage
            && object.floats
        {
            // The lake comes close, for what lies on it, and nothing stands before it.
            high = mix(high, WATER + 0.55, smooth(70.0, 35.0, x.abs()) * smooth(60.0, 30.0, z));
            let lake = smooth(3.6, 6.6, z + 1.2 * self.noise(at, 0.3, 84.0)) * smooth(150.0, 100.0, z) * smooth(70.0, 35.0, x.abs());
            high = mix(high, WATER - 1.3, lake);
        }
        if let Some(peaks) = &self.carved {
            let top = peaks.at(x, z);
            if top > 0.0 {
                // Rock breaks along cracks, the more the steeper it is.
                let steep = smooth(0.35, 1.1, (peaks.at(x + 3.0, z) - peaks.at(x - 3.0, z)).hypot(peaks.at(x, z + 3.0) - peaks.at(x, z - 3.0)) / 6.0);
                let crack = |scale: f32, kind: f32| 1.0 - (2.0 * self.noise([x + 0.3 * top, z], scale, kind) - 1.0).abs();
                let cracks = 5.0 * crack(0.085, 60.0) + 2.6 * crack(0.21, 61.0) + 1.3 * crack(0.47, 62.0);
                high += top + steep * smooth(4.0, 30.0, top) * (cracks - 4.5);
            }
            return high;
        }
        let far = smooth(250.0, 540.0, z);
        if far > 0.0 && self.peaks > 0.0 {
            let top = self.mountain(at);
            let mut top = mix(0.55 * noise([x * 0.0052 + self.seed + 4.4, z * 0.0052 + 4.4]), top, self.rough);
            if self.stepped > 0.0 {
                let steps = top * 5.0;
                let whole = steps.floor();
                top = mix(top, (whole + smooth(0.5, 0.9, steps - whole)) / 5.0, self.stepped);
            }
            high += far * (330.0 * self.peaks * top + 7.0 * self.noise(at, 0.05, 6.0));
        }
        high
    }

    /// Ridges with smaller ones on their sides, as water cuts them. From 0 to about 1.
    fn mountain(&self, [x, z]: Vec2) -> f32 {
        let mut place = [x * 0.0046 + self.seed + 4.4, z * 0.0046 + 4.4];
        // Bent, or the ridges would run straight.
        let bend = [noise(place.map(|part| part * 1.7 + 9.0)) - 0.5, noise(place.map(|part| part * 1.7 + 31.0)) - 0.5];
        place = [place[0] + 0.55 * bend[0], place[1] + 0.55 * bend[1]];
        let (mut sum, mut part, mut before) = (0.0, 0.62, 1.0);
        for _ in 0..8 {
            let ridge = 1.0 - (2.0 * noise(place) - 1.0).abs();
            let ridge = ridge.powf(1.5) * before;
            sum += ridge * part;
            before = (ridge * 1.6).min(1.0);
            part *= 0.47;
            place = turned(place).map(|part| part * 2.03 + 3.1);
        }
        sum
    }

    /// Steepness, from 0 on a wall to 1 on flat ground.
    fn flat(&self, x: f32, z: f32) -> f32 {
        let step = 0.4 + z.abs() * 0.004;
        let here = self.height(x, z);
        let (right, far) = ((self.height(x + step, z) - here) / step, (self.height(x, z + step) - here) / step);
        1.0 / (1.0 + right * right + far * far).sqrt()
    }

    /// How much light of each colour the ground gives back.
    pub fn color(&self, x: f32, z: f32) -> Rgb {
        let at = [x, z];
        let (high, flat) = (self.height(x, z), self.flat(x, z));
        let tone = self.noise(at, 0.22, 11.0) * 0.8 + 0.28 * self.noise(at, 2.3, 12.0);
        let linear = |color: Rgb| color.map(|part| part.powf(2.2));
        let bare = linear(self.sand).map(|part| part * (0.82 + 0.3 * self.noise(at, 5.0, 13.0)));
        let mut color = bare;
        if self.meadow > 0.0 {
            let green = mix3([0.075, 0.165, 0.026], [0.215, 0.265, 0.052], tone);
            // Little blue in it, or it turns purple under a red evening sky.
            let soil = [0.20, 0.145, 0.062].map(|part| part * (0.75 + 0.5 * self.noise(at, 19.0, 14.0)));
            color = mix3(bare, mix3(soil, green, self.off_path(at)), self.meadow);
            let earth = [0.085, 0.052, 0.032].map(|part| part * (0.6 + 0.8 * self.noise(at, 23.0, 83.0)));
            color = mix3(color, earth, self.bed(x, z));
        }
        if let Some(peaks) = &self.carved
            && peaks.at(x, z) > 2.0
        {
            return self.rock_color(at, high, flat, peaks.at(x, z), color);
        }
        let far = smooth(240.0, 400.0, z);
        if far > 0.0 {
            let rock = mix3(linear(self.hills), bare, 0.35 + 0.4 * self.noise([x, high], 0.09, 15.0));
            let rock = mix3(rock, bare, self.stepped * 0.6);
            let wood = [0.06, 0.12, 0.05].map(|part| part * (0.7 + 0.7 * self.noise(at, 0.25, 16.0)));
            let woods = smooth(0.62, 0.80, flat) * smooth(100.0, 55.0, high) * self.trees.max(self.meadow);
            color = mix3(color, mix3(rock, wood, woods), far);
        }
        if self.has_water {
            let wet = mix3(bare.map(|part| part * 0.45), [0.05, 0.07, 0.04], smooth(WATER, WATER - 1.2, high));
            color = mix3(mix3(wet, bare, smooth(WATER - 0.02, WATER + 0.12, high)), color, smooth(WATER + 0.05, WATER + 0.5, high));
        }
        // It stays where it is flat, and where it is high it stays longer.
        let line = mix(190.0, -60.0, self.snow.sqrt()) + 22.0 * (self.noise(at, 0.045, 17.0) - 0.5);
        let snow = smooth(line, line + 30.0, high) * smooth(0.42, 0.66, flat) * smooth(0.02, 0.12, self.snow);
        mix3(color, [0.86, 0.88, 0.93], snow)
    }

    /// Of the carved mountains: layers of rock, gravel below them, woods at their feet, and snow
    /// where it stays.
    fn rock_color(&self, at: Vec2, high: f32, flat: f32, top: f32, meadow: Rgb) -> Rgb {
        let linear = |color: Rgb| color.map(|part| part.powf(2.2));
        let base = mix3(linear(self.hills), [0.17, 0.165, 0.16], 0.72);
        // The layers lie at a slant, and are bent a little.
        let layer = high + 0.16 * at[0] + 14.0 * self.noise(at, 0.012, 70.0);
        let band = 0.55 * noise([layer * 0.16, self.seed]) + 0.45 * noise([layer * 0.6, self.seed + 9.0]);
        let rock = mix3(base.map(|part| part * 0.55), mix3(base, [0.42, 0.37, 0.31], 0.4), band);
        let rock = rock.map(|part| part * (0.75 + 0.5 * self.noise(at, 0.5, 71.0)));
        let gravel = mix3(base, [0.36, 0.34, 0.32], 0.5).map(|part| part * (0.85 + 0.3 * self.noise(at, 1.1, 72.0)));
        let mut color = mix3(rock, gravel, smooth(0.66, 0.80, flat));
        let wood = mix3([0.022, 0.050, 0.020], [0.06, 0.09, 0.03], self.noise(at, 0.3, 16.0));
        let edge = 62.0 + 46.0 * (self.noise(at, 0.02, 73.0) - 0.5) + 22.0 * (self.noise(at, 0.13, 74.0) - 0.5);
        let grows = self.trees.max(self.meadow) * (1.0 - self.snow);
        color = mix3(color, mix3(meadow, [0.13, 0.17, 0.05], 0.5), grows * smooth(edge + 42.0, edge + 10.0, high) * smooth(0.66, 0.82, flat));
        color = mix3(color, wood, self.trees * smooth(edge, edge - 14.0, high) * smooth(0.55, 0.7, flat));
        color = mix3(meadow, color, smooth(3.0, 14.0, top));
        let line = mix(210.0, -60.0, self.snow.sqrt()) + 60.0 * (self.noise(at, 0.02, 17.0) - 0.5) + 16.0 * (self.noise(at, 0.15, 18.0) - 0.5);
        // It slides off the walls, and stays in the gullies, on gentle slopes and in long streaks on the
        // ledges between two layers.
        let Some(peaks) = &self.carved else { return color };
        let [x, z] = at;
        let (left, right) = (peaks.at(x - 7.0, z), peaks.at(x + 7.0, z));
        let (near, far) = (peaks.at(x, z - 7.0), peaks.at(x, z + 7.0));
        let steep = (right - left).hypot(far - near) / 14.0;
        let hollow = smooth(-1.5, 2.5, (left + right + near + far) / 4.0 - top);
        let bent = layer + 9.0 * self.noise(at, 0.035, 20.0);
        let ledge = smooth(0.56, 0.70, noise([bent * 0.27, self.seed + 21.0])) * smooth(1.9, 1.1, steep) * smooth(0.38, 0.66, self.noise(at, 0.028, 21.0));
        let holds = smooth(1.25, 0.65, steep) * mix(0.45, 1.0, hollow) + 0.8 * hollow * smooth(1.8, 1.1, steep) + 0.6 * ledge;
        let holds = holds + 0.25 * (self.noise([x, z + high], 0.16, 19.0) - 0.5) + 0.25 * smooth(line, line + 150.0, high);
        let snow = smooth(line, line + 26.0, high) * smooth(0.50, 0.68, holds) * smooth(0.02, 0.12, self.snow);
        mix3(color, [0.84, 0.87, 0.93], snow)
    }

    /// Everything that stands on the ground, the grass and flowers only near the eyes.
    pub fn things(&self) -> Vec<Thing> {
        let mut things = Vec::new();
        self.plant_trees(&mut things);
        self.drop_rocks(&mut things);
        if self.meadow > 0.0 && self.snow < 0.5 {
            self.sow_grass(&mut things);
        }
        things
    }

    fn stands(&self, x: f32, z: f32) -> Option<[f32; 3]> {
        let high = self.height(x, z);
        (!self.has_water || high > WATER + 0.25).then_some([x, high, z])
    }

    fn plant_trees(&self, things: &mut Vec<Thing>) {
        if self.trees <= 0.0 {
            return;
        }
        // One that is closer than the others, next to the words.
        let large = [self.side * 10.2, 17.5];
        if self.leaves > 0.5
            && let Some(at) = self.stands(large[0], large[1])
        {
            things.push(Thing { kind: Kind::Round, at, turn: self.seed, size: 9.5, own: 0.37 });
        }
        // In a forest they stand close, also next to the path.
        let close = smooth(0.95, 1.0, self.trees);
        let apart = mix(8.5, 4.6, close);
        let side = (225.0 / apart) as i32;
        for row in 1..(330.0 / apart) as i32 {
            for column in -side..=side {
                let place = |kind| chance(column, row, kind + self.seed as u32);
                let x = (column as f32 + 0.15 + 0.7 * place(1)) * apart;
                let z = (row as f32 + 0.15 + 0.7 * place(2)) * apart;
                // What the eyes do not see, with room for shadows.
                if x.abs() > 20.0 + z * 0.9 {
                    continue;
                }
                let away = (x - self.path(z)).abs();
                let is_open = self.garden(x, z) > 0.25 || away < mix(8.0, 2.6, close) || away < mix(15.0, 4.0, close) && z < 30.0
                    || (x - large[0]).hypot(z - large[1]) < mix(9.0, 4.0, close);
                let grove = self.noise([x, z], 0.03, 6.0);
                let wanted = self.trees * if grove > 0.47 { 1.0 } else { mix(0.22, 0.8, close) };
                if is_open || place(3) > wanted || self.flat(x, z) < 0.72 {
                    continue;
                }
                let Some(at) = self.stands(x, z) else { continue };
                let is_pine = self.leaves < 0.5 || self.noise([x, z], 0.022, 30.0) > 0.62;
                let size = mix(mix(4.2, 6.5, close), mix(8.6, 13.0, close), place(4)) * if is_pine { 1.35 } else { 1.0 };
                let kind = if is_pine { Kind::Pine } else { Kind::Round };
                things.push(Thing { kind, at, turn: place(5) * 6.28, size, own: place(6) });
            }
        }
    }

    /// Alone on meadows, and many in deserts, where a few are large.
    fn drop_rocks(&self, things: &mut Vec<Thing>) {
        const APART: f32 = 2.2;
        for row in 2..50 {
            for column in -44..=44 {
                let place = |kind| chance(column, row, kind + self.seed as u32);
                let (x, z) = ((column as f32 + place(41)) * APART, (row as f32 + place(42)) * APART);
                let heap = smooth(0.45, 0.75, self.noise([x, z], 0.08, 40.0));
                let wanted = mix(0.012, 0.30, self.stepped) * (0.25 + 1.5 * heap);
                if self.garden(x, z) > 0.0 || x.abs() > 8.0 + z * 0.9 || place(43) > wanted || (x - self.path(z)).abs() < 1.6 {
                    continue;
                }
                let high = self.height(x, z);
                // Most are small, as they break.
                let size = mix(0.10, 1.1, place(44).powi(4)) * (1.0 + z * 0.02);
                things.push(Thing { kind: Kind::Rock, at: [x, high - size * 0.2, z], turn: place(45) * 6.28, size, own: place(46) });
            }
        }
    }

    /// Dense at the feet. Farther away there are fewer blades, and larger ones.
    fn sow_grass(&self, things: &mut Vec<Thing>) {
        let mut from = 0.6;
        while from < GRASS_ENDS {
            let to = from * 1.4;
            let apart = (from * 0.0062).max(0.021);
            let larger = apart / 0.021;
            for row in (from / apart) as i32..(to / apart) as i32 {
                let wide = ((row as f32 * apart * 0.85 + 0.8) / apart) as i32;
                for column in -wide..=wide {
                    let place = |kind| chance(column, row, kind + self.seed as u32 + (from * 64.0) as u32);
                    let (x, z) = ((column as f32 + place(11)) * apart, (row as f32 + place(12)) * apart);
                    let garden = self.garden(x, z);
                    if place(13) > self.off_path([x, z]) * self.meadow || garden > 0.0 && self.bed(x, z) > 0.0 {
                        continue;
                    }
                    let Some(at) = self.stands(x, z) else { continue };
                    let clump = self.noise([x, z], 1.3, 18.0) * 0.7 + self.noise([x, z], 0.35, 19.0) * 0.6;
                    let blooms = if garden > 0.5 { 0.0 } else { 0.055 } * self.flowers * self.flowers * smooth(0.40, 0.66, self.noise([x, z], 0.5, 20.0));
                    let kind = if place(14) < blooms { Kind::Flower } else { Kind::Grass };
                    let tall = (0.06 + 0.17 * clump * (0.5 + 0.7 * place(15))) * larger.powf(0.22) * (1.0 - 0.55 * garden);
                    let size = if kind == Kind::Flower { tall * 0.7 + 0.13 } else { tall };
                    things.push(Thing { kind, at, turn: place(16) * 6.28, size, own: place(17) });
                }
            }
            from = to;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEADOW_TEXT: &str = "land #5b6a6c high .6 rough 1 snow .28\nground #b0b070 dry 1 meadow 1 flowers 1\ntrees .9 leaves";

    #[test]
    fn a_meadow_has_all_of_it() {
        let land = Land::new(&Description::read(MEADOW_TEXT).look, 7, Stage::Land);
        let things = land.things();
        let count = |kind| things.iter().filter(|thing| thing.kind == kind).count();
        let counts = [Kind::Grass, Kind::Flower, Kind::Pine, Kind::Round].map(count);
        println!("{counts:?}");
        assert!(counts[0] > 50_000 && counts[0] < 900_000, "{counts:?}");
        assert!(counts[1..].iter().all(|count| *count > 10), "{counts:?}");
        // A rock is a bit in the ground.
        for thing in things.iter().step_by(97).filter(|thing| thing.kind != Kind::Rock) {
            assert!((thing.at[1] - land.height(thing.at[0], thing.at[2])).abs() < 0.01);
        }
    }

    #[test]
    fn lands_differ_and_are_solid() {
        let look = Description::read(MEADOW_TEXT).look;
        let (one, other) = (Land::new(&look, 1, Stage::Land), Land::new(&look, 2, Stage::Land));
        let places = (0..400).map(|i| ((i % 20) as f32 * 30.0 - 300.0, (i / 20) as f32 * 36.0));
        let mut apart = 0.0;
        for (x, z) in places {
            let high = one.height(x, z);
            assert!(high.is_finite() && (-20.0..420.0).contains(&high), "{high} at {x}, {z}");
            assert!(one.color(x, z).iter().all(|part| (0.0..=1.0).contains(part)));
            apart += (high - other.height(x, z)).abs();
        }
        assert!(apart > 400.0);
    }
}
