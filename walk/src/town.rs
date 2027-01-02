//! Reads a town out of a scanned map. Filled black shapes are buildings on most old surveys, while
//! roads, letters and contours are thin lines.

use std::collections::HashMap;

use glam::Vec2;

use crate::grow::outline;
use crate::land::Land;
use crate::times::{Region, Times};

/// How deep a house in a row is at most, in metres.
const DEPTH: f32 = 14.5;

/// A building. Where it stands is the map's own, or comes from who described the town. What it
/// looks like is in the plan with this number, and settled by its seed.
#[derive(Clone, Copy, Debug)]
pub struct House {
    pub place: Vec2,
    /// Where its front looks, as an angle from north to the east.
    pub turn: f32,
    /// Half its front and half its depth.
    pub half: Vec2,
    pub plan: u16,
    pub seed: f32,
    /// What one cannot see over.
    pub height: f32,
    /// It was described by itself, so it is seen whole from afar too.
    pub single: bool,
}

impl House {
    pub fn axes(&self) -> (Vec2, Vec2) {
        let (sin, cos) = self.turn.sin_cos();
        (Vec2::new(cos, sin), Vec2::new(sin, -cos))
    }
}

pub struct Town {
    pub houses: Vec<House>,
    /// What the buildings are like.
    pub times: Times,
    /// Two numbers for each point of the map: how far it is to filled ink (128 is at its edge, a
    /// step is a quarter of a metre), and how much it is a street.
    pub ground: Vec<u8>,
    pub width: usize,
    pub height: usize,
    size: Vec2,
    /// Which houses are near, in squares of `CELL` metres.
    cells: Vec<(u32, u32)>,
    order: Vec<u32>,
    wide: usize,
}

const CELL: f32 = 32.;
/// More would be slow to draw.
const MOST: usize = 600_000;
/// Printing ink spreads, so houses begin this many metres inside it.
const BLEED: f32 = 1.8;

impl Town {
    pub fn empty(size: Vec2) -> Self {
        let ground = vec![255, 0, 255, 0, 255, 0, 255, 0];
        Self::with(Vec::new(), Times::default(), ground, 2, 2, size)
    }

    /// Whether a map is printed on old paper, where houses are filled black shapes. In a picture
    /// from the air, black would be a shadow, and on a modern map a letter.
    pub fn is_old(map: &[u8]) -> bool {
        let (mut paper, mut all) = (0, 0);
        for p in map.as_chunks::<4>().0.iter().step_by(37) {
            let (r, g, b) = (p[0] as i32, p[1] as i32, p[2] as i32);
            all += 1;
            paper += (r + g + b > 480 && r >= g && g > b && r - b >= 18 && r - b < 130) as u32;
        }
        paper * 2 > all
    }

    /// What the houses look like comes from `times`, where they stand from the map.
    pub fn read(map: &[u8], width: usize, height: usize, land: &Land, times: &Times) -> Self {
        if width < 64 || height < 64 || map.len() != width * height * 4 {
            return Self::empty(land.size);
        }
        let pixel = land.size / Vec2::new(width as f32, height as f32);
        let ink: Vec<u8> = map
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| {
                let (r, g, b) = (p[0] as i32, p[1] as i32, p[2] as i32);
                // Black, rather than the blue of water or the brown of contours.
                (r + g + b < 330 && r - b < 80 && b - r < 25) as u8
            })
            .collect();
        // What is left once thin lines are gone: shrink, then grow back.
        let solid = spread(&spread(&ink, width, height, false), width, height, true);
        let turns = Turns::new(&ink, width, height);
        let (mut ground, open) = read_ground(&ink, &solid, width, height, pixel.x);
        let dark = |n: usize| 330. - map[n * 4..n * 4 + 3].iter().map(|&c| c as f32).sum::<f32>();
        let edges = edges(&solid, width, height, pixel, dark);
        straighten(&mut ground, &edges, width, height, pixel.x);
        // What is between the buildings of a place with a name is not paved.
        for region in &times.places {
            let low = ((region.place - region.reach) / pixel)
                .max(Vec2::ZERO)
                .as_usizevec2();
            let high = ((region.place + region.reach) / pixel)
                .max(Vec2::ZERO)
                .as_usizevec2();
            for z in low.y..high.y.min(height) {
                for x in low.x..high.x.min(width) {
                    let at = (Vec2::new(x as f32, z as f32) + 0.5) * pixel;
                    if region.grounds && at.distance(region.place) < region.reach {
                        ground[(z * width + x) * 2 + 1] = 0;
                    }
                }
            }
        }
        let houses = place_houses(
            &solid, &open, width, height, pixel, &edges, &turns, land, times,
        );
        Self::with(houses, times.clone(), ground, width, height, land.size)
    }

    fn with(
        houses: Vec<House>,
        times: Times,
        ground: Vec<u8>,
        width: usize,
        height: usize,
        size: Vec2,
    ) -> Self {
        let wide = (size.x / CELL) as usize + 1;
        let deep = (size.y / CELL) as usize + 1;
        // Large ones are in several squares.
        let mut pairs: Vec<(u32, u32)> = Vec::with_capacity(houses.len());
        for (n, house) in houses.iter().enumerate() {
            let (right, front) = house.axes();
            let around =
                (right.abs() * house.half.x + front.abs() * house.half.y - 12.).max(Vec2::ZERO);
            let low = ((house.place - around) / CELL)
                .max(Vec2::ZERO)
                .as_usizevec2();
            let high = ((house.place + around) / CELL)
                .max(Vec2::ZERO)
                .as_usizevec2();
            for z in low.y.min(deep - 1)..=high.y.min(deep - 1) {
                for x in low.x.min(wide - 1)..=high.x.min(wide - 1) {
                    pairs.push(((z * wide + x) as u32, n as u32));
                }
            }
        }
        pairs.sort_unstable();
        let mut cells = vec![(0, 0); wide * deep];
        for (at, (cell, _)) in pairs.iter().enumerate() {
            let cell = &mut cells[*cell as usize];
            if cell.1 == 0 {
                cell.0 = at as u32;
            }
            cell.1 = at as u32 + 1;
        }
        let order = pairs.into_iter().map(|(_, n)| n).collect();
        Self {
            houses,
            times,
            ground,
            width,
            height,
            size,
            cells,
            order,
            wide,
        }
    }

    /// The houses whose middle is at most so far away, and possibly some more.
    pub fn near(&self, place: Vec2, far: f32) -> impl Iterator<Item = &House> {
        let low = ((place - far) / CELL).max(Vec2::ZERO);
        let high = ((place + far) / CELL).max(Vec2::ZERO);
        let deep = self.cells.len() / self.wide;
        (low.y as usize..(high.y as usize + 1).min(deep)).flat_map(move |z| {
            (low.x as usize..(high.x as usize + 1).min(self.wide)).flat_map(move |x| {
                let (from, to) = self.cells[z * self.wide + x];
                self.order[from as usize..to as usize]
                    .iter()
                    .map(|&n| &self.houses[n as usize])
            })
        })
    }

    /// How high the walls of neighbours cover the left and the right side of a house.
    pub fn beside(&self, house: &House) -> [f32; 2] {
        let (right, _) = house.axes();
        // `right` is to the left of who stands in the street.
        [1., -1.].map(|side| {
            let at = house.place + right * side * (house.half.x + 0.8);
            let over = self.near(at, 14.).filter(|other| {
                let (right, front) = other.axes();
                let off = at - other.place;
                off.dot(right).abs() < other.half.x && off.dot(front).abs() < other.half.y * 0.7
            });
            over.map(|other| other.height).fold(0., f32::max)
        })
    }

    /// Moves someone who is this wide out of houses.
    pub fn push_out(&self, mut place: Vec2, wide: f32) -> Vec2 {
        for _ in 0..3 {
            let mut moved = false;
            for house in self.near(place, 14.) {
                let (right, front) = house.axes();
                let half = house.half + wide;
                let off = place - house.place;
                let (x, z) = (off.dot(right), off.dot(front));
                let (dx, dz) = (half.x - x.abs(), half.y - z.abs());
                if dx <= 0. || dz <= 0. {
                    continue;
                }
                moved = true;
                // In a row of houses there is no room to the side.
                place += if dz < dx * 2.5 {
                    front * dz * z.signum()
                } else {
                    right * dx * x.signum()
                };
            }
            if !moved {
                break;
            }
        }
        place
    }

    /// How far one sees from a place before a house is in the way.
    pub fn free(&self, from: Vec2, way: Vec2, far: f32, above: f32) -> f32 {
        let mut free = far;
        for house in self.near(from + way * far / 2., far / 2. + 12.) {
            if house.height < above {
                continue;
            }
            let (right, front) = house.axes();
            let half = house.half + 0.35;
            let off = from - house.place;
            let (mut enter, mut leave) = (f32::MIN, f32::MAX);
            for (axis, half) in [(right, half.x), (front, half.y)] {
                let (at, go) = (off.dot(axis), way.dot(axis));
                if go.abs() < 1e-5 {
                    if at.abs() > half {
                        leave = f32::MIN;
                    }
                    continue;
                }
                let (a, b) = ((-half - at) / go, (half - at) / go);
                enter = enter.max(a.min(b));
                leave = leave.min(a.max(b));
            }
            if leave > enter.max(0.) {
                free = free.min(enter.max(0.));
            }
        }
        free
    }

    /// The nearest street to a place, if one is within 150 metres.
    pub fn street(&self, place: Vec2) -> Option<Vec2> {
        if self.times.place(place).is_some_and(|region| region.grounds) {
            return Some(place);
        }
        let pixel = self.size / Vec2::new(self.width as f32, self.height as f32);
        let at = place / pixel;
        let reach = (150. / pixel.x) as i32;
        let mut best = None;
        for dz in -reach..=reach {
            for dx in -reach..=reach {
                let (x, z) = (at.x as i32 + dx, at.y as i32 + dz);
                if x < 0 || z < 0 || x >= self.width as i32 || z >= self.height as i32 {
                    continue;
                }
                let n = (z as usize * self.width + x as usize) * 2;
                let far = dx * dx + dz * dz;
                // In the middle, some metres from the houses.
                if self.ground[n + 1] > 150
                    && self.ground[n] > 128 + 24
                    && best.is_none_or(|(least, _)| far < least)
                {
                    best = Some((far, (Vec2::new(x as f32, z as f32) + 0.5) * pixel));
                }
            }
        }
        best.map(|(_, place)| place)
    }
}

/// A straight piece of the edge of something black, which lies to its right.
#[derive(Clone, Copy, Debug)]
struct Edge {
    from: Vec2,
    to: Vec2,
}

impl Edge {
    fn way(&self) -> Vec2 {
        (self.to - self.from).normalize_or_zero()
    }

    fn outward(&self) -> Vec2 {
        let way = self.way();
        Vec2::new(way.y, -way.x)
    }
}

/// The outlines of everything black as straight lines, in metres.
fn edges(
    solid: &[u8],
    width: usize,
    height: usize,
    pixel: Vec2,
    dark: impl Fn(usize) -> f32,
) -> Vec<Edge> {
    // Each crossing of the outline with a line between two points, and the one that follows it.
    // Its name is the first point twice, and one more if the second point is below.
    let mut next = HashMap::new();
    for z in 0..height - 1 {
        for x in 0..width - 1 {
            let n = z * width + x;
            let (top, left) = (n * 2, n * 2 + 1);
            let (right, bottom) = ((n + 1) * 2 + 1, (n + width) * 2);
            let case =
                solid[n] | solid[n + 1] << 1 | solid[n + width + 1] << 2 | solid[n + width] << 3;
            let (a, b) = match case {
                1 | 5 => (top, left),
                2 | 10 => (right, top),
                4 => (bottom, right),
                8 => (left, bottom),
                3 => (right, left),
                6 => (bottom, top),
                12 => (left, right),
                9 => (top, bottom),
                14 => (left, top),
                13 => (top, right),
                11 => (right, bottom),
                7 => (bottom, left),
                _ => continue,
            };
            next.insert(a, b);
            if case == 5 {
                next.insert(bottom, right);
            } else if case == 10 {
                next.insert(left, bottom);
            }
        }
    }
    let place = |name: usize| {
        let (a, below) = (name / 2, name % 2);
        let b = if below == 1 { a + width } else { a + 1 };
        // Between two points the edge is where the ink is half as dark.
        let (da, db) = (
            dark(a).abs().clamp(30., 250.),
            dark(b).abs().clamp(30., 250.),
        );
        let t = da / (da + db);
        let at = Vec2::new((a % width) as f32, (a / width) as f32) + 0.5;
        (at + if below == 1 { Vec2::Y } else { Vec2::X } * t) * pixel
    };
    let mut starts: Vec<usize> = next.keys().copied().collect();
    starts.sort_unstable();
    let mut edges = Vec::new();
    for start in starts {
        let mut line = Vec::new();
        let mut at = start;
        while let Some(to) = next.remove(&at) {
            line.push(place(at));
            at = to;
        }
        if line.len() < 4 {
            continue;
        }
        // Begin at a corner: the point that is farthest from the middle.
        let middle = line.iter().sum::<Vec2>() / line.len() as f32;
        let corner = (0..line.len())
            .max_by(|&a, &b| {
                middle
                    .distance_squared(line[a])
                    .total_cmp(&middle.distance_squared(line[b]))
            })
            .unwrap_or(0);
        line.rotate_left(corner);
        line.push(line[0]);
        let first = edges.len();
        simplify(&line, pixel.x * 0.62, &mut edges);
        fit(&mut edges[first..]);
    }
    edges
}

/// Straight lines that stay this close to a line.
fn simplify(line: &[Vec2], close: f32, edges: &mut Vec<Edge>) {
    let mut left = vec![(0, line.len() - 1)];
    while let Some((a, b)) = left.pop() {
        let way = (line[b] - line[a]).normalize_or_zero();
        let off = |n: usize| {
            let to = line[n] - line[a];
            if way == Vec2::ZERO {
                to.length()
            } else {
                to.perp_dot(way).abs()
            }
        };
        let worst = (a + 1..b).max_by(|&m, &n| off(m).total_cmp(&off(n)));
        match worst {
            Some(worst) if off(worst) > close => {
                left.push((worst, b));
                left.push((a, worst));
            }
            _ => edges.push(Edge {
                from: line[a],
                to: line[b],
            }),
        }
    }
}

/// Corners that the scan made round become sharp again.
fn fit(edges: &mut [Edge]) {
    let count = edges.len();
    if count < 5 {
        return;
    }
    for n in 0..count {
        let (before, after) = (edges[(n + count - 1) % count], edges[(n + 1) % count]);
        let long = edges[n].from.distance(edges[n].to);
        let least = before
            .from
            .distance(before.to)
            .min(after.from.distance(after.to));
        if long > 13. || least < long * 1.5 {
            continue;
        }
        let (p, d, q, e) = (before.from, before.way(), after.to, after.way());
        let turn = d.perp_dot(e);
        if turn.abs() < 0.6 {
            continue;
        }
        let corner = p + d * ((q - p).perp_dot(e) / turn);
        if corner.distance(edges[n].from) < 14. && corner.distance(edges[n].to) < 14. {
            edges[(n + count - 1) % count].to = corner;
            edges[(n + 1) % count].from = corner;
            edges[n] = Edge {
                from: corner,
                to: corner,
            };
        }
    }
}

/// Measures how far it is to the walls again, from the straight edges instead of the points.
fn straighten(ground: &mut [u8], edges: &[Edge], width: usize, height: usize, metres: f32) {
    const REACH: f32 = 13.;
    let mut best = vec![REACH; width * height];
    for edge in edges {
        let long = edge.from.distance(edge.to);
        if long < 0.1 {
            continue;
        }
        let (way, out) = (edge.way(), edge.outward());
        let low = ((edge.from.min(edge.to) - REACH) / metres).max(Vec2::ZERO);
        let high = (edge.from.max(edge.to) + REACH) / metres;
        for z in low.y as usize..(high.y as usize + 1).min(height) {
            for x in low.x as usize..(high.x as usize + 1).min(width) {
                let at = (Vec2::new(x as f32, z as f32) + 0.5) * metres - edge.from;
                let along = at.dot(way);
                let off = (at - way * along.clamp(0., long)).length();
                let n = z * width + x;
                // At a corner both edges are as near. The one that looks at it knows the side.
                if off < best[n] - 0.01 || off < best[n] + 0.01 && (0. ..long).contains(&along) {
                    best[n] = off.min(best[n]);
                    let inside = if (0. ..long).contains(&along) {
                        at.dot(out) < 0.
                    } else {
                        (ground[n * 2] as f32) < 128. + BLEED * 4.
                    };
                    let far = if inside { -off } else { off };
                    ground[n * 2] = (128. + (far + BLEED) * 4.).clamp(0., 255.) as u8;
                }
            }
        }
    }
}

/// The ground that is taken already.
struct Lots {
    wide: usize,
    cells: Vec<Vec<(Vec2, Vec2, Vec2, Vec2)>>,
}

impl Lots {
    fn cell(&self, place: Vec2) -> (usize, usize) {
        let at = (place / CELL).max(Vec2::ZERO);
        let deep = self.cells.len() / self.wide;
        (
            (at.x as usize).min(self.wide - 1),
            (at.y as usize).min(deep - 1),
        )
    }

    fn free(&self, place: Vec2, front: Vec2, half: Vec2) -> bool {
        let right = Vec2::new(-front.y, front.x);
        let (low, high) = (self.cell(place - CELL), self.cell(place + CELL));
        (low.1..=high.1).all(|z| {
            (low.0..=high.0).all(|x| {
                self.cells[z * self.wide + x].iter().all(|&(p, f, r, h)| {
                    let off = p - place;
                    [front, right, f, r].iter().any(|axis| {
                        let sum = (front.dot(*axis) * half.y).abs()
                            + (right.dot(*axis) * half.x).abs()
                            + (f.dot(*axis) * h.y).abs()
                            + (r.dot(*axis) * h.x).abs();
                        off.dot(*axis).abs() > sum - 0.25
                    })
                })
            })
        })
    }

    fn take(&mut self, place: Vec2, front: Vec2, half: Vec2) {
        let (x, z) = self.cell(place);
        let right = Vec2::new(-front.y, front.x);
        self.cells[z * self.wide + x].push((place, front, right, half));
    }
}

/// Puts houses in rows along the edges that look at a street, and smaller ones behind them.
#[allow(clippy::too_many_arguments)]
fn place_houses(
    solid: &[u8],
    open: &[bool],
    width: usize,
    height: usize,
    pixel: Vec2,
    edges: &[Edge],
    turns: &Turns,
    land: &Land,
    times: &Times,
) -> Vec<House> {
    let point = |place: Vec2| -> Option<usize> {
        let at = place / pixel;
        (at.x >= 0. && at.y >= 0. && (at.x as usize) < width && (at.y as usize) < height)
            .then(|| at.y as usize * width + at.x as usize)
    };
    let black = |place: Vec2| point(place).is_some_and(|n| solid[n] == 1);
    let street = |place: Vec2| point(place).is_some_and(|n| open[n]);
    let wide = (land.size.x / CELL) as usize + 1;
    let deep = (land.size.y / CELL) as usize + 1;
    let mut lots = Lots {
        wide,
        cells: vec![Vec::new(); wide * deep],
    };
    let mut houses = Vec::new();
    let mut build = |place: Vec2, front: Vec2, half: Vec2, plan: u16, single: bool| {
        let seed = scatter((place.x * 2.) as u32, (place.y * 2.) as u32);
        let height = match times.plans.get(plan as usize) {
            Some(plan) => outline(plan, times, seed, half).top,
            None => 5.,
        };
        houses.push(House {
            place,
            turn: front.x.atan2(-front.y),
            half,
            plan,
            seed,
            height,
            single,
        });
        houses.len() < MOST
    };
    let dense = |place: Vec2| {
        let at = place / pixel / Turns::CELL as f32;
        let (x, z) = (
            (at.x as usize).min(turns.across - 1),
            (at.y as usize).min(turns.down - 1),
        );
        turns.dense(x, z)
    };

    let turn_at = |place: Vec2| {
        let at = place / pixel / Turns::CELL as f32;
        turns.at(
            (at.x as usize).min(turns.across - 1),
            (at.y as usize).min(turns.down - 1),
        )
    };

    // First what was described by itself, as it takes the ground from all others.
    for single in &times.singles {
        let plan = &times.plans[single.plan as usize];
        let seed = scatter((single.place.x * 2.) as u32, (single.place.y * 2.) as u32);
        let (wide, deep) = plan.size(seed).unwrap_or((9., 12.));
        let turn = single.turn.or(turn_at(single.place)).unwrap_or(0.);
        let front = Vec2::new(turn.sin(), -turn.cos());
        let half = Vec2::new(wide, deep) / 2.;
        lots.take(single.place, front, half);
        build(single.place, front, half, single.plan, true);
    }
    // Then places with a name, where each black shape is one building.
    for region in &times.places {
        for (place, half, turn) in shapes_in(region, solid, width, height, pixel) {
            let seed = scatter(place.x as u32, 9 + place.y as u32);
            let Some(plan) = region.pick(seed) else {
                break;
            };
            // Its long side is the front, and looks at the middle of the place.
            let (sin, cos) = turn.sin_cos();
            let (half, mut front) = match half.x >= half.y {
                true => (half, Vec2::new(-sin, cos)),
                false => (Vec2::new(half.y, half.x), Vec2::new(cos, sin)),
            };
            if front.dot(region.place - place) < 0. {
                front = -front;
            }
            if lots.free(place, front, half) && land.height(place) > 0.4 {
                lots.take(place, front, half);
                build(place, front, half, plan, false);
            }
        }
    }

    let mut rows: Vec<&Edge> = edges
        .iter()
        .filter(|edge| {
            let middle = (edge.from + edge.to) / 2.;
            edge.from.distance(edge.to) > 5.
                && [1.2, 2.2]
                    .iter()
                    .any(|n| street(middle + edge.outward() * pixel.x * *n))
                && !times.is_word(middle)
                && times.place(middle).is_none()
        })
        .collect();
    rows.sort_by(|a, b| b.from.distance(b.to).total_cmp(&a.from.distance(a.to)));
    for edge in rows {
        let (way, out) = (edge.way(), edge.outward());
        let long = edge.from.distance(edge.to);
        // Where along the edge there is room, in half metres.
        let steps = (long * 2.) as usize;
        let room = |n: usize| {
            let at = edge.from + way * (n as f32 * 0.5 + 0.25) - out * (4.5 + BLEED);
            black(at + out * 1.2)
                && land.height(at) > 0.8
                && lots.free(at, out, Vec2::new(0.25, 4.5))
        };
        let room: Vec<bool> = (0..steps).map(room).collect();
        let mut n = 0;
        while n < steps {
            let end = (n..steps).find(|&m| !room[m]).unwrap_or(steps);
            let (from, span) = (n as f32 * 0.5, (end - n) as f32 * 0.5);
            n = end + 1;
            if span < 4.8 {
                continue;
            }
            let name = edge.from.as_uvec2();
            // Which houses stand side by side, until the row is full.
            let mut row: Vec<(u16, f32)> = Vec::new();
            let mut sum = 0.;
            let mut last = None;
            while sum < span - 3. && row.len() < 200 {
                let n = row.len() as u32;
                let luck = |more: u32| scatter(name.x.wrapping_add(n * 7919), name.y + more);
                let place = edge.from + way * (from + sum);
                // Builders put up some of the same side by side.
                let plan = match last {
                    Some(plan) if luck(40) < 0.35 => plan,
                    _ => times.pick(place, dense(place), [luck(0), luck(1000)]),
                };
                let said = times.plans[plan as usize].about(luck(2000), crate::plan::Word::Front);
                let wide = said.and_then(|said| said.first(0)).unwrap_or(7.4);
                let wide = wide.clamp(4., 40.);
                // What is too wide for the rest gives way to something narrow.
                if sum + wide > span * 1.15 && row.is_empty() && wide > 9. && n < 199 {
                    row.push((plan, span.min(wide)));
                    sum += span;
                    break;
                }
                last = Some(plan);
                row.push((plan, wide));
                sum += wide;
            }
            let fit = (span / sum).clamp(0.6, 1.3);
            let mut along = (span - sum * fit) / 2.;
            for (plan, wide) in row {
                let front = wide * fit;
                let here = edge.from - out * BLEED + way * (from + along + front / 2.);
                along += front;
                let fits = |depth: &f32| {
                    let place = here - out * depth / 2.;
                    [0.3, 0.6, 0.9]
                        .iter()
                        .all(|t| black(here - out * depth * *t))
                        && lots.free(place, out, Vec2::new(front, *depth) / 2.)
                };
                let Some(depth) = [DEPTH, 11.5, 9.].into_iter().find(fits) else {
                    continue;
                };
                let place = here - out * depth / 2.;
                let half = Vec2::new(front, depth) / 2.;
                lots.take(place, out, half);
                if !build(place, out, half, plan, false) {
                    return houses;
                }
            }
        }
    }

    // What is black behind the rows.
    let half = Vec2::new(3.5, 4.);
    let side = Turns::CELL as f32 * pixel.x;
    for cell_z in 0..turns.down {
        for cell_x in 0..turns.across {
            let Some(turn) = turns.at(cell_x, cell_z) else {
                continue;
            };
            let (sin, cos) = turn.sin_cos();
            let (a, b) = (Vec2::new(cos, sin), Vec2::new(-sin, cos));
            let corner = Vec2::new(cell_x as f32, cell_z as f32) * side;
            let step = 8.4;
            let around = (side * 0.75 / step) as i32 + 1;
            for v in -around..=around {
                for u in -around..=around {
                    let place = corner + side / 2. + (a * u as f32 + b * v as f32) * step;
                    let inside = place - corner;
                    if inside.cmplt(Vec2::ZERO).any() || inside.cmpge(Vec2::splat(side)).any() {
                        continue;
                    }
                    let seed = scatter(place.y as u32, place.x as u32);
                    let front = if seed < 0.35 { b } else { a };
                    let corners = [a + b, a - b, b - a, -a - b];
                    if seed > 0.75
                        || times.is_word(place)
                        || times.place(place).is_some()
                        || !corners.iter().all(|way| black(place + way * 3.))
                        || land.height(place) < 0.8
                        || !lots.free(place, front, half)
                    {
                        continue;
                    }
                    lots.take(place, front, half);
                    let luck = [scatter(place.x as u32, 5), scatter(place.x as u32, 6)];
                    let plan = times.pick(place, dense(place), luck);
                    if !build(place, front, half, plan, false) {
                        return houses;
                    }
                }
            }
        }
    }
    houses
}

/// The black shapes of a place, each as a rectangle: its middle, half its size and its turn.
fn shapes_in(
    region: &Region,
    solid: &[u8],
    width: usize,
    height: usize,
    pixel: Vec2,
) -> Vec<(Vec2, Vec2, f32)> {
    let low = ((region.place - region.reach) / pixel)
        .max(Vec2::ONE)
        .as_usizevec2();
    let high = ((region.place + region.reach) / pixel)
        .max(Vec2::ONE)
        .as_usizevec2();
    let high = high.min(glam::USizeVec2::new(width - 2, height - 2));
    let mut seen = std::collections::HashSet::new();
    let mut all = Vec::new();
    for z in low.y..high.y {
        for x in low.x..high.x {
            let n = z * width + x;
            if solid[n] == 0 || !seen.insert(n) {
                continue;
            }
            let mut shape = vec![n];
            let mut next = 0;
            while next < shape.len() && shape.len() < 4000 {
                let n = shape[next];
                next += 1;
                let (x, z) = (n % width, n / width);
                if x == 0 || z == 0 || x + 1 == width || z + 1 == height {
                    continue;
                }
                for m in [n - 1, n + 1, n - width, n + width] {
                    if solid[m] == 1 && seen.insert(m) {
                        shape.push(m);
                    }
                }
            }
            let places: Vec<Vec2> = shape
                .iter()
                .map(|n| (Vec2::new((n % width) as f32, (n / width) as f32) + 0.5) * pixel)
                .collect();
            // The turn in which it fits the smallest rectangle.
            let fit = |turn: f32| {
                let (sin, cos) = turn.sin_cos();
                let (a, b) = (Vec2::new(cos, sin), Vec2::new(-sin, cos));
                let (mut low, mut high) = (Vec2::MAX, Vec2::MIN);
                for place in &places {
                    let at = Vec2::new(place.dot(a), place.dot(b));
                    (low, high) = (low.min(at), high.max(at));
                }
                let middle = (low + high) / 2.;
                (a * middle.x + b * middle.y, (high - low + pixel) / 2., turn)
            };
            let area = |one: &(Vec2, Vec2, f32)| one.1.x * one.1.y;
            let best = (0..30)
                .map(|n| fit((n as f32 * 3.).to_radians()))
                .min_by(|a, b| area(a).total_cmp(&area(b)));
            let Some((place, half, turn)) = best else {
                continue;
            };
            let half = half - BLEED;
            // Larger ones are blocks of a town, and are built as rows.
            if half.min_element() > 2.
                && half.max_element() < 18.
                && region.place.distance(place) < region.reach
            {
                all.push((place, half, turn));
            }
        }
    }
    all
}

/// Which way the streets run, in large squares of the map.
struct Turns {
    across: usize,
    down: usize,
    cells: Vec<Option<(f32, f32)>>,
}

impl Turns {
    const CELL: usize = 24;

    fn new(ink: &[u8], width: usize, height: usize) -> Self {
        let (across, down) = (width / Self::CELL, height / Self::CELL);
        // For each square: four times the direction of the edges, and how much of it is black.
        let mut sums = vec![(0f32, 0f32, 0f32); across * down];
        for z in 1..(down * Self::CELL).min(height - 1) {
            for x in 1..(across * Self::CELL).min(width - 1) {
                let at = |dx: isize, dz: isize| {
                    ink[((z as isize + dz) * width as isize + x as isize + dx) as usize] as i32
                };
                let gx =
                    at(1, -1) + 2 * at(1, 0) + at(1, 1) - at(-1, -1) - 2 * at(-1, 0) - at(-1, 1);
                let gz =
                    at(-1, 1) + 2 * at(0, 1) + at(1, 1) - at(-1, -1) - 2 * at(0, -1) - at(1, -1);
                let (re, im) = ((gx * gx - gz * gz) as f32, (2 * gx * gz) as f32);
                let sum = &mut sums[z / Self::CELL * across + x / Self::CELL];
                sum.0 += re * re - im * im;
                sum.1 += 2. * re * im;
                sum.2 += ink[z * width + x] as f32;
            }
        }
        let full = (Self::CELL * Self::CELL) as f32;
        let mut cells = vec![None; across * down];
        for z in 0..down {
            for x in 0..across {
                let (mut re, mut im, mut black) = (0., 0., 0.);
                let mut count = 0.;
                for z in z.saturating_sub(2)..(z + 3).min(down) {
                    for x in x.saturating_sub(2)..(x + 3).min(across) {
                        let sum = sums[z * across + x];
                        re += sum.0;
                        im += sum.1;
                        black += sum.2;
                        count += full;
                    }
                }
                if sums[z * across + x].2 > full * 0.01 {
                    // In steps of a degree, so that neighbours share a lattice.
                    let turn = (im.atan2(re) / 4.).to_degrees().round().to_radians();
                    cells[z * across + x] = Some((turn, black / count));
                }
            }
        }
        Self {
            across,
            down,
            cells,
        }
    }

    fn at(&self, x: usize, z: usize) -> Option<f32> {
        self.cells[z * self.across + x].map(|(turn, _)| turn)
    }

    fn dense(&self, x: usize, z: usize) -> f32 {
        self.cells[z * self.across + x].map_or(0., |(_, dense)| dense)
    }
}

/// Where the streets are: white, connected with the whole town, and between black things.
fn read_ground(
    ink: &[u8],
    solid: &[u8],
    width: usize,
    height: usize,
    metres: f32,
) -> (Vec<u8>, Vec<bool>) {
    // Yards are white too, but closed in.
    let mut part = vec![0u32; ink.len()];
    let mut sizes = vec![0u32];
    let mut stack = Vec::new();
    for start in 0..ink.len() {
        if ink[start] == 1 || part[start] != 0 {
            continue;
        }
        let name = sizes.len() as u32;
        sizes.push(0);
        part[start] = name;
        stack.push(start);
        while let Some(n) = stack.pop() {
            sizes[name as usize] += 1;
            let x = n % width;
            let mut visit = |n: usize| {
                if ink[n] == 0 && part[n] == 0 {
                    part[n] = name;
                    stack.push(n);
                }
            };
            if x > 0 {
                visit(n - 1);
            }
            if x + 1 < width {
                visit(n + 1);
            }
            if n >= width {
                visit(n - width);
            }
            if n + width < ink.len() {
                visit(n + width);
            }
        }
    }
    let yard = (30_000. / (metres * metres)) as u32;
    let to_ink = distances(ink, width, height, 1);
    let outside = distances(solid, width, height, 1);
    let inside = distances(solid, width, height, 0);
    let mut ground = Vec::with_capacity(ink.len() * 2);
    let open = part
        .iter()
        .map(|&n| n != 0 && sizes[n as usize] > yard)
        .collect();
    for n in 0..ink.len() {
        let far = if solid[n] == 1 {
            -(inside[n] - 0.5)
        } else {
            outside[n] - 0.5
        } * metres;
        ground.push((128. + (far + BLEED) * 4.).clamp(0., 255.) as u8);
        // Streets are at most about 35 metres wide, so ink is never far.
        let street = part[n] != 0
            && sizes[part[n] as usize] > yard
            && to_ink[n] * metres < 16.
            && outside[n] * metres < 90.;
        ground.push(
            if street || ink[n] == 1 && solid[n] == 0 && outside[n] * metres < 90. {
                255
            } else {
                0
            },
        );
    }
    (ground, open)
}

/// How far each point is from one with this value, in points, about right up to 120.
fn distances(from: &[u8], width: usize, height: usize, value: u8) -> Vec<f32> {
    let mut far: Vec<f32> = from
        .iter()
        .map(|&one| if one == value { 0. } else { 120. })
        .collect();
    const ASLANT: f32 = std::f32::consts::SQRT_2;
    for z in 0..height {
        for x in 0..width {
            let n = z * width + x;
            let mut least = far[n];
            if x > 0 {
                least = least.min(far[n - 1] + 1.);
            }
            if z > 0 {
                least = least.min(far[n - width] + 1.);
                if x > 0 {
                    least = least.min(far[n - width - 1] + ASLANT);
                }
                if x + 1 < width {
                    least = least.min(far[n - width + 1] + ASLANT);
                }
            }
            far[n] = least;
        }
    }
    for z in (0..height).rev() {
        for x in (0..width).rev() {
            let n = z * width + x;
            let mut least = far[n];
            if x + 1 < width {
                least = least.min(far[n + 1] + 1.);
            }
            if z + 1 < height {
                least = least.min(far[n + width] + 1.);
                if x + 1 < width {
                    least = least.min(far[n + width + 1] + ASLANT);
                }
                if x > 0 {
                    least = least.min(far[n + width - 1] + ASLANT);
                }
            }
            far[n] = least;
        }
    }
    far
}

/// The smallest or largest value of each 3 by 3 square.
fn spread(from: &[u8], width: usize, height: usize, grow: bool) -> Vec<u8> {
    let mut rows = vec![0u8; from.len()];
    let mut out = vec![0u8; from.len()];
    let pick = |a: u8, b: u8, c: u8| if grow { a | b | c } else { a & b & c };
    for z in 0..height {
        for x in 1..width - 1 {
            let i = z * width + x;
            rows[i] = pick(from[i - 1], from[i], from[i + 1]);
        }
    }
    for z in 1..height - 1 {
        for x in 0..width {
            let i = z * width + x;
            out[i] = pick(rows[i - width], rows[i], rows[i + width]);
        }
    }
    out
}

pub(crate) fn scatter(x: u32, z: u32) -> f32 {
    let mut n = x.wrapping_mul(0x9E37_79B1) ^ z.wrapping_mul(0x85EB_CA77);
    n = (n ^ (n >> 15)).wrapping_mul(0x2C1B_3C6D);
    n = (n ^ (n >> 12)).wrapping_mul(0x297A_2D39);
    ((n ^ (n >> 15)) >> 8) as f32 / (1 << 24) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 630 metres, 5 a pixel, with a block 60 metres wide at 200 and a road.
    fn map(color: [u8; 3]) -> (Vec<u8>, usize) {
        let side = 126;
        let mut map = vec![230u8; side * side * 4];
        let mut ink = |x: usize, z: usize, color: [u8; 3]| {
            map[(z * side + x) * 4..][..3].copy_from_slice(&color);
        };
        for z in 40..52 {
            for x in 40..52 {
                ink(x, z, color);
            }
        }
        for x in 0..side {
            ink(x, 90, color);
            ink(x, 91, color);
        }
        (map, side)
    }

    fn flat(height: f32) -> Land {
        Land::new(2, 2, Vec2::splat(630.), vec![height; 4]).unwrap()
    }

    #[test]
    fn filled_shapes_are_houses_and_lines_are_not() {
        let (black, side) = map([20, 18, 15]);
        let town = Town::read(&black, side, side, &flat(20.), &Times::default());
        assert!(town.houses.len() >= 12, "{}", town.houses.len());
        for house in &town.houses {
            assert!(house.place.cmpge(Vec2::splat(195.)).all(), "{house:?}");
            assert!(house.place.cmple(Vec2::splat(265.)).all(), "{house:?}");
        }
        let none = |map: &[u8], height| {
            assert!(
                Town::read(map, side, side, &flat(height), &Times::default())
                    .houses
                    .is_empty()
            )
        };
        none(&black, 0.);
        none(&black[4..], 20.);
        // The same shape in the blue of water.
        none(&map([30, 70, 120]).0, 20.);
    }

    #[test]
    fn houses_do_not_stand_in_each_other() {
        let (black, side) = map([20, 18, 15]);
        let houses = Town::read(&black, side, side, &flat(20.), &Times::default()).houses;
        for (n, a) in houses.iter().enumerate() {
            for b in &houses[n + 1..] {
                let (right, front) = a.axes();
                let off = b.place - a.place;
                let apart = off.dot(right).abs() > (a.half.x + b.half.x) * 0.85
                    || off.dot(front).abs() > (a.half.y + b.half.y) * 0.5;
                assert!(apart, "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn nobody_walks_through_a_wall() {
        let (black, side) = map([20, 18, 15]);
        let town = Town::read(&black, side, side, &flat(20.), &Times::default());
        let house = town.houses[0];
        let out = town.push_out(house.place, 0.3);
        for house in town.near(out, 20.) {
            let (right, front) = house.axes();
            let off = out - house.place;
            let half = house.half;
            assert!(off.dot(right).abs() > half.x || off.dot(front).abs() > half.y);
        }
        let from = Vec2::new(house.place.x, 100.);
        let free = town.free(from, Vec2::Y, 300., 2.);
        assert!((60. ..140.).contains(&free), "{free}");
        assert_eq!(town.free(Vec2::splat(20.), Vec2::X, 100., 2.), 100.);
    }
}
