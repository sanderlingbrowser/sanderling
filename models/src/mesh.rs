//! Triangles of the simple shapes. Which way round a triangle goes does not matter: whoever draws
//! them turns the normals towards the viewer.

use std::f32::consts::{PI, TAU};

pub type Vec3 = [f32; 3];
type Vec2 = [f32; 2];

/// Sides of something round.
const SIDES: usize = 48;
/// Steps of a curve between two of its points.
pub const STEPS: usize = 6;
/// Surfaces that meet at less than this angle look like one that is bent.
const SMOOTH: f32 = 0.82;

#[derive(Default)]
pub struct Mesh {
    /// Place and normal.
    pub vertices: Vec<[f32; 6]>,
    pub triangles: Vec<[u32; 3]>,
    /// How many sides less than `SIDES` something round gets, as a divisor. 0 is 1.
    coarse: usize,
}

pub fn add(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

pub fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub fn scale(a: Vec3, by: f32) -> Vec3 {
    [a[0] * by, a[1] * by, a[2] * by]
}

pub fn dot(a: Vec3, b: Vec3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub fn length(a: Vec3) -> f32 {
    dot(a, a).sqrt()
}

/// Something with the length 1, also for what has no direction.
pub fn unit(a: Vec3) -> Vec3 {
    let size = length(a);
    if size > 1e-9 {
        scale(a, 1. / size)
    } else {
        [0., 1., 0.]
    }
}

fn unit2(a: Vec2) -> Vec2 {
    let size = a[0].hypot(a[1]);
    if size > 1e-9 {
        [a[0] / size, a[1] / size]
    } else {
        [0., 0.]
    }
}

/// A turn by degrees around x, then y, then z.
pub fn turned(point: Vec3, turn: Vec3) -> Vec3 {
    let [mut x, mut y, mut z] = point;
    let (sin, cos) = turn[0].to_radians().sin_cos();
    (y, z) = (y * cos - z * sin, y * sin + z * cos);
    let (sin, cos) = turn[1].to_radians().sin_cos();
    (x, z) = (x * cos + z * sin, z * cos - x * sin);
    let (sin, cos) = turn[2].to_radians().sin_cos();
    (x, y) = (x * cos - y * sin, x * sin + y * cos);
    [x, y, z]
}

/// A smooth curve through the points.
fn curve<const N: usize>(points: &[[f32; N]], is_closed: bool) -> Vec<[f32; N]> {
    let count = points.len();
    if count < 3 {
        return points.to_vec();
    }
    let at = |index: isize| match is_closed {
        true => points[index.rem_euclid(count as isize) as usize],
        false => points[index.clamp(0, count as isize - 1) as usize],
    };
    let spans = if is_closed { count } else { count - 1 };
    let mut line = Vec::with_capacity(spans * STEPS + 1);
    for span in 0..spans as isize {
        let [a, b, c, d] = [at(span - 1), at(span), at(span + 1), at(span + 2)];
        for step in 0..STEPS {
            let t = step as f32 / STEPS as f32;
            line.push(std::array::from_fn(|i| {
                let bend = 2. * a[i] - 5. * b[i] + 4. * c[i] - d[i];
                let twist = 3. * (b[i] - c[i]) + d[i] - a[i];
                b[i] + 0.5 * t * (c[i] - a[i] + t * (bend + t * twist))
            }));
        }
    }
    if !is_closed {
        line.push(points[count - 1]);
    }
    line
}

/// The normals at both ends of each piece of a line: shared where the line only bends a little.
fn line_normals(line: &[Vec2], is_closed: bool) -> Vec<[Vec2; 2]> {
    let pieces = if is_closed {
        line.len()
    } else {
        line.len() - 1
    };
    let flat: Vec<Vec2> = (0..pieces)
        .map(|piece| {
            let (a, b) = (line[piece], line[(piece + 1) % line.len()]);
            unit2([b[1] - a[1], a[0] - b[0]])
        })
        .collect();
    let joined = |own: Vec2, other: Option<&Vec2>| match other {
        Some(other) if own[0] * other[0] + own[1] * other[1] > SMOOTH => {
            unit2([own[0] + other[0], own[1] + other[1]])
        }
        _ => own,
    };
    (0..pieces)
        .map(|piece| {
            let (before, after) = match is_closed {
                true => (
                    Some((piece + pieces - 1) % pieces),
                    Some((piece + 1) % pieces),
                ),
                false => (piece.checked_sub(1), Some(piece + 1)),
            };
            let other = |index: Option<usize>| index.and_then(|index| flat.get(index));
            [
                joined(flat[piece], other(before)),
                joined(flat[piece], other(after)),
            ]
        })
        .collect()
}

impl Mesh {
    /// For a shape that is there this many times, each of which then is small.
    pub fn for_copies(count: u32) -> Self {
        let coarse = match count {
            0..=4 => 1,
            5..=24 => 2,
            25..=80 => 3,
            _ => 4,
        };
        Self {
            coarse,
            ..Self::default()
        }
    }

    fn sides(&self) -> usize {
        SIDES / self.coarse.max(1)
    }

    fn vertex(&mut self, place: Vec3, normal: Vec3) -> u32 {
        let [x, y, z] = place;
        let [a, b, c] = unit(normal);
        self.vertices.push([x, y, z, a, b, c]);
        self.vertices.len() as u32 - 1
    }

    fn quad(&mut self, [a, b, c, d]: [u32; 4]) {
        self.triangles.extend([[a, b, c], [a, c, d]]);
    }

    /// Joins rows of equal length.
    fn rows(&mut self, first: u32, rows: usize, columns: usize) {
        for row in 0..rows.saturating_sub(1) {
            for column in 0..columns - 1 {
                let corner = first + (row * columns + column) as u32;
                let below = corner + columns as u32;
                self.quad([corner, corner + 1, below + 1, below]);
            }
        }
    }

    /// Changes places and normals from `first` on.
    pub fn change(
        &mut self,
        first: usize,
        place: impl Fn(Vec3) -> Vec3,
        normal: impl Fn(Vec3) -> Vec3,
    ) {
        for vertex in &mut self.vertices[first..] {
            let [x, y, z, a, b, c] = *vertex;
            let [x, y, z] = place([x, y, z]);
            let [a, b, c] = unit(normal([a, b, c]));
            *vertex = [x, y, z, a, b, c];
        }
    }

    /// Turns a line around the y axis. With a wall it is hollow, else it is filled to the axis.
    pub fn turned(&mut self, profile: &[Vec2], is_curved: bool, wall: Option<f32>, cut: f32) {
        let mut line = match is_curved {
            true => curve(profile, false),
            false => profile.to_vec(),
        };
        line.iter_mut()
            .for_each(|point| point[0] = point[0].max(0.));
        let inside: Vec<Vec2> = match wall {
            Some(wall) => offset(&line, wall),
            None => line.iter().map(|point| [0., point[1]]).collect(),
        };
        let last = line.len() - 1;
        self.sweep(&line, cut);
        if wall.is_some() {
            self.sweep(&inside, cut);
        }
        self.sweep(&[line[0], inside[0]], cut);
        self.sweep(&[line[last], inside[last]], cut);
        if cut <= 0. {
            return;
        }
        // Where it is cut open.
        for angle in [cut / 2., 360. - cut / 2.] {
            let (sin, cos) = angle.to_radians().sin_cos();
            let normal = [cos, 0., -sin];
            let first = self.vertices.len() as u32;
            for (a, b) in line.iter().zip(&inside) {
                for [r, y] in [*a, *b] {
                    self.vertex([r * sin, y, r * cos], normal);
                }
            }
            self.rows(first, line.len(), 2);
        }
    }

    fn sweep(&mut self, line: &[Vec2], cut: f32) {
        let normals = line_normals(line, false);
        let round = 360. - cut;
        let sides = ((self.sides() as f32 * round / 360.).ceil() as usize).max(3);
        for (piece, [start, end]) in line.windows(2).zip(normals) {
            if piece[0] == piece[1] || piece.iter().all(|point| point[0] < 1e-6) {
                continue;
            }
            let first = self.vertices.len() as u32;
            for (point, normal) in [(piece[0], start), (piece[1], end)] {
                for side in 0..=sides {
                    let angle = cut / 2. + round * side as f32 / sides as f32;
                    let (sin, cos) = angle.to_radians().sin_cos();
                    self.vertex(
                        [point[0] * sin, point[1], point[0] * cos],
                        [normal[0] * sin, normal[1], normal[0] * cos],
                    );
                }
            }
            self.rows(first, 2, sides + 1);
        }
    }

    pub fn ball(&mut self, size: Vec3, wall: Option<f32>, cut: f32) {
        let first = self.vertices.len();
        let arcs = self.sides() / 2;
        let profile: Vec<Vec2> = (0..=arcs)
            .map(|step| {
                let (sin, cos) = (PI * step as f32 / arcs as f32).sin_cos();
                [sin, cos]
            })
            .collect();
        let smallest = size[0].min(size[1]).min(size[2]);
        self.turned(&profile, false, wall.map(|wall| wall / smallest), cut);
        let [a, b, c] = size;
        self.change(
            first,
            |[x, y, z]| [x * a, y * b, z * c],
            |[x, y, z]| [x / a, y / b, z / c],
        );
    }

    /// A tube along points, with round ends. The radius goes evenly from one to the other.
    pub fn tube(&mut self, points: &[Vec3], radii: [f32; 2], is_closed: bool, ends: Ends) {
        let mut line = curve(points, is_closed);
        line.dedup_by(|a, b| length(sub(*a, *b)) < 1e-6);
        if line.len() < 2 {
            return;
        }
        if is_closed {
            line.push(line[0]);
        }
        let count = line.len();
        let direction = |index: usize| {
            let (before, after) = match is_closed && (index == 0 || index == count - 1) {
                true => (count - 2, 1),
                false => (index.saturating_sub(1), (index + 1).min(count - 1)),
            };
            unit(sub(line[after], line[before]))
        };
        let along = direction(0);
        let other = if along[1].abs() < 0.9 {
            [0., 1., 0.]
        } else {
            [1., 0., 0.]
        };
        let mut side = unit(cross(along, other));
        // Each ring: its middle, its radius, how much its normals point along the tube, and its axes.
        let mut rings: Vec<(Vec3, f32, f32, Vec3, Vec3)> = Vec::new();
        for (index, point) in line.iter().enumerate() {
            let along = direction(index);
            // The same side as before, as far as it still is at a right angle.
            side = unit(sub(side, scale(along, dot(side, along))));
            let part = index as f32 / (count - 1) as f32;
            rings.push((
                *point,
                radii[0] + (radii[1] - radii[0]) * part,
                0.,
                along,
                side,
            ));
        }
        if is_closed {
            // The last ring has to meet the first, although the sides have wandered.
            let (along, start) = (rings[0].3, rings[0].4);
            let up = cross(along, start);
            let wandered = dot(side, up).atan2(dot(side, start));
            for (index, ring) in rings.iter_mut().enumerate() {
                let (sin, cos) = (-wandered * index as f32 / (count - 1) as f32).sin_cos();
                ring.4 = add(scale(ring.4, cos), scale(cross(ring.3, ring.4), sin));
            }
        } else if ends == Ends::Round {
            let cap = |ring: (Vec3, f32, f32, Vec3, Vec3), sign: f32| {
                let (middle, radius, _, along, side) = ring;
                (1..=4).map(move |step| {
                    let (sin, cos) = (PI / 2. * step as f32 / 4.).sin_cos();
                    let middle = add(middle, scale(along, sign * radius * sin));
                    (
                        middle,
                        radius * cos,
                        sign * sin / cos.max(1e-3),
                        along,
                        side,
                    )
                })
            };
            let start: Vec<_> = cap(rings[0], -1.).collect();
            let end: Vec<_> = cap(rings[count - 1], 1.).collect();
            rings = start.into_iter().rev().chain(rings).chain(end).collect();
        }
        let first = self.vertices.len() as u32;
        let sides = (self.sides() / if ends == Ends::Flat { 2 } else { 3 }).max(6);
        for &(middle, radius, lean, along, side) in &rings {
            let up = cross(along, side);
            for step in 0..=sides {
                let (sin, cos) = (TAU * step as f32 / sides as f32).sin_cos();
                let out = add(scale(side, cos), scale(up, sin));
                let normal = add(out, scale(along, lean));
                self.vertex(add(middle, scale(out, radius)), normal);
            }
        }
        self.rows(first, rings.len(), sides + 1);
        if ends == Ends::Flat {
            for (ring, normal) in [(rings[0], -1.), (rings[rings.len() - 1], 1.)] {
                let (middle, radius, _, along, side) = ring;
                let up = cross(along, side);
                let normal = scale(along, normal);
                let center = self.vertex(middle, normal);
                for step in 0..=sides {
                    let (sin, cos) = (TAU * step as f32 / sides as f32).sin_cos();
                    let out = add(scale(side, cos), scale(up, sin));
                    let corner = self.vertex(add(middle, scale(out, radius)), normal);
                    if step > 0 {
                        self.triangles.push([center, corner - 1, corner]);
                    }
                }
            }
        }
    }

    pub fn coil(&mut self, radius: f32, thickness: f32, height: f32, turns: f32) {
        let steps = (turns * 16.).ceil().max(2.) as usize;
        let points: Vec<Vec3> = (0..=steps)
            .map(|step| {
                let part = step as f32 / steps as f32;
                let (sin, cos) = (TAU * turns * part).sin_cos();
                [radius * sin, height * (part - 0.5), radius * cos]
            })
            .collect();
        // Enough points already, so it only gets its rings here.
        self.tube(&points, [thickness; 2], false, Ends::Round);
    }

    pub fn cuboid(&mut self, size: Vec3, round: f32) {
        let half = scale(size, 0.5);
        let round = round.clamp(0., half[0].min(half[1]).min(half[2]));
        let corner: &[f32] = if round > 0. {
            &[0., 0.15, 0.4, 0.7, 1.]
        } else {
            &[1.]
        };
        // Along an edge: the steps of one corner, then those of the other.
        let line = |half: f32| -> Vec<f32> {
            let start = corner.iter().map(|step| -half + round * step);
            let end = corner.iter().rev().map(|step| half - round * step);
            match round > 0. {
                true => start.chain(end).collect(),
                false => vec![-half, half],
            }
        };
        for axis in 0..3 {
            let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
            let (us, vs) = (line(half[u]), line(half[v]));
            for sign in [-1., 1.] {
                let first = self.vertices.len() as u32;
                for a in &us {
                    for b in &vs {
                        let mut place = [0.; 3];
                        (place[axis], place[u], place[v]) = (sign * half[axis], *a, *b);
                        let mut flat = [0.; 3];
                        flat[axis] = sign;
                        if round <= 0. {
                            self.vertex(place, flat);
                            continue;
                        }
                        let inner: Vec3 = std::array::from_fn(|i| {
                            place[i].clamp(round - half[i], (half[i] - round).max(round - half[i]))
                        });
                        let normal = unit(sub(place, inner));
                        self.vertex(add(inner, scale(normal, round)), normal);
                    }
                }
                self.rows(first, us.len(), vs.len());
            }
        }
    }

    /// Something with this border in x and y, and even thickness in z. Returns false if the border
    /// crosses itself.
    pub fn flat(&mut self, outline: &[Vec2], is_curved: bool, depth: f32) -> bool {
        let mut line = if is_curved {
            curve(outline, true)
        } else {
            outline.to_vec()
        };
        line.dedup();
        if line.first() == line.last() {
            line.pop();
        }
        let Some(triangles) = fill(&line) else {
            return false;
        };
        for z in [-depth / 2., depth / 2.] {
            let first = self.vertices.len() as u32;
            for [x, y] in &line {
                self.vertex([*x, *y, z], [0., 0., z]);
            }
            let moved = triangles
                .iter()
                .map(|corners| corners.map(|corner| first + corner));
            self.triangles.extend(moved);
        }
        for (piece, ends) in line_normals(&line, true).into_iter().enumerate() {
            let first = self.vertices.len() as u32;
            for (end, normal) in ends.into_iter().enumerate() {
                let [x, y] = line[(piece + end) % line.len()];
                for z in [-depth / 2., depth / 2.] {
                    self.vertex([x, y, z], [normal[0], normal[1], 0.]);
                }
            }
            self.rows(first, 2, 2);
        }
        true
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Ends {
    Round,
    Flat,
}

/// The line moved inwards, which is towards the axis for a line that goes up or down.
fn offset(line: &[Vec2], by: f32) -> Vec<Vec2> {
    let normals: Vec<Vec2> = (line.windows(2))
        .map(|piece| unit2([piece[1][1] - piece[0][1], piece[0][0] - piece[1][0]]))
        .collect();
    let outwards: f32 = (line.windows(2).zip(&normals))
        .map(|(piece, normal)| {
            let long = (piece[1][0] - piece[0][0]).hypot(piece[1][1] - piece[0][1]);
            normal[0] * long
        })
        .sum();
    let by = if outwards < 0. { -by } else { by };
    (line.iter().enumerate())
        .map(|(index, point)| {
            let after = normals
                .get(index)
                .or(normals.last())
                .copied()
                .unwrap_or_default();
            let before = match index {
                0 => after,
                _ => normals[index - 1],
            };
            let middle = unit2([before[0] + after[0], before[1] + after[1]]);
            // Longer in a corner, so that the wall keeps its thickness. Not without end.
            let lean = (middle[0] * after[0] + middle[1] * after[1]).max(0.5);
            let r = point[0] - middle[0] * by / lean;
            // What ends at the axis also does so inside.
            let r = if point[0] < 1e-6 { 0. } else { r.max(0.) };
            [r, point[1] - middle[1] * by / lean]
        })
        .collect()
}

/// Cuts ears off the shape until nothing is left.
fn fill(line: &[Vec2]) -> Option<Vec<[u32; 3]>> {
    if line.len() < 3 {
        return None;
    }
    let side =
        |a: Vec2, b: Vec2, c: Vec2| (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    let area: f32 = (0..line.len())
        .map(|index| {
            let (a, b) = (line[index], line[(index + 1) % line.len()]);
            a[0] * b[1] - a[1] * b[0]
        })
        .sum();
    let mut left: Vec<u32> = (0..line.len() as u32).collect();
    if area < 0. {
        left.reverse();
    }
    let at = |index: u32| line[index as usize];
    let mut triangles = Vec::with_capacity(line.len() - 2);
    while left.len() > 3 {
        let count = left.len();
        let ear = (0..count).find(|&index| {
            let corners = [
                left[(index + count - 1) % count],
                left[index],
                left[(index + 1) % count],
            ];
            let [a, b, c] = corners.map(at);
            let turn = side(a, b, c);
            if turn < 0. {
                return false;
            }
            // Three in a line are no obstacle.
            turn < 1e-12
                || !left.iter().any(|&other| {
                    let point = at(other);
                    !corners.contains(&other)
                        && ![a, b, c].contains(&point)
                        && side(a, b, point) >= 0.
                        && side(b, c, point) >= 0.
                        && side(c, a, point) >= 0.
                })
        })?;
        triangles.push([
            left[(ear + count - 1) % count],
            left[ear],
            left[(ear + 1) % count],
        ]);
        left.remove(ear);
    }
    triangles.push([left[0], left[1], left[2]]);
    Some(triangles)
}
