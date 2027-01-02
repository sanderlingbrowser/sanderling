//! Lays a flat map over the shape of the land, and lets a figure walk on it.
//!
//! Nothing here loads anything: the caller brings the map the person already sees and the heights.

pub mod elevation;
mod figure;
pub mod find;
mod grow;
mod land;
mod letters;
pub mod materials;
mod paint;
pub mod plan;
pub mod scan;
mod shapes;
pub mod times;
mod town;

pub use figure::Walker;
pub use glam;
pub use land::Land;
pub use paint::{Painter, Sheet};
pub(crate) use shapes::Mesh;
pub use town::{House, Town};

use figure::TALL;
use glam::{Mat4, Vec2, Vec3};

/// How long the way down from the map to the ground takes, in seconds.
const FALL: f32 = 5.5;
const WIDE: f32 = 0.95;
/// The eyes of who walks, in metres above the ground.
const EYES: f32 = TALL * 0.90;
const NEAREST: f32 = 1.3;
/// From there one sees the town from above.
const FARTHEST: f32 = 900.;

pub struct Walk {
    pub land: Land,
    pub town: Town,
    pub show_houses: bool,
    /// Whether the figure is drawn. Without it one sees the same through the camera alone.
    pub show_walker: bool,
    /// Whether the ground looks as it is printed, instead of as grass and streets of old times.
    pub keep_print: bool,
    pub walker: Walker,
    /// By how much heights are stretched. 1 is as they are.
    pub relief: f32,
    /// Where the sun stands, 1 long.
    pub sun: Vec3,
    pub time: f32,
    /// The camera's turn and height around the figure, in radians.
    pub yaw: f32,
    pub pitch: f32,
    /// How far the camera is away, in metres.
    pub back: f32,
    /// How far it can be before a house is in the way.
    free: f32,
    /// 0 is the flat map, 1 is on the ground.
    down: f32,
    wanted: bool,
    grown: f32,
    goal: Option<Vec2>,
    middle: Vec2,
    /// Metres from the camera down to the flat map.
    above: f32,
}

fn directions() -> impl Iterator<Item = f32> {
    (0..32).map(|n| n as f32 / 32. * std::f32::consts::TAU)
}

pub struct Camera {
    pub view: Mat4,
    /// The same for places measured from the eye.
    pub around: Mat4,
    pub eye: Vec3,
}

/// What the person asks for in this moment.
#[derive(Clone, Copy, Debug, Default)]
pub struct Wish {
    /// To the right and ahead, as seen on screen.
    pub way: Vec2,
    pub run: bool,
}

impl Walk {
    pub fn new(land: Land, town: Town) -> Self {
        let middle = land.size / 2.;
        Self {
            above: land.size.max_element(),
            walker: Walker {
                place: middle,
                heading: 0.,
                stride: 0.,
                speed: 0.,
            },
            land,
            town,
            show_houses: true,
            show_walker: true,
            keep_print: false,
            relief: 1.,
            sun: Vec3::new(-0.62, 0.60, 0.52).normalize(),
            time: 0.,
            yaw: 0.,
            pitch: 0.10,
            back: 4.4,
            free: 4.4,
            down: 0.,
            wanted: false,
            grown: 0.,
            goal: None,
            middle,
        }
    }

    /// How much a view looks like a street: far to see, with houses on both sides.
    fn street_view(&self, place: Vec2, heading: f32) -> f32 {
        let way = Vec2::new(heading.sin(), -heading.cos());
        let side = Vec2::new(-way.y, way.x);
        let free = self.town.free(place, way, 250., EYES);
        let mut walls = 0;
        for along in [4., 14., 26., 40., 60., 85.] {
            if along < free {
                let at = place + way * along;
                walls += [side, -side]
                    .into_iter()
                    .filter(|&side| self.town.free(at, side, 16., EYES) < 15.)
                    .count();
            }
        }
        // Nobody wants to begin by looking at the water from behind a shed.
        let up = self.land.height(place + way * 120.) - self.land.height(place);
        free / 250. + walls as f32 * 0.25 + (up / 40.).clamp(-0.5, 0.5)
    }

    /// Where a walk best begins, and which way to look: among houses near the middle with a long
    /// view along the street, or else where the land falls away the most.
    pub fn start(&self) -> (Vec2, f32) {
        let size = self.land.size;
        let middle = size / 2.;
        let from_middle = |place: Vec2| ((place - middle) / size).length();
        if self.town.houses.len() >= 40 {
            const SIDE: usize = 64;
            let mut count = [0f32; SIDE * SIDE];
            for house in &self.town.houses {
                let at = (house.place / size * SIDE as f32).clamp(Vec2::ZERO, Vec2::splat(63.));
                count[at.y as usize * SIDE + at.x as usize] += 1.;
            }
            let place = |n: usize| {
                (Vec2::new((n % SIDE) as f32, (n / SIDE) as f32) + 0.5) / SIDE as f32 * size
            };
            let worth = |n: usize| count[n] * (1. - from_middle(place(n)));
            let mut order: Vec<usize> = (0..count.len()).collect();
            order.sort_by(|a, b| worth(*b).total_cmp(&worth(*a)));
            let mut best = (f32::MIN, middle, 0.);
            for &n in order.iter().take(60) {
                let street = self.town.street(place(n)).unwrap_or(place(n));
                let from = self.town.push_out(street, 0.5);
                for heading in directions() {
                    let worth = self.street_view(from, heading);
                    if worth > best.0 {
                        best = (worth, from, heading);
                    }
                }
            }
            return (best.1, best.2);
        }
        let reach = (size.min_element() * 0.12).min(1500.);
        let view = |place: Vec2, heading: f32| {
            let way = Vec2::new(heading.sin(), -heading.cos());
            let here = self.land.height(place);
            let falls =
                [0.15, 0.4, 1.].map(|far| here - self.land.height(place + way * reach * far));
            falls.iter().sum::<f32>() / 3. * (1. - from_middle(place))
        };
        let mut best = (view(middle, 0.) + reach * 0.03, middle, 0.);
        if self.land.height(middle) < 0.5 {
            best.0 = f32::MIN;
        }
        for z in 0..24 {
            for x in 0..24 {
                let place = (Vec2::new(x as f32, z as f32) / 23. * 0.6 + 0.2) * size;
                if self.land.height(place) < 0.5 {
                    continue;
                }
                for heading in directions() {
                    let view = view(place, heading);
                    if view > best.0 {
                        best = (view, place, heading);
                    }
                }
            }
        }
        (best.1, best.2)
    }

    /// Puts the figure on the map, in the next street if there is one.
    pub fn land_at(&mut self, place: Vec2, heading: f32, at_once: bool) {
        let place = place.clamp(Vec2::splat(60.), self.land.size - 60.);
        let place = self.town.street(place).unwrap_or(place);
        self.walker.place = self.town.push_out(place, 0.5);
        self.walker.heading = heading;
        self.walker.speed = 0.;
        self.yaw = heading;
        self.goal = None;
        self.wanted = true;
        if at_once {
            self.down = 1.;
            self.grown = 1.;
        }
    }

    pub fn leave(&mut self, at_once: bool) {
        self.wanted = false;
        self.goal = None;
        if at_once {
            self.down = 0.;
        }
    }

    pub fn walking(&self) -> bool {
        self.wanted
    }

    pub fn go_to(&mut self, place: Vec2) {
        self.goal = Some(place);
    }

    /// Moves the flat map, in parts of the window's height.
    pub fn pan(&mut self, by: Vec2) {
        self.middle = (self.middle - by * self.above * WIDE).clamp(Vec2::ZERO, self.land.size);
    }

    pub fn zoom(&mut self, by: f32) {
        if self.wanted {
            self.back = (self.back * by).clamp(NEAREST, FARTHEST);
            // From higher up one looks down.
            if by > 1. && self.back > 12. {
                let least = (self.back / 12.).ln() * 0.22;
                self.pitch = self.pitch.max(least.min(0.9));
            }
        } else {
            let most = self.land.size.max_element() * 1.6;
            self.above = (self.above * by).clamp(most.min(1500.), most);
        }
    }

    pub fn turn(&mut self, yaw: f32, pitch: f32) {
        self.yaw += yaw;
        self.pitch = (self.pitch + pitch).clamp(-0.45, 1.45);
    }

    pub fn step(&mut self, wish: Wish, seconds: f32) {
        // A slow computer shows fewer pictures, but nobody walks slower for it.
        let steps = (seconds.clamp(0., 0.5) / 0.1).ceil().max(1.);
        for _ in 0..steps as u32 {
            self.step_once(&wish, seconds.clamp(0., 0.5) / steps);
        }
    }

    fn step_once(&mut self, wish: &Wish, seconds: f32) {
        self.time += seconds;
        let to = if self.wanted { 1. } else { 0. };
        let speed = seconds / FALL * if self.wanted { 1. } else { 1.5 };
        self.down += (to - self.down).clamp(-speed, speed);
        let to = if self.wanted && self.show_houses && self.down > 0.35 {
            1.
        } else {
            0.
        };
        self.grown += (to - self.grown).clamp(-seconds, seconds * 0.7);

        let mut way = Vec2::ZERO;
        let mut run = wish.run;
        if self.wanted && self.down > 0.95 {
            if wish.way != Vec2::ZERO {
                self.goal = None;
                let (sin, cos) = self.yaw.sin_cos();
                way = Vec2::new(cos, sin) * wish.way.x + Vec2::new(sin, -cos) * wish.way.y;
                way = way.normalize_or_zero();
            } else if let Some(goal) = self.goal {
                let left = goal - self.walker.place;
                if left.length() < 0.6 {
                    self.goal = None;
                } else {
                    way = left.normalize();
                    run = left.length() > 25.;
                }
            }
        }
        let by = self.walker.step(way, run, seconds);
        self.go(by, seconds);
        // The camera comes around behind whoever walks.
        if way != Vec2::ZERO {
            let off = figure::turn_between(self.yaw, self.walker.heading);
            if off.abs() < 2.4 {
                self.yaw += off * (1. - (-seconds * 1.1).exp());
            }
        }
        let free = self.room_behind();
        // Closer at once, back again slowly.
        let ease = if free < self.free { 14. } else { 3. };
        self.free += (free - self.free) * (1. - (-seconds * ease).exp());
    }

    /// Takes a step, around houses and not into the water.
    fn go(&mut self, by: Vec2, seconds: f32) {
        if by == Vec2::ZERO {
            return;
        }
        let from = self.walker.place;
        let margin = Vec2::splat(20.);
        for by in [by, Vec2::new(by.x, 0.), Vec2::new(0., by.y)] {
            let mut to = (from + by).clamp(margin, self.land.size - margin);
            if self.show_houses {
                to = self.town.push_out(to, 0.45);
            }
            if self.land.height(to) > 0.4 || self.land.height(to) >= self.land.height(from) {
                // Who walks against a wall does not run on the spot.
                let real = to.distance(from) / seconds.max(1e-4);
                self.walker.speed = self.walker.speed.min(real + 0.4);
                self.walker.place = to;
                return;
            }
        }
        self.walker.speed = 0.;
        self.goal = None;
    }

    fn room_behind(&self) -> f32 {
        if !self.show_houses || self.back > 30. {
            return self.back;
        }
        let way = -Vec2::new(self.yaw.sin(), -self.yaw.cos());
        let flat = self.pitch.cos().max(0.2);
        let above = EYES + self.back * self.pitch.sin();
        let free = self
            .town
            .free(self.walker.place, way, self.back * flat + 0.3, above);
        ((free - 0.3) / flat).max(NEAREST).min(self.back)
    }

    /// Still to draw again without a wish, or can it rest?
    pub fn moving(&self) -> bool {
        self.wanted || self.down > 0.
    }

    fn down(&self) -> bool {
        self.down > 0.02
    }

    fn risen(&self) -> f32 {
        smooth(self.down / 0.55)
    }

    fn houses_risen(&self) -> f32 {
        1. - (1. - self.grown).powi(3)
    }

    fn foot(&self) -> Vec3 {
        let place = self.walker.place;
        let high = self.land.height(place) * self.relief * self.risen();
        Vec3::new(place.x, high, place.y)
    }

    pub fn camera(&self, shape: f32) -> Camera {
        let t = smooth(self.down);
        let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
        let yaw = figure::turn_between(0., self.yaw) * smooth(self.down * 1.3 - 0.2);
        let (sin, cos) = yaw.sin_cos();
        let ahead = Vec3::new(sin, 0., -cos);
        let right = Vec3::new(cos, 0., sin);
        // Over the shoulder, so that the figure does not hide the way.
        let near = self.free.min(self.back);
        let beside = (0.16 * near).min(0.62) * smooth(1.2 - near / 30.);
        let head = self.foot() + Vec3::Y * EYES + right * beside;
        let flat = Vec3::new(self.middle.x, 0., self.middle.y);
        let above = self.above / shape.min(1.3) * 1.17;
        let far = mix(above.ln(), near.ln(), t).exp();
        // In the window the place glides to the middle, so that it stays in sight all the way.
        let across = far / above * (1. - smooth(self.down * 1.25));
        let target = head.lerp(flat, across);
        let pitch = mix(
            std::f32::consts::FRAC_PI_2,
            self.pitch,
            // First down between the houses, then behind the figure.
            smooth((self.down - 0.68) / 0.32) * 0.86 + smooth(self.down / 0.68) * 0.14,
        );
        let (up_sin, up_cos) = pitch.sin_cos();
        let way = ahead * up_cos - Vec3::Y * up_sin;
        let up = ahead * up_sin + Vec3::Y * up_cos;
        let mut eye = target - way * far;
        let ground = self.land.height(Vec2::new(eye.x, eye.z)) * self.relief * self.risen();
        eye.y = eye.y.max(ground + 0.35);
        let projection = Mat4::perspective_rh(
            // The same width of view in tall windows.
            if shape < 1. { 1.15 } else { WIDE },
            shape,
            (far * 0.05).clamp(0.2, 50.),
            90_000.,
        );
        Camera {
            view: projection * Mat4::look_to_rh(eye, way, up),
            around: projection * Mat4::look_to_rh(Vec3::ZERO, way, up),
            eye,
        }
    }

    /// What lies under a point of the window, whose corners are 0, 0 and 1, 1.
    pub fn under(&self, point: Vec2, shape: f32) -> Option<Vec2> {
        let camera = self.camera(shape);
        let far = camera.view.inverse().project_point3(Vec3::new(
            point.x * 2. - 1.,
            1. - point.y * 2.,
            0.5,
        ));
        self.land.hit(
            camera.eye,
            (far - camera.eye).normalize(),
            self.relief * self.risen(),
        )
    }

    /// Where a sign over a place is in the window, unless it is out of sight, and how far away.
    pub fn sign(&self, place: Vec2, shape: f32) -> Option<(Vec2, f32)> {
        let camera = self.camera(shape);
        let ground = self.land.height(place) * self.relief * self.risen();
        let at = Vec3::new(place.x, ground + 25. * self.risen(), place.y);
        let spot = camera.view * at.extend(1.);
        if spot.w <= 0. {
            return None;
        }
        let spot = spot.truncate() / spot.w;
        let off = at - camera.eye;
        let far = off.length();
        for n in 1..60 {
            let on = camera.eye + off * n as f32 / 60.;
            if on.y < self.land.height(Vec2::new(on.x, on.z)) * self.relief * self.risen() {
                return None;
            }
        }
        // Behind the houses of this street?
        if self.show_houses && self.back < 30. {
            let (from, way) = (
                Vec2::new(camera.eye.x, camera.eye.z),
                Vec2::new(off.x, off.z),
            );
            let steep = off.y / way.length().max(1.);
            let way = way.normalize_or_zero();
            for house in self.town.near(from + way * 60., 75.) {
                let (right, front) = house.axes();
                for n in 0..30 {
                    let on = from + way * n as f32 * 4.;
                    let to = on - house.place;
                    let half = house.half;
                    if to.dot(right).abs() < half.x
                        && to.dot(front).abs() < half.y
                        && camera.eye.y + steep * n as f32 * 4.
                            < self.land.height(house.place) * self.relief + house.height
                    {
                        return None;
                    }
                }
            }
        }
        let point = Vec2::new(spot.x * 0.5 + 0.5, 0.5 - spot.y * 0.5);
        let inside = point.cmpge(Vec2::ZERO).all() && point.cmple(Vec2::ONE).all();
        inside.then_some((point, far))
    }
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t * (3. - 2. * t)
}
