//! Draws the triangles on the processor.
//!
//! First it finds out which triangle is in front at four points of each pixel. Only then it works
//! out colors, once for a pixel inside the figure and once for each triangle at an edge. So
//! hidden surfaces cost little, and edges are smooth.

use crate::math::{Place, V3, chance, v3};
use crate::matter::{Here, around, iris, matter, noise, spot};
use crate::mesh::{Corner, Ground, Mesh};
use crate::pose::{Pose, Stand, places};
use crate::scene::{Eye, Form, Scene, Surface, Use};

/// A figure, ready to be drawn at any size and moment.
pub struct Sculpture {
    scene: Scene,
    mesh: Mesh,
    ground: Option<Ground>,
    /// The way the grain of each part runs.
    grains: Vec<V3>,
    /// Its colors are as on the screen and have some light in them already.
    cast: bool,
    /// The picture it was made from, a square. Sharper than the colors of its corners.
    photo: Vec<[u8; 3]>,
}

/// A corner of a figure without light.
#[derive(Clone, Copy, Debug)]
pub struct Point {
    pub at: V3,
    pub normal: V3,
    /// Linear light, 0 to 1.
    pub color: V3,
    pub second: V3,
    pub gloss: f32,
    pub glow: f32,
    pub surface: Surface,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrandKind {
    Hair,
    /// Soft white or colored feathers without a pattern.
    Down,
    Feather,
    /// The long ones of wings and tails.
    Quill,
}

#[derive(Clone, Copy, Debug)]
pub struct Strand {
    pub root: V3,
    pub tip: V3,
    /// Away from the body, at the root.
    pub normal: V3,
    /// From side to side at its widest.
    pub wide: f32,
    pub color: V3,
    pub tip_color: V3,
    /// The color of its dark middle, and how much of it shows.
    pub second: V3,
    pub dark: f32,
    pub kind: StrandKind,
}

/// What [`Sculpture::posed`] gives.
#[derive(Clone, Debug, Default)]
pub struct Posed {
    pub points: Vec<Point>,
    pub triangles: Vec<[u32; 3]>,
    pub strands: Vec<Strand>,
}

/// What a drawing needs between pictures, kept so that no picture waits for memory.
#[derive(Default)]
pub struct Easel {
    seen: Vec<Seen>,
    spots: Vec<Spot>,
}

#[derive(Clone, Copy)]
struct Seen {
    near: f32,
    triangle: u32,
}

#[derive(Clone, Copy, Default)]
struct Spot {
    x: f32,
    y: f32,
    near: f32,
}

struct View {
    eye: V3,
    right: V3,
    up: V3,
    ahead: V3,
    scale: f32,
    middle: (f32, f32),
}

impl View {
    fn new(scene: &Scene, width: usize, height: usize) -> View {
        let ahead = (scene.target - scene.eye).unit();
        let right = ahead.cross(v3(0.0, 1.0, 0.0)).unit();
        let half = (scene.lens.to_radians() * 0.5).tan();
        View {
            eye: scene.eye,
            right,
            up: right.cross(ahead),
            ahead,
            // In points: there are two for each pixel in both directions.
            scale: height.min(width) as f32 / half,
            middle: (width as f32, height as f32),
        }
    }
    fn spot(&self, at: V3) -> Spot {
        let p = at - self.eye;
        let near = 1.0 / p.dot(self.ahead).max(1e-3);
        Spot {
            x: self.middle.0 + p.dot(self.right) * self.scale * near,
            y: self.middle.1 - p.dot(self.up) * self.scale * near,
            near,
        }
    }

    /// The place that is seen there.
    fn place(&self, x: f32, y: f32, near: f32) -> V3 {
        let across = self.right * ((x - self.middle.0) / self.scale);
        let down = self.up * ((y - self.middle.1) / self.scale);
        self.eye + (self.ahead + across - down) * (1.0 / near.max(1e-3))
    }
}

const NOTHING: u32 = u32::MAX;

impl Sculpture {
    /// The slow part: some tens of milliseconds. `detail` is the number of cells along the
    /// longest side: 96 is enough for 300 pixels, 48 for an icon.
    pub fn new(scene: Scene, detail: usize) -> Sculpture {
        let (mesh, ground) = crate::mesh::build(&scene, detail);
        let grains = (0..scene.parts.len()).map(|p| grain(&scene, p)).collect();
        Sculpture { scene, mesh, ground, grains, cast: false, photo: Vec::new() }
    }

    pub(crate) fn of(scene: Scene, mesh: Mesh, photo: Vec<[u8; 3]>) -> Sculpture {
        Sculpture { scene, mesh, ground: None, grains: Vec::new(), cast: true, photo }
    }

    /// The figure in one pose as plain triangles and strands, in the lengths of its scene and
    /// without any light, for a renderer that works out light itself.
    pub fn posed(&self, pose: &Pose) -> Posed {
        let Stand { places, fluff } = places(&self.scene, pose);
        let point = |c: &Corner| {
            let (mut at, mut normal) = (V3::default(), V3::default());
            for (part, share) in c.pulls {
                let place = &places[part as usize];
                at = at + place.point(c.at + c.rise * fluff) * share;
                normal = normal + place.way(c.normal) * share;
            }
            Point {
                at,
                normal: normal.unit(),
                color: c.color,
                second: c.second,
                gloss: c.gloss,
                glow: c.glow,
                surface: c.surface,
            }
        };
        let corners = &self.mesh.corners;
        // Strands were added after the surface, so the surface is the first corners.
        let bare = self.mesh.strands.iter().map(|s| s.0[0]).min().unwrap_or(corners.len() as u32);
        let strands = self.mesh.strands.iter().map(|([left, right, tip], widest)| {
            let c = &corners[*left as usize];
            let (a, b) = (point(c), point(&corners[*right as usize]));
            let end = point(&corners[*tip as usize]);
            Strand {
                root: a.at.mix(b.at, 0.5),
                tip: end.at,
                normal: a.normal.mix(b.normal, 0.5).unit(),
                wide: (a.at - b.at).length() * widest,
                color: a.color,
                tip_color: end.color,
                second: a.second,
                dark: c.feathers,
                kind: match c.kind {
                    0.0..1.0 => StrandKind::Hair,
                    1.0..2.2 => StrandKind::Down,
                    2.2..2.8 => StrandKind::Feather,
                    _ => StrandKind::Quill,
                },
            }
        });
        Posed {
            points: corners[..bare as usize].iter().map(point).collect(),
            triangles: self
                .mesh
                .triangles
                .iter()
                .filter(|t| t.iter().all(|c| *c < bare))
                .copied()
                .collect(),
            strands: strands.collect(),
        }
    }

    /// How fast it runs, so that its feet don't slide: lengths of its scene in a second.
    pub fn speed(&self) -> f32 {
        self.scene.legs.first().map_or(1.0, |l| l.stride / (l.every * crate::pose::ON_GROUND))
    }

    pub fn triangles(&self) -> usize {
        self.mesh.triangles.len()
    }

    /// What it keeps in memory, in bytes.
    pub fn bytes(&self) -> usize {
        let of = |m: &Mesh| {
            m.corners.capacity() * size_of::<Corner>() + m.triangles.capacity() * 12
        };
        of(&self.mesh) + self.ground.as_ref().map_or(0, |g| of(&g.mesh))
    }

    /// Draws into RGBA with premultiplied alpha. Everything around the figure is see-through.
    pub fn draw(
        &self,
        easel: &mut Easel,
        pixels: &mut [u8],
        width: usize,
        height: usize,
        pose: &Pose,
    ) {
        assert_eq!(pixels.len(), width * height * 4);
        if width == 0 || height == 0 {
            return;
        }
        let view = View::new(&self.scene, width, height);
        let Stand { places, fluff } = places(&self.scene, pose);
        // Small pictures stay on one thread: starting more would cost more than it saves.
        let hands = match width * height * 4 + self.mesh.triangles.len() * 3 {
            0..200_000 => 1,
            _ => std::thread::available_parallelism().map_or(1, |n| n.get().min(8)),
        };
        let first_ground = self.mesh.corners.len();
        let ground = self.ground.as_ref().map_or(&[][..], |g| &g.mesh.corners);
        easel.spots.resize(first_ground + ground.len(), Spot::default());
        let (spots, ground_spots) = easel.spots.split_at_mut(first_ground);
        let share = first_ground.div_ceil(hands).max(1);
        let places = &places[..];
        let place_all = |spots: &mut [Spot], corners: &[Corner]| {
            for (spot, c) in spots.iter_mut().zip(corners) {
                let rest = c.at + c.rise * fluff;
                let (part, most) = c.pulls[0];
                let mut at = places[part as usize].point(rest);
                if most < 0.998 {
                    at = at * most;
                    for (part, share) in &c.pulls[1..] {
                        if *share > 0.002 {
                            at = at + places[*part as usize].point(rest) * *share;
                        }
                    }
                }
                *spot = view.spot(at);
            }
        };
        if hands == 1 {
            place_all(spots, &self.mesh.corners);
        } else {
            std::thread::scope(|scope| {
                for (spots, corners) in
                    spots.chunks_mut(share).zip(self.mesh.corners.chunks(share))
                {
                    scope.spawn(|| place_all(spots, corners));
                }
            });
        }
        for (spot, c) in ground_spots.iter_mut().zip(ground) {
            *spot = view.spot(c.at);
        }
        let own = self.mesh.triangles.len() as u32;
        let first_ground = first_ground as u32;
        easel.seen.clear();
        easel.seen.resize(width * height * 4, Seen { near: 0.0, triangle: NOTHING });
        let shade = Shade {
            picture: self,
            view: &view,
            places,
            spots: &easel.spots,
            own,
            first_ground,
            light: self.scene.light,
            pose,
            fire: self.scene.fire.map(|f| {
                let t = pose.time;
                let light = 0.9 + 0.12 * (t * 13.0).sin() + 0.1 * (t * 7.3 + 1.0).sin();
                (places[f.part].point(f.at), f.size, light)
            }),
        };
        // More strips than hands, as most of the work is in the middle.
        let rows = if hands == 1 { height } else { height.div_ceil(hands * 3) };
        let strips: Vec<_> = pixels
            .chunks_mut(rows * width * 4)
            .zip(easel.seen.chunks_mut(rows * width * 4))
            .enumerate()
            .collect();
        if hands == 1 {
            for (i, (pixels, seen)) in strips {
                shade.strip(pixels, seen, width, i * rows);
            }
        } else {
            let strips = std::sync::Mutex::new(strips);
            std::thread::scope(|scope| {
                for _ in 0..hands {
                    scope.spawn(|| {
                        loop {
                            let next = strips.lock().unwrap().pop();
                            let Some((i, (pixels, seen))) = next else { break };
                            shade.strip(pixels, seen, width, i * rows);
                        }
                    });
                }
            });
        }
        if let (Some(fire), Some((middle, size, _))) = (&self.scene.fire, shade.fire) {
            let spot = view.spot(middle);
            let one = size * view.scale * spot.near;
            burn(pixels, &easel.seen, own, width, (spot.x, spot.y, one), fire.high, pose.time);
        }
    }
}

/// Along the longest shape of a part.
fn grain(scene: &Scene, part: usize) -> V3 {
    let mut best = (0.0, v3(0.0, 0.0, 1.0));
    for s in scene.shapes.iter().filter(|s| s.part == part && s.used == Use::Add) {
        let (long, way) = match s.form {
            Form::Limb { to, thick, .. } | Form::Rod { to, thick, .. } => ((to - s.at).length() + thick, to - s.at),
            Form::Ball { size } | Form::Box { size, .. } => {
                let (x, y, z) = (size.x, size.y, size.z);
                let way = if x >= y && x >= z { s.turn.x } else if y >= z { s.turn.y } else { s.turn.z };
                (size.largest(), way)
            },
            Form::Web { to, .. } => ((to - s.at).length(), to - s.at),
            Form::Ring { wide, .. } => (wide, s.turn.y),
        };
        if long > best.0 && way.length() > 1e-4 {
            best = (long, way.unit());
        }
    }
    best.1
}

/// Color on the screen. Colors are mixed there, like the rest of the window.
fn code(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Strong light gets softer instead of being cut off; then from linear light to the screen's.
fn screen(v: f32) -> f32 {
    let v = v.max(0.0) * 0.62;
    let v = v * (1.0 + v * 0.35) / (1.0 + v);
    // Close to the real curve of a screen, and much faster.
    let root = v.sqrt();
    (1.13 * root - 0.06 * v - 0.03).clamp(0.0, 1.0)
}

/// Marks the points of a strip where a triangle is in front. The strip starts at row `top`.
fn fill(seen: &mut [Seen], width: usize, top: i32, t: [&Spot; 3], triangle: u32) {
    let [a, b, c] = t;
    let h = (seen.len() / (width * 2)) as i32;
    let w = width as i32 * 2;
    let least = |v: f32| (v - 0.5).ceil() as i32;
    let y0 = least(a.y.min(b.y).min(c.y)).max(top);
    let y1 = ((a.y.max(b.y).max(c.y) - 0.5).floor() as i32).min(top + h - 1);
    if y0 > y1 {
        return;
    }
    let area = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
    // Seen from behind, or without a size.
    if area >= -1e-6 || !area.is_finite() {
        return;
    }
    let x0 = least(a.x.min(b.x).min(c.x)).max(0);
    let x1 = ((a.x.max(b.x).max(c.x) - 0.5).floor() as i32).min(w - 1);
    if x0 > x1 {
        return;
    }
    let one = 1.0 / area;
    let edge = |p: &Spot, q: &Spot| {
        let (dx, dy) = (-(q.y - p.y) * one, (q.x - p.x) * one);
        (dx, dy, (x0 as f32 + 0.5 - p.x) * dx + (y0 as f32 + 0.5 - p.y) * dy)
    };
    let (ax, ay, a0) = edge(b, c);
    let (bx, by, b0) = edge(c, a);
    for y in y0..=y1 {
        let down = (y - y0) as f32;
        let (mut wa, mut wb) = (a0 + ay * down, b0 + by * down);
        let y = (y - top) as usize;
        let row = (y / 2) * width * 4 + (y & 1) * 2;
        for x in x0..=x1 {
            let wc = 1.0 - wa - wb;
            if wa >= -1e-5 && wb >= -1e-5 && wc >= -1e-5 {
                let near = wa * a.near + wb * b.near + wc * c.near;
                let s = &mut seen[row + (x as usize / 2) * 4 + (x as usize & 1)];
                if near > s.near {
                    *s = Seen { near, triangle };
                }
            }
            wa += ax;
            wb += bx;
        }
    }
}

struct Shade<'a> {
    picture: &'a Sculpture,
    view: &'a View,
    places: &'a [Place],
    spots: &'a [Spot],
    own: u32,
    first_ground: u32,
    light: V3,
    pose: &'a Pose,
    /// Its middle, its size and how bright it is just now.
    fire: Option<(V3, f32, f32)>,
}

impl Shade<'_> {
    /// Some rows of the picture, from `top` on.
    fn strip(&self, pixels: &mut [u8], seen: &mut [Seen], width: usize, top: usize) {
        let edge = top as i32 * 2;
        for (i, t) in self.picture.mesh.triangles.iter().enumerate() {
            let t = t.map(|c| &self.spots[c as usize]);
            fill(seen, width, edge, t, i as u32);
        }
        if let Some(ground) = &self.picture.ground {
            for (i, t) in ground.mesh.triangles.iter().enumerate() {
                let t = t.map(|c| &self.spots[(c + self.first_ground) as usize]);
                fill(seen, width, edge, t, self.own + i as u32);
            }
        }
        let pixels = pixels.as_chunks_mut::<4>().0;
        for (i, (pixel, four)) in pixels.iter_mut().zip(seen.as_chunks::<4>().0).enumerate() {
            if four.iter().all(|s| s.triangle == NOTHING) {
                *pixel = [0; 4];
                continue;
            }
            let (x, y) = ((i % width) as f32 * 2.0, (top + i / width) as f32 * 2.0);
            let near = four.iter().map(|s| s.near).fold(0.0, f32::max);
            let far = four.iter().map(|s| s.near).fold(f32::MAX, f32::min);
            let ground = |s: &Seen| s.triangle >= self.own;
            // All of it one surface: one color is enough.
            let whole = far > near * 0.985 && four.iter().all(|s| ground(s) == ground(&four[0]));
            let (mut color, mut alpha) = (V3::default(), 0.0);
            if whole {
                (color, alpha) = self.point(four[0].triangle, x + 1.0, y + 1.0);
            } else {
                for (j, s) in four.iter().enumerate() {
                    if s.triangle != NOTHING {
                        let (px, py) = (x + (j & 1) as f32 + 0.5, y + (j >> 1) as f32 + 0.5);
                        let (c, a) = self.point(s.triangle, px, py);
                        color = color + c * 0.25;
                        alpha += a * 0.25;
                    }
                }
            }
            *pixel = [code(color.x), code(color.y), code(color.z), (alpha * 255.0 + 0.5) as u8];
        }
    }

    /// Where the surface faces in this pose.
    fn normal(&self, c: &Corner, ground: bool) -> V3 {
        if ground {
            return c.normal;
        }
        let (part, most) = c.pulls[0];
        let mut normal = self.places[part as usize].way(c.normal);
        if most < 0.998 {
            normal = normal * most;
            for (part, share) in &c.pulls[1..] {
                normal = normal + self.places[*part as usize].way(c.normal) * *share;
            }
        }
        normal
    }

    /// The color for the screen, times its alpha, and the alpha.
    fn point(&self, triangle: u32, x: f32, y: f32) -> (V3, f32) {
        let ground = triangle >= self.own;
        let (mesh, t, first) = if ground {
            let g = &self.picture.ground.as_ref().unwrap().mesh;
            (g, g.triangles[(triangle - self.own) as usize], self.first_ground)
        } else {
            (&self.picture.mesh, self.picture.mesh.triangles[triangle as usize], 0)
        };
        let [a, b, c] = t.map(|i| &self.spots[(i + first) as usize]);
        let [ca, cb, cc] = t.map(|i| &mesh.corners[i as usize]);
        let one = 1.0 / ((b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x));
        let wa = (((b.y - c.y) * (x - b.x) + (c.x - b.x) * (y - b.y)) * one).clamp(-0.5, 1.5);
        let wb = (((c.y - a.y) * (x - c.x) + (a.x - c.x) * (y - c.y)) * one).clamp(-0.5, 1.5);
        let wc = 1.0 - wa - wb;
        let m = |f: fn(&Corner) -> f32| f(ca) * wa + f(cb) * wb + f(cc) * wc;
        let v = |f: fn(&Corner) -> V3| f(ca) * wa + f(cb) * wb + f(cc) * wc;
        let at = self.view.place(x, y, a.near * wa + b.near * wb + c.near * wc);
        let rest = v(|c| c.at);
        let side = |c: &Corner| self.normal(c, ground);
        let mut normal = (side(ca) * wa + side(cb) * wb + side(cc) * wc).unit();
        let mut color = v(|c| c.color).max(V3::default());
        let second = v(|c| c.second).max(V3::default());
        let speckles = m(|c| c.speckles);
        if speckles > 0.01 {
            let fine = if ground { 26.0 } else { 34.0 };
            let (s, c) = self.pose.heading.to_radians().sin_cos();
            let rest = if ground { rest + v3(s, 0.0, c) * self.pose.way } else { rest };
            let n = noise(rest * fine) * 0.65 + noise(rest * (fine * 2.3)) * 0.35;
            color = color.mix(second, ((n - 0.5) * 3.0 + 0.3).clamp(0.0, 1.0) * speckles * if ground { 0.45 } else { 1.0 });
            if ground {
                // Grains, a few of them dark or bright, and low ripples from the last wave.
                let grain = chance(
                    ((rest.x * 210.0).floor() as i32 as u32).wrapping_mul(73_856_093)
                        ^ ((rest.z * 210.0).floor() as i32 as u32).wrapping_mul(19_349_663),
                );
                let ripple = ((rest.x * 0.5 + rest.z) * 27.0 + n * 5.0).sin();
                let bright = 0.9 + 0.2 * grain + if grain > 0.97 { 0.25 } else { 0.0 }
                    - if grain < 0.03 { 0.3 } else { 0.0 };
                color = color * (bright + ripple * 0.035);
                normal = (normal + v3(0.25, 0.0, 0.5) * (ripple * 0.12)).unit();
            }
        }
        let feathers = m(|c| c.feathers);
        if feathers > 0.01 && ca.kind < 1.0 && ca.plume < 0.002 {
            let (shade, tilt) = self.feather(rest);
            color = color.mix(second, shade * feathers);
            normal = (normal + v3(0.0, 0.25, -1.0) * (tilt * feathers * 0.3)).unit();
        }
        if ca.kind > 1.5 {
            color = plumage(2.0 / (self.view.scale * (a.near * wa + b.near * wb + c.near * wc).max(1e-3)), &mut normal, color, second, feathers, m(|c| c.blade.0), m(|c| c.blade.1), ca);
        } else if m(|c| c.panels) > 0.5 {
            let (dark, seam, tilt) = panel(v(|c| c.normal).unit());
            color = color.mix(second, dark) * (1.0 - 0.72 * seam);
            normal = (normal + tilt).unit();
        }
        if self.picture.cast {
            if second.z > 0.01 {
                color = color.mix(self.photo(second.x, second.y), second.z);
            }
            let light = self.pose.light;
            let bright = (light.x + light.y + light.z) / 5.7;
            let side = (normal.dot(self.light) * 0.5 + 0.5).clamp(0.0, 1.0);
            let edge = 1.0 - normal.dot((self.view.eye - at).unit()).clamp(0.0, 1.0);
            let much = (0.72 + 0.42 * side * side) * (0.55 + 0.45 * bright);
            let rim = V3::all(edge * edge * edge * 0.14 * side);
            return ((color * much + rim).min(V3::all(1.0)), 1.0);
        }
        let (open, lit) = (m(|c| c.open).clamp(0.0, 1.0), m(|c| c.lit).clamp(0.0, 1.0));
        let gloss = m(|c| c.gloss).clamp(0.0, 1.0);
        let glow = m(|c| c.glow).clamp(0.0, 1.0);
        let to_eye = (self.view.eye - at).unit();
        let part = ca.pulls[0].0 as usize;
        let surface = if wb > wa && wb > wc { cb.surface } else if wc > wa { cc.surface } else { ca.surface };
        // How wide a pixel is on the figure.
        let wide = 2.0 / (self.view.scale * (a.near * wa + b.near * wb + c.near * wc).max(1e-3));
        let sky = self.pose.sky;
        let sun = self.pose.light;
        let below = match &self.picture.scene.ground {
            Some((c, _)) => self.picture.scene.colors[*c].light.each(sun) * 0.32,
            None => sky * 0.45,
        };
        if let (false, Surface::Eye, Some(Eye::Ball { side, up, color, pupil, size })) =
            (ground, surface, self.picture.scene.parts[part].eye)
        {
            let of = &self.picture.scene.colors[color];
            let out = self.eyeball(part, rest, to_eye, (side, up), of.light, pupil, size, wide, open);
            return (v3(screen(out.x), screen(out.y), screen(out.z)), 1.0);
        }
        let here = Here { at: rest, grain: self.picture.grains.get(part).copied().unwrap_or(v3(0.0, 0.0, 1.0)), wide, edge: m(|c| c.edge), open };
        let on_surface = !ground && ca.kind < 1.5;
        let made = matter(if on_surface { surface } else { Surface::Plain }, color, gloss, &here);
        if on_surface && made.lean != V3::default() {
            let lean = made.lean;
            let flat = v(|c| c.normal).unit();
            normal = (normal + self.places[part].way(lean - flat * lean.dot(flat))).unit();
        }
        let color = made.color;
        let facing = normal.dot(self.light);
        // Soft things let light around their edges.
        let wrap = match () {
            _ if ground => 0.0,
            _ if surface == Surface::Plain || !on_surface => 0.28,
            _ => 0.06 + 0.4 * made.through,
        };
        let direct = ((facing + wrap) / (1.0 + wrap)).max(0.0) * lit;
        let soft = below.mix(sky, normal.y * 0.5 + 0.5) * open;
        // Light that came through the surface makes the edge of a shadow warmer.
        let warm = v3(1.0, 0.78, 0.62).mix(V3::all(1.0), (direct * 2.2).min(1.0));
        let warm = if made.through > 0.5 { warm.each(warm) } else { warm };
        let mut out = color.each(sun.each(warm) * direct + soft);
        let edge = 1.0 - normal.dot(to_eye).clamp(0.0, 1.0);
        let edge2 = edge * edge;
        if !ground {
            let rim = if surface == Surface::Plain || !on_surface { 0.28 } else { 0.06 };
            out = out + sky * (edge2 * edge * rim * open);
            out = out + (color + V3::all(0.06)).each(sky + sun * lit) * (edge2 * made.fuzz * 0.6 * open);
        }
        if made.shine.largest() > 0.001 {
            let mirror = normal * (2.0 * normal.dot(to_eye)) - to_eye;
            let fifth = edge2 * edge2 * edge;
            let back = |rough: f32, shine: V3| {
                let most = V3::all((1.0 - rough).max(shine.largest()));
                let f = shine + (most - shine) * fifth;
                // What lies in a fold reflects the fold and not the sky.
                let free = (open * open * 1.15).min(1.0);
                let seen = around(mirror, rough, sky, below, self.light, sun * lit.max(0.3));
                f.each(seen * free + sun * (spot(normal, self.light, to_eye, rough) * lit))
            };
            out = out + back(made.rough, made.shine);
            if made.coat > 0.01 {
                out = out * (1.0 - 0.05 * made.coat) + back(0.08, V3::all(0.04)) * made.coat;
            }
        }
        out = out + color * (glow * 1.5);
        if let Some((middle, size, light)) = self.fire {
            // Flames light what burns from all around, and the ground below it.
            let far = (at - middle).length() / size;
            let much = if ground { 2.6 / (1.0 + far * far) } else { 0.16 + 1.5 * edge2 };
            out = out + color.each(v3(1.9, 0.62, 0.12)) * (light * much);
        }
        let alpha = match &self.picture.ground {
            Some(g) if ground => {
                let r = (at.x * at.x + at.z * at.z).sqrt() / g.radius;
                let r = ((1.0 - r) * 2.2).clamp(0.0, 1.0);
                r * r * (3.0 - 2.0 * r)
            },
            _ => 1.0,
        };
        (v3(screen(out.x), screen(out.y), screen(out.z)) * alpha, alpha)
    }

    /// An eye: an iris deep behind a wet, clear dome that shows the sky and a window.
    #[allow(clippy::too_many_arguments)]
    fn eyeball(
        &self,
        part: usize,
        rest: V3,
        to_eye: V3,
        (side, up): (V3, V3),
        color: V3,
        pupil: f32,
        size: f32,
        wide: f32,
        open: f32,
    ) -> V3 {
        let place = &self.places[part];
        let out = side.cross(up);
        let n = (rest - self.picture.scene.parts[part].joint).unit();
        let own = |w: V3| v3(w.dot(side), w.dot(up), w.dot(out));
        let normal = place.way(n).unit();
        let eye = own(place.back(to_eye).unit());
        let light = own(place.back(self.light).unit());
        let (sky, sun) = (self.pose.sky, self.pose.light);
        let inner = iris(own(n), eye, light, color, pupil, wide / size);
        // The upper lid and its feathers keep light from the top of the eye.
        let shaded = 1.0 - 0.55 * crate::math::smooth(0.1, 0.75, normal.y);
        let mut seen = inner.each(sky * 0.9 + sun * 0.75) * (shaded * (0.5 + 0.5 * open));
        let edge = 1.0 - normal.dot(to_eye).clamp(0.0, 1.0);
        let back = 0.035 + 0.5 * edge * edge * edge * edge;
        let mirror = normal * (2.0 * normal.dot(to_eye)) - to_eye;
        // Above the eye its own lid is reflected, not the sky.
        let lid = 1.0 - 0.8 * crate::math::smooth(0.35, 0.8, mirror.y);
        let dim = around(mirror, 0.06, sky, sky * 0.35, v3(0.0, -1.0, 0.0), V3::default());
        seen = seen + dim * (back * lid * (0.3 + 0.7 * open));
        // A window in every eye, wherever it turns. Without it, eyes look dead.
        let (right, top) = (self.view.right, self.view.up);
        let at = |x: f32, y: f32| (to_eye + right * x + top * y).unit();
        let big = at(-0.24, 0.13);
        let (across, high) = (right, big.cross(right).unit());
        let (u, w) = ((normal.dot(across) - big.dot(across)) / 0.14, (normal.dot(high) - big.dot(high)) / 0.17);
        let soft = (wide / size * 3.0).clamp(0.05, 0.6);
        let round = (u.abs().powi(4) + w.abs().powi(4)).powf(0.25);
        let window = crate::math::smooth(1.0 + soft, 1.0 - soft, round);
        let small = crate::math::smooth(0.992, 0.998, normal.dot(at(0.40, -0.40)));
        seen + sky.mix(sun, 0.4) * (window * 7.0 + small * 0.5)
    }

    fn photo(&self, x: f32, y: f32) -> V3 {
        let side = self.picture.photo.len().isqrt();
        let last = side as f32 - 1.0;
        let (x, y) = ((x * side as f32 - 0.5).clamp(0.0, last), (y * side as f32 - 0.5).clamp(0.0, last));
        let at = |x: usize, y: usize| {
            let p = self.picture.photo[y.min(side - 1) * side + x.min(side - 1)];
            v3(p[0] as f32, p[1] as f32, p[2] as f32) * (1.0 / 255.0)
        };
        let (i, j) = (x as usize, y as usize);
        let (u, v) = (x - i as f32, y - j as f32);
        at(i, j).mix(at(i + 1, j), u).mix(at(i, j + 1).mix(at(i + 1, j + 1), u), v)
    }

    /// Rows of overlapping feathers that run to the back. How dark, and how the tip stands up.
    fn feather(&self, p: V3) -> (f32, f32) {
        let (middle, size) = self.picture.scene.feathers;
        let p = p - middle;
        let along = -p.z / size;
        let around = p.x.atan2(p.y) * (middle.y.max(size * 2.0) * 0.5 / size) * 1.6;
        let mut best = (0.3, 0.0);
        // A feather nearer to the head covers the one behind it.
        for back in [1, 0] {
            let row = along.floor() - back as f32;
            let shift = if (row as i32) & 1 == 0 { 0.0 } else { 0.5 };
            let column = (around + shift).floor();
            let u = around + shift - column - 0.5;
            let odd = chance((row as i32 as u32).wrapping_mul(7919) ^ column as i32 as u32);
            let w = along - row;
            // The tip is round.
            let tip = 1.42 + 0.12 * odd - 3.0 * u * u;
            if w < tip {
                let to_edge = tip - w;
                let pale = (1.0 - to_edge / 0.2).clamp(0.0, 1.0);
                let shaft = (1.0 - u.abs() / 0.07).clamp(0.0, 1.0) * 0.45;
                let dark = (0.45 + 0.4 * odd + shaft) * (1.0 - pale);
                best = (dark.min(1.0), 0.5 - pale);
                break;
            }
        }
        best
    }
}

/// Flames behind and in front of the figure, over everything else.
#[allow(clippy::too_many_arguments)]
fn burn(
    pixels: &mut [u8],
    seen: &[Seen],
    own: u32,
    width: usize,
    (mx, my, one): (f32, f32, f32),
    high: f32,
    time: f32,
) {
    let embers: Vec<_> = crate::fire::embers(high, time).collect();
    for (i, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = ((i % width) as f32 * 2.0 + 1.0 - mx) / one;
        let y = (my - (i / width) as f32 * 2.0 - 1.0) / one;
        if x.abs() > 2.0 || y < -1.8 || y > high * 1.06 {
            continue;
        }
        let figure = seen[i * 4..i * 4 + 4].iter().filter(|s| s.triangle < own).count() as f32 / 4.0;
        let under = pixel.map(|v| v as f32 / 255.0);
        let mut out = under;
        // Lays one layer over what is there, where `share` of the pixel is free.
        let lay = |out: &mut [f32; 4], heat: f32, share: f32| {
            let (color, cover) = crate::fire::glow(heat);
            let a = cover * share;
            for (o, c) in out.iter_mut().zip([color.x, color.y, color.z]) {
                *o = *o * (1.0 - a) + screen(c) * a;
            }
            out[3] = out[3] * (1.0 - a) + a;
        };
        if figure < 1.0 {
            lay(&mut out, crate::fire::heat(x, y, high, time, false), 1.0 - figure);
        }
        lay(&mut out, crate::fire::heat(x, y, high, time, true), 1.0);
        for (ex, ey, size, hot) in &embers {
            let far = ((x - ex).powi(2) + ((y - ey) * 0.7).powi(2)).sqrt();
            let bright = hot * (1.0 - far / (size * 2.6)).max(0.0).powi(2);
            for (o, c) in out.iter_mut().zip([1.0, 0.62, 0.22, 0.8]) {
                *o = (*o + c * bright * 1.9).min(1.0);
            }
        }
        *pixel = out.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
    }
}

/// A football: 12 five-sided and 20 six-sided panels. How dark, how close to a seam, and how
/// the leather bends into the seam.
fn panel(n: V3) -> (f32, f32, V3) {
    const G: f32 = 1.618_034;
    let mut best = [(f32::MIN, V3::default(), false); 2];
    let mut try_one = |way: V3, five: bool| {
        // Six-sided panels are larger, so their middle counts a little less.
        let d = n.dot(way.unit()) + if five { 0.0 } else { -0.0155 };
        if d > best[0].0 {
            best[1] = best[0];
            best[0] = (d, way.unit(), five);
        } else if d > best[1].0 {
            best[1] = (d, way.unit(), five);
        }
    };
    for a in [-1.0, 1.0] {
        for b in [-1.0, 1.0] {
            for p in [v3(0.0, a, b * G), v3(a, b * G, 0.0), v3(b * G, 0.0, a)] {
                try_one(p, true);
            }
            for p in [v3(0.0, a / G, b * G), v3(a / G, b * G, 0.0), v3(b * G, 0.0, a / G)] {
                // The corners of the solid whose sides are the other way round.
                try_one(v3(p.z, p.y, p.x), false);
            }
            for c in [-1.0, 1.0] {
                try_one(v3(a, b, c), false);
            }
        }
    }
    let apart = (best[1].1 - best[0].1).length().max(0.1);
    let edge = (best[0].0 - best[1].0) / apart;
    let seam = (1.0 - edge / 0.016).clamp(0.0, 1.0);
    let bend = (1.0 - edge / 0.07).clamp(0.0, 1.0);
    (best[0].2 as u8 as f32, seam, (best[1].1 - best[0].1) * (bend * bend * 0.55))
}

/// One feather: a shaft, barbs that run to its edges, a dark middle and a pale edge.
#[allow(clippy::too_many_arguments)]
fn plumage(wide: f32, normal: &mut V3, color: V3, second: V3, dark: f32, u: f32, v: f32, c: &Corner) -> V3 {
    let tone = c.tone;
    let fine = 1.0 - crate::math::smooth(0.02, 0.06, wide / c.long.max(0.01));
    if c.kind < 2.2 {
        // Loose barbs, each a little different, that part towards the tip.
        let way = v * 30.0 + u.abs() * 7.0 + tone * 50.0;
        let barb = if fine > 0.0 { noise(v3(way, u * 2.0, tone * 90.0)) - 0.5 } else { 0.0 };
        let gap = crate::math::smooth(0.5, 1.0, u.abs() * 0.5 + v * 0.5);
        *normal = (*normal + V3::all(barb * 0.32 * fine)).unit();
        let color = color * (1.0 + barb * (0.10 + 0.22 * gap) * fine);
        // Down: soft, a little darker between the blades.
        return color * ((0.93 + 0.1 * tone) * (0.74 + 0.28 * (v * 1.7).min(1.0)));
    }
    // How far from the outline, which closes towards the tip.
    let wide = (1.0 - ((v - 0.62).max(0.0) / 0.38).powi(3)).max(0.0);
    let edge = (wide - u.abs() * wide.max(0.3)).clamp(0.0, 1.0).min((1.0 - v) * 2.6);
    let barb = ((v * 2.0 + u.abs() * 0.9) * if c.kind > 2.8 { 60.0 } else { 15.0 } + tone * 9.0).sin();
    let shaft = (1.0 - u.abs() / 0.09).clamp(0.0, 1.0) * (1.0 - v * 0.7);
    let pale = 1.0 - ((edge - 0.07) / 0.2).clamp(0.0, 1.0);
    let middle = (dark * (0.55 + 0.45 * tone) * (1.0 - pale) + shaft * 0.35 * dark.max(0.25)).min(1.0);
    let bright = 0.9 + 0.14 * tone + barb * 0.025 + pale * 0.1 * dark;
    *normal = (*normal + V3::all(barb * 0.02)).unit();
    // Under the feathers before it, it is darker.
    color.mix(second, middle) * (bright * (0.62 + 0.38 * (v * 2.2).min(1.0)))
}
