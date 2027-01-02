//! Where each part is at one moment.

use crate::math::{Place, V3, chance, smooth, v3};
use crate::scene::{Act, Axis, Channel, Eye, Leg, Move, Part, Scene};

/// What the browser tells a figure for one picture.
#[derive(Clone, Debug)]
pub struct Pose {
    /// Seconds. Start anywhere, but don't jump.
    pub time: f32,
    /// What it does, and how much of each. Mix two of them to go from one to the other.
    pub acts: [f32; Act::COUNT],
    /// How lively everything is: 0 stands still, 0.5 is as written, 1 is twice as much.
    pub energy: f32,
    /// What it looks at: left and right, down and up, each from -1 to 1, as seen in the picture.
    pub look: (f32, f32),
    /// Turns the whole figure, in degrees. 90 faces to the right.
    pub heading: f32,
    /// How far it has run. Moves the ground under its feet.
    pub way: f32,
    /// Color and strength of the main light and of the sky, in linear light.
    pub light: V3,
    pub sky: V3,
}

impl Default for Pose {
    fn default() -> Pose {
        Pose {
            time: 0.0,
            acts: Pose::only(Act::Rest),
            energy: 0.5,
            look: (0.0, 0.0),
            heading: 0.0,
            way: 0.0,
            light: v3(2.1, 1.95, 1.7),
            sky: v3(0.62, 0.74, 0.92),
        }
    }
}

impl Pose {
    pub fn only(act: Act) -> [f32; Act::COUNT] {
        let mut acts = [0.0; Act::COUNT];
        acts[act as usize] = 1.0;
        acts
    }

    pub fn doing(act: Act, time: f32) -> Pose {
        Pose::default().turning(act, act, 1.0).at(time)
    }

    pub fn at(mut self, time: f32) -> Pose {
        self.time = time;
        self
    }

    /// On its way from one act to another.
    pub fn turning(mut self, from: Act, to: Act, share: f32) -> Pose {
        self.acts = [0.0; Act::COUNT];
        self.acts[from as usize] += 1.0 - share;
        self.acts[to as usize] += share;
        self
    }
}

fn along(axis: Axis, by: f32) -> V3 {
    match axis {
        Axis::X => v3(by, 0.0, 0.0),
        Axis::Y => v3(0.0, by, 0.0),
        Axis::Z => v3(0.0, 0.0, by),
    }
}

fn wave(time: f32, every: f32, from: f32) -> f32 {
    ((time / every + from) * std::f32::consts::TAU).sin()
}

/// From 0 to 1 and back, once in each stretch of time, but not at regular moments.
fn now_and_then(time: f32, every: f32, lasting: f32) -> f32 {
    let round = (time / every).floor();
    let wait = chance(round as i32 as u32 ^ (every * 977.0) as u32) * (every - lasting);
    let t = (time - round * every - wait) / lasting;
    if (0.0..1.0).contains(&t) { (t * std::f32::consts::PI).sin().powi(2) } else { 0.0 }
}

/// The value of some keys at one moment, slow at each key. Two equal keys hold it.
fn played(keys: &[(f32, f32)], every: f32, time: f32) -> f32 {
    let t = time.rem_euclid(every);
    let last = keys[keys.len() - 1];
    // From the last key around to the first.
    let mut from = (last.0 - every, last.1);
    for key in keys {
        if t < key.0 {
            return from.1 + (key.1 - from.1) * smooth(from.0, key.0, t);
        }
        from = *key;
    }
    let first = (keys[0].0 + every, keys[0].1);
    from.1 + (first.1 - from.1) * smooth(from.0, first.0.max(from.0 + 1e-4), t)
}

/// What goes on a little after a quick move has ended, as with everything that has weight.
fn settling(keys: &[(f32, f32)], every: f32, time: f32) -> f32 {
    let t = time.rem_euclid(every);
    for three in keys.windows(3) {
        let [before, from, to] = [three[0], three[1], three[2]];
        if from.1 == to.1 && before.1 != from.1 && from.0 <= t && t < to.0 {
            let since = t - from.0;
            let quick = smooth(0.6, 0.15, from.0 - before.0);
            let left = 1.0 - since / (to.0 - from.0);
            let swing = (since * 15.0).sin() * (-since * 6.5).exp();
            return (from.1 - before.1) * 0.2 * quick * left * swing;
        }
    }
    0.0
}

/// Never quite still: some degrees to and fro, in no order that could be noticed.
fn drift(time: f32, from: f32) -> V3 {
    let a = |often: f32, more: f32| {
        ((time * often).sin() * 0.6 + (time * often * 1.73).sin() * 0.4) * (from + more).sin()
    };
    v3(a(0.9, 0.4), a(0.7, 2.1), a(1.1, 4.0))
}

/// What the parts of a figure say together about its face and feathers.
#[derive(Clone, Copy, Debug, Default)]
struct Face {
    lid: f32,
    glance: (f32, f32),
    brow: f32,
    smile: f32,
    wry: f32,
}

/// What the moves of one part add up to.
struct Moved {
    turn: V3,
    shift: V3,
    size: f32,
    lid: f32,
    tall: f32,
}

impl Part {
    fn moved(&self, pose: &Pose, lifted: f32, face: &mut Face, fluff: &mut f32) -> Moved {
        let mut turn = V3::default();
        let mut shift = V3::default();
        let mut size = 1.0f32;
        let mut lid = 0.0f32;
        let mut tall = 1.0f32;
        let lively = (pose.energy * 2.0).clamp(0.0, 2.0);
        // What hangs on something else comes a moment later.
        let late = if self.on.is_some() && self.eye.is_none() { 0.045 } else { 0.0 };
        if !self.moves.is_empty() && self.eye.is_none() {
            let awake = pose.acts[Act::Rest as usize];
            let much = if self.on.is_some() { 1.5 } else { 0.6 };
            turn = turn + drift(pose.time, self.joint.y * 7.0) * (much * lively.min(1.0) * awake.min(1.0));
        }
        for (act, step) in &self.moves {
            let much = act.map_or(1.0, |a| pose.acts[a as usize]);
            if much <= 0.0 {
                continue;
            }
            let lively = lively * much;
            match *step {
                Move::Hold { axis, by } => turn = turn + along(axis, by * much),
                Move::Shift { axis, by } => shift = shift + along(axis, by * much),
                Move::Swing { axis, by, every, from } => {
                    turn = turn + along(axis, by * lively * wave(pose.time, every, from));
                },
                Move::Bob { axis, by, every, from } => {
                    shift = shift + along(axis, by * lively * wave(pose.time, every, from));
                },
                Move::Dip { axis, by, every, lasting } => {
                    let now = now_and_then(pose.time, every, lasting);
                    turn = turn + along(axis, by * lively.min(1.0) * now);
                },
                Move::Hop { axis, by, every, lasting } => {
                    let now = now_and_then(pose.time, every, lasting);
                    shift = shift + along(axis, by * lively.min(1.5) * now);
                },
                Move::Spin { axis, every } => {
                    turn = turn + along(axis, pose.time / every * 360.0 % 360.0);
                },
                Move::Breathe { by, every } => size += by * lively * wave(pose.time, every, 0.0),
                Move::Blink { every } => {
                    let now = match every < 0.15 {
                        true => much,
                        false => now_and_then(pose.time, every, 0.24f32.min(every / 2.0)),
                    };
                    lid = lid.max(now);
                },
                Move::Follow { by } => {
                    let (x, y) = pose.look;
                    turn = turn
                        + v3(-y.clamp(-1.0, 1.0) * by * 0.6, x.clamp(-1.0, 1.0) * by, 0.0) * much;
                },
                Move::Curl { axis, by } => turn = turn + along(axis, by * lifted * much),
                Move::Keys { channel, every, keys, count } => {
                    let time = if every > 1.0 { pose.time - late } else { pose.time };
                    let mut v = played(&keys[..count], every, time);
                    if matches!(channel, Channel::Turn(_)) {
                        v += settling(&keys[..count], every, time);
                    }
                    let v = v * much;
                    match channel {
                        Channel::Turn(axis) => turn = turn + along(axis, v),
                        Channel::Shift(axis) => shift = shift + along(axis, v),
                        Channel::Tall => tall += v,
                        Channel::Fluff => *fluff += v,
                        Channel::Lid => face.lid += v,
                        Channel::GlanceX => face.glance.0 += v,
                        Channel::GlanceY => face.glance.1 += v,
                        Channel::Brow => face.brow += v,
                        Channel::Smile => face.smile += v,
                        Channel::Wry => face.wry += v,
                    }
                },
            }
        }
        Moved { turn, shift, size, lid, tall: tall.clamp(0.3, 2.0) }
    }

    fn place(&self, m: &Moved) -> Place {
        let mut place = Place::turned(m.turn);
        let thin = 1.0 / m.tall.sqrt();
        place.x = place.x * (m.size * thin);
        place.y = place.y * (m.size * m.tall * (1.0 - 0.93 * m.lid));
        place.z = place.z * (m.size * thin);
        place.at = self.joint + m.shift - place.way(self.joint);
        place
    }
}

impl Eye {
    fn place(self, at: V3, face: &Face, blink: f32) -> Place {
        // Open lids show most of the eye, but never all of it: that would look frightened.
        // One eye more open than the other looks up to something.
        let left = match self {
            Eye::Ball { side, .. } | Eye::Upper { side, .. } | Eye::Lower { side } => side.z < 0.0,
        };
        let wry = if left { face.wry } else { -face.wry };
        let closed = (face.lid + wry * (1.0 - blink) + blink).clamp(-0.6, 1.0);
        let mut place = match self {
            Eye::Ball { side, up, .. } => {
                let (x, y) = face.glance;
                let x = Place::around(up, x.clamp(-1.0, 1.0) * 28.0);
                x.then(&Place::around(side, y.clamp(-1.0, 1.0) * -22.0))
            },
            Eye::Upper { out, side, .. } => {
                let open = if closed < 0.0 { 50.0 - 20.0 * closed } else { 50.0 - 62.0 * closed };
                let roll = face.brow * if out.x > 0.0 { -16.0 } else { 16.0 };
                Place::around(out, roll).then(&Place::around(side, -open))
            },
            Eye::Lower { side } => {
                let open = 52.0 - ((27.0 + 16.0 * closed) * closed).max(38.0 * face.smile).max(0.0);
                Place::around(side, open)
            },
        };
        place.at = at - place.way(at);
        place
    }
}

/// The share of a step in which a foot stands.
pub(crate) const ON_GROUND: f32 = 0.42;

/// Where a foot is in its step: forward and up, and how much it is in the air.
fn stepped(leg: &Leg, time: f32) -> (f32, f32, f32) {
    let p = (time / leg.every + leg.from).rem_euclid(1.0);
    if p < ON_GROUND {
        return (leg.stride * (0.5 - p / ON_GROUND), 0.0, 0.0);
    }
    let t = (p - ON_GROUND) / (1.0 - ON_GROUND);
    let air = (t * std::f32::consts::PI).sin();
    (leg.stride * (smooth(0.0, 1.0, t) - 0.5), leg.high * air, air.sqrt())
}

/// The turn that brings two directions onto two others. Each pair must stand upright on another.
fn from_to(a: V3, an: V3, b: V3, bn: V3) -> Place {
    let (ac, bc) = (a.cross(an), b.cross(bn));
    let turn = |v: V3| b * v.dot(a) + bn * v.dot(an) + bc * v.dot(ac);
    Place {
        x: turn(Place::HERE.x),
        y: turn(Place::HERE.y),
        z: turn(Place::HERE.z),
        at: V3::default(),
    }
}

pub(crate) struct Stand {
    pub places: Vec<Place>,
    pub fluff: f32,
}

pub(crate) fn places(scene: &Scene, pose: &Pose) -> Stand {
    let all = Place::turned(v3(0.0, pose.heading, 0.0));
    let mut places: Vec<Place> = Vec::with_capacity(scene.parts.len());
    let mut lifted = vec![0.0f32; scene.parts.len()];
    let mut fluff = 0.0;
    let mut face = Face::default();
    let running = pose.acts[Act::Run as usize].min(1.0);
    for leg in &scene.legs {
        lifted[leg.foot] = stepped(leg, pose.time).2 * running * (pose.energy * 2.0).min(1.0);
    }
    for (i, part) in scene.parts.iter().enumerate() {
        if let Some(on) = part.on {
            lifted[i] = lifted[i].max(lifted[on]);
        }
    }
    let moved: Vec<Moved> = scene
        .parts
        .iter()
        .zip(&lifted)
        .map(|(part, lifted)| part.moved(pose, *lifted, &mut face, &mut fluff))
        .collect();
    let blink = scene
        .parts
        .iter()
        .zip(&moved)
        .filter(|(p, _)| p.eye.is_some())
        .fold(0.0, |b: f32, (_, m)| b.max(m.lid));
    for (i, part) in scene.parts.iter().enumerate() {
        let on = part.on.map_or(all, |on| places[on]);
        let own = match part.eye {
            Some(eye) => eye.place(part.joint, &face, blink),
            None => part.place(&moved[i]),
        };
        // A leg is worked out from both its ends, once the body is where it belongs.
        if let Some(leg) = scene.legs.iter().find(|l| l.thigh == i) {
            let joint = |i: usize| scene.parts[i].joint;
            let (hip, knee, foot) = (joint(leg.thigh), joint(leg.shin), joint(leg.foot));
            let (long, short) = ((knee - hip).length(), (foot - knee).length());
            let from = on.point(hip + moved[i].shift);
            let (z, y, air) = stepped(leg, pose.time);
            let step = v3(0.0, y, z) * (running * (pose.energy * 2.0).min(1.3));
            let wish = all.point(foot + moved[leg.foot].shift + step);
            let mut way = wish - from;
            let most = (long + short) * 0.998;
            let least = (long - short).abs() * 1.02 + 0.001;
            let far = way.length().clamp(least, most);
            way = way.unit();
            let end = from + way * far;
            // It bends in the same plane as at rest, turned with the body.
            let mut plane = (knee - hip).cross(foot - knee);
            if plane.length() < 1e-5 {
                plane = v3(1.0, 0.0, 0.0);
            }
            let rest_plane = plane.unit();
            let mut plane = on.way(rest_plane);
            plane = (plane - way * plane.dot(way)).unit();
            let along = (far * far + long * long - short * short) / (2.0 * far);
            let out = (long * long - along * along).max(0.0).sqrt();
            let bend = plane.cross(way);
            // The knee is where the plane says "down the thigh, then turn".
            let middle = from + way * along - bend * out;
            let mut thigh =
                from_to((knee - hip).unit(), rest_plane, (middle - from).unit(), plane);
            thigh.at = from - thigh.way(hip);
            let mut shin = from_to((foot - knee).unit(), rest_plane, (end - middle).unit(), plane);
            shin.at = middle - shin.way(knee);
            let pitch = Place::turned(
                moved[leg.foot].turn + v3(38.0 * air * running, 0.0, 0.0),
            );
            let mut sole = all.then(&pitch);
            sole.at = end - sole.way(foot);
            legs_later(&mut places, i, [(leg.thigh, thigh), (leg.shin, shin), (leg.foot, sole)]);
            continue;
        }
        if places.len() > i && places[i].at.x.is_finite() {
            continue;
        }
        let place = on.then(&own);
        match places.get_mut(i) {
            Some(p) => *p = place,
            None => places.push(place),
        }
    }
    Stand { places, fluff: fluff.clamp(0.0, 1.5) }
}

/// Puts the places of a leg where they belong, which may be further on in the list.
fn legs_later(places: &mut Vec<Place>, now: usize, leg: [(usize, Place); 3]) {
    let last = leg.iter().map(|l| l.0).max().unwrap_or(now);
    let empty = Place { at: V3::all(f32::NAN), ..Place::HERE };
    while places.len() <= last {
        places.push(empty);
    }
    for (i, place) in leg {
        places[i] = place;
    }
}
