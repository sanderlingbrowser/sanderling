//! The text that describes a figure, read into checked numbers.
//!
//! One thing per line. Places are in the figure at rest: x to its left, y up, z to the front.
//!
//! ```text
//! color white #f4f1ea gloss .2
//! color back #a59a8c feathers #5d5348 .8
//! camera 2 1.2 3 to 0 .6 0 lens 28
//! light 2 4 3
//! part body at 0 .6 0
//!   move breathe .01 every 3
//!   ball 0 .6 0 size .3 .28 .45 color white
//!   paint 0 .8 -.1 size .3 .2 .5 color back soft .05
//! part head on body at 0 .8 .3
//!   move follow 30
//!   ball 0 .9 .35 size .18 color white blend .1
//! ```
//!
//! For things that are made, not grown: `limb A to B size .1 .05 flat round .01` has flat
//! ends, `cut` and `paint` with `square` are boxes instead of eggs, and
//! `web A to B to C size .01` is a thin sheet between three points. `scenes/things` has examples.
//!
//! Nothing here can run: a figure is only numbers, and every number has a limit.

use std::fmt;

use crate::fire::Fire;
use crate::math::{Place, V3, v3};

pub const MOST_BYTES: usize = 16 * 1024;
const MOST_SHAPES: usize = 160;
const MOST_PARTS: usize = 40;
const MOST_COLORS: usize = 32;
const MOST_MOVES: usize = 40;
const MOST_QUILLS: usize = 120;
pub(crate) const MOST_KEYS: usize = 20;
const FARTHEST: f32 = 20.0;
const SMALLEST: f32 = 0.002;

#[derive(Clone, Debug, PartialEq)]
pub struct Error {
    /// Counted from 1. 0 when it is about the whole text.
    pub line: usize,
    pub what: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.what)
    }
}

impl std::error::Error for Error {}

/// What something is made of, for drawings that let light into it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Surface {
    #[default]
    Plain,
    Skin,
    Cloth,
    Horn,
    Eye,
    Metal,
    Glass,
    Glow,
    /// Small plates, as on the legs of birds and on reptiles.
    Scale,
    Leather,
    Wood,
    Stone,
    /// Painted metal, with bare metal where the paint came off.
    Paint,
}

impl Surface {
    fn named(name: &str) -> Option<Surface> {
        Some(match name {
            "plain" => Surface::Plain,
            "skin" => Surface::Skin,
            "cloth" => Surface::Cloth,
            "horn" => Surface::Horn,
            "eye" => Surface::Eye,
            "metal" => Surface::Metal,
            "glass" => Surface::Glass,
            "glow" => Surface::Glow,
            "scale" => Surface::Scale,
            "leather" => Surface::Leather,
            "wood" => Surface::Wood,
            "stone" => Surface::Stone,
            "paint" => Surface::Paint,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Color {
    pub surface: Surface,
    pub name: String,
    /// Linear light, 0 to 1.
    pub light: V3,
    pub gloss: f32,
    pub glow: f32,
    /// The second color of a pattern, and how much of it shows.
    pub second: V3,
    pub speckles: f32,
    pub feathers: f32,
    /// How long its hairs are.
    pub fur: f32,
    /// How long its feathers are. `feathers` says how dark their middles are.
    pub plume: f32,
    /// A ball sewn from panels, the five-sided ones in the second color.
    pub panels: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Axis {
    X,
    Y,
    Z,
}

/// What a figure is doing. Every figure can do all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Rest,
    Run,
    Nap,
    Look,
    Nudge,
    Cheer,
    /// Picks something up from the ground.
    Peck,
    /// Sleeps the way it does, a bird on one leg.
    Roost,
}

impl Act {
    pub const COUNT: usize = 8;
    pub const ALL: [Act; Act::COUNT] = [
        Act::Rest, Act::Run, Act::Nap, Act::Look, Act::Nudge, Act::Cheer, Act::Peck, Act::Roost,
    ];

    pub fn named(name: &str) -> Option<Act> {
        Some(match name {
            "rest" => Act::Rest,
            "run" => Act::Run,
            "nap" => Act::Nap,
            "look" => Act::Look,
            "nudge" => Act::Nudge,
            "cheer" => Act::Cheer,
            "peck" => Act::Peck,
            "roost" => Act::Roost,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Move {
    /// Stays turned.
    Hold { axis: Axis, by: f32 },
    /// Stays moved.
    Shift { axis: Axis, by: f32 },
    /// To and fro around the joint.
    Swing { axis: Axis, by: f32, every: f32, from: f32 },
    /// To and fro along a line.
    Bob { axis: Axis, by: f32, every: f32, from: f32 },
    /// Now and then, for a moment, around the joint.
    Dip { axis: Axis, by: f32, every: f32, lasting: f32 },
    /// Now and then, for a moment, along a line.
    Hop { axis: Axis, by: f32, every: f32, lasting: f32 },
    Spin { axis: Axis, every: f32 },
    Breathe { by: f32, every: f32 },
    Blink { every: f32 },
    /// Turns towards what the figure looks at, up to so many degrees.
    Follow { by: f32 },
    /// Turns while the foot above it is in the air, as toes do.
    Curl { axis: Axis, by: f32 },
    /// A little scene that is played again and again: what changes, and how much at which time.
    Keys { channel: Channel, every: f32, keys: [(f32, f32); MOST_KEYS], count: usize },
}

/// What keys can change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Channel {
    Turn(Axis),
    Shift(Axis),
    /// Taller and thinner, or flatter and wider.
    Tall,
    /// Feathers and hair stand up.
    Fluff,
    /// 0 open, 1 closed, below 0 wide open.
    Lid,
    /// Eyes: 1 to its left, 1 up.
    GlanceX,
    GlanceY,
    /// 1 angry or cheeky, -1 sad.
    Brow,
    /// The lower lids come up, as they do in a smile.
    Smile,
    /// Its left eye closes a little and its right one opens, or the other way round.
    Wry,
}

/// What a part of an eye does by itself.
#[derive(Clone, Copy, Debug)]
pub enum Eye {
    /// Its own directions, the color of its iris, how wide its pupil is, and its size.
    Ball { side: V3, up: V3, color: usize, pupil: f32, size: f32 },
    /// And how long its lashes are, compared to its size.
    Upper { out: V3, side: V3, size: f32, lash: f32 },
    Lower { side: V3 },
}

/// A leg that stands: its foot stays on the ground whatever the body does.
#[derive(Clone, Copy, Debug)]
pub struct Leg {
    pub thigh: usize,
    pub shin: usize,
    pub foot: usize,
    pub stride: f32,
    pub high: f32,
    pub every: f32,
    pub from: f32,
}

/// One long feather, or one blade of anything.
#[derive(Clone, Copy, Debug)]
pub struct Quill {
    pub part: usize,
    pub root: V3,
    pub tip: V3,
    pub wide: f32,
    pub color: usize,
}

#[derive(Clone, Debug)]
pub struct Part {
    pub eye: Option<Eye>,
    pub name: String,
    pub on: Option<usize>,
    pub joint: V3,
    /// Hairs lie away from here.
    pub hair: V3,
    /// Has its own surface instead of melting into the others.
    pub loose: bool,
    /// In no act, a move belongs to all of them.
    pub moves: Vec<(Option<Act>, Move)>,
}

#[derive(Clone, Copy, Debug)]
pub enum Form {
    Ball { size: V3 },
    Limb { to: V3, thick: f32, thin: f32 },
    Box { size: V3, round: f32 },
    Ring { wide: f32, thick: f32 },
    /// A limb with flat ends, whose edges are a little round.
    Rod { to: V3, thick: f32, thin: f32, round: f32 },
    /// A thin skin between three places.
    Web { to: V3, and: V3, thick: f32 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Use {
    Add,
    Cut,
    Paint,
}

#[derive(Clone, Debug)]
pub struct Shape {
    pub part: usize,
    pub form: Form,
    pub used: Use,
    pub at: V3,
    pub turn: Place,
    pub color: usize,
    /// How far it melts into what is there already. For paint, how soft its edge is.
    pub blend: f32,
}

#[derive(Clone, Debug)]
pub struct Scene {
    pub colors: Vec<Color>,
    pub parts: Vec<Part>,
    pub shapes: Vec<Shape>,
    pub eye: V3,
    pub target: V3,
    /// Degrees from the bottom to the top of the picture.
    pub lens: f32,
    /// Where the main light comes from.
    pub light: V3,
    /// Color and radius of the ground at height 0.
    pub ground: Option<(usize, f32)>,
    /// The middle line of feathers, and how long one is.
    pub feathers: (V3, f32),
    pub fire: Option<Fire>,
    pub legs: Vec<Leg>,
    pub quills: Vec<Quill>,
}

/// A color as people write it, to linear light.
pub fn linear(code: [u8; 3]) -> V3 {
    let one = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    v3(one(code[0]), one(code[1]), one(code[2]))
}

struct Words<'a> {
    line: usize,
    rest: std::iter::Peekable<std::str::SplitAsciiWhitespace<'a>>,
}

impl<'a> Words<'a> {
    fn fail<T>(&self, what: impl Into<String>) -> Result<T, Error> {
        Err(Error { line: self.line, what: what.into() })
    }
    fn word(&mut self, what: &str) -> Result<&'a str, Error> {
        match self.rest.next() {
            Some(word) => Ok(word),
            None => self.fail(format!("{what} is missing")),
        }
    }
    fn number(&mut self, what: &str, least: f32, most: f32) -> Result<f32, Error> {
        let word = self.word(what)?;
        match word.parse::<f32>() {
            Ok(v) if v >= least && v <= most => Ok(v),
            Ok(_) => self.fail(format!("{what} must be from {least} to {most}, not {word}")),
            Err(_) => self.fail(format!("{what} must be a number, not {word}")),
        }
    }
    fn is_number(&mut self) -> bool {
        self.rest.peek().is_some_and(|w| w.parse::<f32>().is_ok())
    }
    fn place(&mut self, what: &str) -> Result<V3, Error> {
        Ok(v3(
            self.number(what, -FARTHEST, FARTHEST)?,
            self.number(what, -FARTHEST, FARTHEST)?,
            self.number(what, -FARTHEST, FARTHEST)?,
        ))
    }
    fn size(&mut self) -> Result<f32, Error> {
        self.number("the size", SMALLEST, FARTHEST)
    }
    fn code(&mut self) -> Result<V3, Error> {
        let word = self.word("the color")?;
        let digits = word.strip_prefix('#').unwrap_or("");
        match u32::from_str_radix(digits, 16) {
            Ok(v) if digits.len() == 6 => Ok(linear([(v >> 16) as u8, (v >> 8) as u8, v as u8])),
            _ => self.fail(format!("a color looks like #f4f1ea, not {word}")),
        }
    }
    fn axis(&mut self) -> Result<Axis, Error> {
        match self.word("the axis")? {
            "x" => Ok(Axis::X),
            "y" => Ok(Axis::Y),
            "z" => Ok(Axis::Z),
            other => self.fail(format!("the axis is x, y or z, not {other}")),
        }
    }
    fn expect(&mut self, word: &str) -> Result<(), Error> {
        match self.rest.next() {
            Some(found) if found == word => Ok(()),
            Some(found) => self.fail(format!("expected \"{word}\", not {found}")),
            None => self.fail(format!("expected \"{word}\"")),
        }
    }
    fn every(&mut self) -> Result<f32, Error> {
        self.expect("every")?;
        self.number("the time", 0.1, 600.0)
    }
    fn lasting(&mut self, every: f32) -> Result<f32, Error> {
        self.expect("for")?;
        // The other half is left for the irregular start.
        self.number("how long", 0.05, every / 2.0)
    }
    fn from(&mut self) -> Result<f32, Error> {
        if self.rest.peek() != Some(&"from") {
            return Ok(0.0);
        }
        self.rest.next();
        self.number("the start", 0.0, 1.0)
    }
    fn done(&mut self) -> Result<(), Error> {
        match self.rest.next() {
            Some(word) => self.fail(format!("did not expect {word}")),
            None => Ok(()),
        }
    }
}

impl Scene {
    pub fn parse(text: &str) -> Result<Scene, Error> {
        if text.len() > MOST_BYTES {
            return Err(Error { line: 0, what: format!("longer than {MOST_BYTES} bytes") });
        }
        let mut scene = Scene {
            colors: Vec::new(),
            parts: Vec::new(),
            shapes: Vec::new(),
            eye: v3(0.0, 1.0, 5.0),
            target: V3::default(),
            lens: 30.0,
            light: v3(0.5, 0.8, 0.6),
            ground: None,
            feathers: (V3::default(), 0.1),
            fire: None,
            legs: Vec::new(),
            quills: Vec::new(),
        };
        // The part that lines belong to, and its mirror image.
        let mut now: Option<(usize, Option<usize>)> = None;
        // After "animate": moves of parts that the figure lacks are left out.
        let mut passing = false;
        let mut framed = false;
        for (number, line) in text.lines().enumerate() {
            // A color starts with "#" too, but never a comment without a space after it.
            let line = line.split("# ").next().unwrap_or("").trim();
            if line.is_empty() || line == "#" {
                continue;
            }
            let mut words =
                Words { line: number + 1, rest: line.split_ascii_whitespace().peekable() };
            let first = words.word("a word")?;
            match first {
                "color" => scene.read_color(&mut words)?,
                "camera" => {
                    framed = true;
                    scene.eye = words.place("the camera")?;
                    words.expect("to")?;
                    scene.target = words.place("what the camera looks at")?;
                    words.expect("lens")?;
                    scene.lens = words.number("the lens", 5.0, 100.0)?;
                    let way = scene.target - scene.eye;
                    if way.x.abs() + way.z.abs() < 0.01 {
                        return words.fail("the camera cannot look straight up or down");
                    }
                },
                "light" => {
                    let light = words.place("the light")?;
                    if light.length() < 0.01 {
                        return words.fail("the light needs a direction");
                    }
                    scene.light = light.unit();
                },
                "ground" => {
                    let color = scene.color(&mut words)?;
                    scene.ground = Some((color, words.size()?));
                },
                "feathers" => {
                    scene.feathers = (words.place("the feathers")?, {
                        words.expect("size")?;
                        words.size()?
                    });
                },
                "part" => {
                    now = Some(scene.read_part(&mut words)?);
                    passing = false;
                },
                // Moves written apart from a figure, for whichever of these parts it has.
                "animate" => {
                    let name = words.word("the part")?;
                    let find = |n: &str| scene.parts.iter().position(|p| p.name == n);
                    now = find(name).map(|at| (at, find(&format!("{name}'"))));
                    passing = true;
                },
                "move" => {
                    let (act, one, other) = read_move(&mut words)?;
                    let Some((part, twin)) = now else {
                        if passing {
                            continue;
                        }
                        return words.fail("a move needs a part before it");
                    };
                    if scene.parts[part].moves.len() == MOST_MOVES {
                        return words.fail(format!("more than {MOST_MOVES} moves"));
                    }
                    scene.parts[part].moves.push((act, one));
                    if let Some(twin) = twin {
                        scene.parts[twin].moves.push((act, other));
                    }
                },
                "leg" => scene.read_leg(&mut words)?,
                "eye" => {
                    let Some((part, _)) = now.filter(|_| !passing) else {
                        return words.fail("an eye needs a part before it");
                    };
                    scene.read_eye(part, &mut words)?;
                },
                "quill" => {
                    let Some((part, twin)) = now.filter(|_| !passing) else {
                        return words.fail("a quill needs a part before it");
                    };
                    let root = words.place("the quill")?;
                    words.expect("to")?;
                    let tip = words.place("its tip")?;
                    words.expect("size")?;
                    let wide = words.size()?;
                    words.expect("color")?;
                    let color = scene.color(&mut words)?;
                    if (tip - root).length() < SMALLEST {
                        return words.fail("the quill is too short");
                    }
                    let one = Quill { part, root, tip, wide, color };
                    scene.quills.push(one);
                    if let Some(part) = twin {
                        let (root, tip) = (root.mirrored(), tip.mirrored());
                        scene.quills.push(Quill { part, root, tip, ..one });
                    }
                    if scene.quills.len() > MOST_QUILLS {
                        return words.fail(format!("more than {MOST_QUILLS} quills"));
                    }
                },
                // What burns is a ball around a place.
                "fire" => {
                    let Some((part, _)) = now.filter(|_| !passing) else {
                        return words.fail("a fire needs a part before it");
                    };
                    let at = words.place("the fire")?;
                    words.expect("size")?;
                    let size = words.size()?;
                    words.expect("high")?;
                    let high = words.number("how high", 1.0, 6.0)?;
                    scene.fire = Some(Fire { part, at, size, high });
                },
                "ball" | "limb" | "box" | "ring" | "web" | "cut" | "paint" => {
                    let Some((part, twin)) = now.filter(|_| !passing) else {
                        return words.fail("a shape needs a part before it");
                    };
                    scene.read_shape(first, part, twin, &mut words)?;
                },
                other => return words.fail(format!("unknown word {other}")),
            }
            words.done()?;
        }
        if !scene.shapes.iter().any(|s| s.used == Use::Add) {
            return Err(Error { line: 0, what: "nothing to see".into() });
        }
        if !framed {
            scene.frame();
        }
        Ok(scene)
    }

    /// Puts the camera where it sees the whole figure, a little from above and from the side.
    fn frame(&mut self) {
        let mut low = V3::all(f32::MAX);
        let mut high = V3::all(-f32::MAX);
        for shape in self.shapes.iter().filter(|s| s.used == Use::Add) {
            let (a, b) = shape.bounds();
            low = low.min(a);
            high = high.max(b);
        }
        if let Some(fire) = &self.fire {
            high = high.max(fire.at + v3(fire.size, fire.size * fire.high, fire.size));
        }
        let size = high - low;
        let half = (size.x.max(size.z) * 0.5).max(size.y * 0.5).max(size.length() * 0.38);
        self.target = (low + high) * 0.5;
        self.lens = 24.0;
        let far = half * 1.12 / (self.lens.to_radians() * 0.5).tan();
        self.eye = self.target + v3(0.34, 0.2, 1.0).unit() * (far + half * 0.5);
    }

    /// Gives a named color another light, for figures that people color themselves.
    pub fn recolor(&mut self, name: &str, code: [u8; 3]) -> bool {
        match self.colors.iter_mut().find(|c| c.name == name) {
            Some(color) => {
                color.light = linear(code);
                true
            },
            None => false,
        }
    }

    fn color(&self, words: &mut Words) -> Result<usize, Error> {
        let name = words.word("the color")?;
        match self.colors.iter().position(|c| c.name == name) {
            Some(at) => Ok(at),
            None => words.fail(format!("no color {name}")),
        }
    }

    fn read_color(&mut self, words: &mut Words) -> Result<(), Error> {
        let name = words.word("the name")?.to_string();
        if self.colors.iter().any(|c| c.name == name) {
            return words.fail(format!("two colors {name}"));
        }
        if self.colors.len() == MOST_COLORS {
            return words.fail(format!("more than {MOST_COLORS} colors"));
        }
        let light = words.code()?;
        let mut color =
            Color { surface: Surface::Plain, name, light, gloss: 0.0, glow: 0.0, second: light, speckles: 0.0, feathers: 0.0, fur: 0.0, plume: 0.0, panels: 0.0 };
        while let Some(word) = words.rest.next() {
            match word {
                "gloss" => color.gloss = words.number("the gloss", 0.0, 1.0)?,
                "fur" => color.fur = words.number("the fur", 0.0, 0.5)?,
                "surface" => {
                    let name = words.word("the surface")?;
                    let Some(surface) = Surface::named(name) else {
                        return words.fail(format!("no surface {name}"));
                    };
                    color.surface = surface;
                },
                "plume" => color.plume = words.number("the plume", 0.0, 0.5)?,
                "panels" => {
                    color.second = words.code()?;
                    color.panels = 1.0;
                },
                "glow" => color.glow = words.number("the glow", 0.0, 1.0)?,
                "speckles" => {
                    color.second = words.code()?;
                    color.speckles = words.number("the speckles", 0.0, 1.0)?;
                },
                "feathers" => {
                    color.second = words.code()?;
                    color.feathers = words.number("the feathers", 0.0, 1.0)?;
                },
                other => return words.fail(format!("unknown word {other}")),
            }
        }
        self.colors.push(color);
        Ok(())
    }

    fn read_part(&mut self, words: &mut Words) -> Result<(usize, Option<usize>), Error> {
        let name = words.word("the name")?.to_string();
        if self.parts.iter().any(|p| p.name == name) {
            return words.fail(format!("two parts {name}"));
        }
        let mut part =
            Part { eye: None, name, on: None, joint: V3::default(), hair: V3::default(), loose: false, moves: Vec::new() };
        let mut mirror = false;
        let mut hair = None;
        while let Some(word) = words.rest.next() {
            match word {
                "hair" => hair = Some(words.place("where the hair starts")?),
                "on" => {
                    let on = words.word("the other part")?;
                    // Only parts that were there before, so there are no circles.
                    let Some(at) = self.parts.iter().position(|p| p.name == on) else {
                        return words.fail(format!("no part {on}"));
                    };
                    part.on = Some(at);
                },
                "at" => part.joint = words.place("the joint")?,
                "loose" => part.loose = true,
                "mirror" => mirror = true,
                other => return words.fail(format!("unknown word {other}")),
            }
        }
        part.hair = hair.unwrap_or(part.joint);
        if self.parts.len() + 1 + mirror as usize > MOST_PARTS {
            return words.fail(format!("more than {MOST_PARTS} parts"));
        }
        let at = self.parts.len();
        let twin = mirror.then(|| Part {
            name: format!("{}'", part.name),
            joint: part.joint.mirrored(),
            hair: part.hair.mirrored(),
            // On the same side, if there is one.
            on: part.on.map(|on| {
                let other = format!("{}'", self.parts[on].name);
                self.parts.iter().position(|p| p.name == other).unwrap_or(on)
            }),
            ..part.clone()
        });
        self.parts.push(part);
        self.parts.extend(twin);
        Ok((at, mirror.then_some(at + 1)))
    }

    /// `leg thigh shin foot stride .3 high .1 every .3 from 0`. A mirrored leg comes by itself
    /// and takes turns.
    fn read_leg(&mut self, words: &mut Words) -> Result<(), Error> {
        let mut names = [""; 3];
        let mut parts = [0; 3];
        for i in 0..3 {
            names[i] = words.word("the part")?;
            let Some(at) = self.parts.iter().position(|p| p.name == names[i]) else {
                return words.fail(format!("no part {}", names[i]));
            };
            if i > 0 && self.parts[at].on != Some(parts[i - 1]) {
                return words.fail(format!("{} must be on {}", names[i], names[i - 1]));
            }
            parts[i] = at;
        }
        let [thigh, shin, foot] = parts;
        let mut leg = Leg { thigh, shin, foot, stride: 0.2, high: 0.08, every: 0.4, from: 0.0 };
        while let Some(word) = words.rest.next() {
            match word {
                "stride" => leg.stride = words.number("the stride", 0.0, 4.0)?,
                "high" => leg.high = words.number("how high", 0.0, 2.0)?,
                "every" => leg.every = words.number("the time", 0.1, 10.0)?,
                "from" => leg.from = words.number("the start", 0.0, 1.0)?,
                other => return words.fail(format!("unknown word {other}")),
            }
        }
        for (a, b) in [(thigh, shin), (shin, foot)] {
            if (self.parts[a].joint - self.parts[b].joint).length() < 0.01 {
                return words.fail("the joints of a leg need some way between them");
            }
        }
        self.legs.push(leg);
        let twin = names.map(|n| self.parts.iter().position(|p| p.name == format!("{n}'")));
        if let [Some(thigh), Some(shin), Some(foot)] = twin {
            self.legs.push(Leg { thigh, shin, foot, from: (leg.from + 0.5) % 1.0, ..leg });
        }
        if self.legs.len() > 12 {
            return words.fail("more than 12 legs");
        }
        Ok(())
    }

    /// `eye x y z size r out x y z color iris lid skin`: an eye and its mirror image, with lids
    /// that close, a pupil, and a gaze.
    fn read_eye(&mut self, on: usize, words: &mut Words) -> Result<(), Error> {
        let at = words.place("the eye")?;
        let (mut size, mut out, mut iris, mut lid) = (None, v3(0.3, 0.0, 1.0), None, None);
        let (mut pupil, mut one) = (0.6, at.x.abs() < 0.001);
        let mut lash = 0.0;
        while let Some(word) = words.rest.next() {
            match word {
                "size" => size = Some(words.size()?),
                "out" => out = words.place("where it looks")?,
                "color" => iris = Some(self.color(words)?),
                "lid" => lid = Some(self.color(words)?),
                "pupil" => pupil = words.number("the pupil", 0.1, 1.0)?,
                "single" => one = true,
                "lash" => lash = words.number("the lashes", 0.0, 1.0)?,
                other => return words.fail(format!("unknown word {other}")),
            }
        }
        let (Some(r), Some(iris), Some(lid)) = (size, iris, lid) else {
            return words.fail("an eye needs a size, a color and a lid");
        };
        if out.x.abs() + out.z.abs() < 0.01 {
            return words.fail("an eye cannot look straight up or down");
        }
        let out = out.unit();
        if self.parts.len() + 6 > MOST_PARTS {
            return words.fail(format!("more than {MOST_PARTS} parts"));
        }
        let mut extra = |name: &str, code: [u8; 3], gloss: f32| {
            let found = self.colors.iter().position(|c| c.name == name);
            found.unwrap_or_else(|| {
                let light = linear(code);
                self.colors.push(Color {
                    surface: Surface::Eye, name: name.into(), light, gloss, glow: 0.0, second: light, speckles: 0.0,
                    feathers: 0.0, fur: 0.0, plume: 0.0, panels: 0.0,
                });
                self.colors.len() - 1
            })
        };
        let black = extra("(pupil)", [6, 5, 5], 1.0);
        let rim = extra("(rim)", [26, 21, 19], 0.3);
        for (sign, mark) in [(1.0, ""), (-1.0, "'")] {
            if one && sign < 0.0 {
                break;
            }
            let (at, out) = match sign > 0.0 {
                true => (at, out),
                false => (at.mirrored(), out.mirrored()),
            };
            let side = v3(0.0, 1.0, 0.0).cross(out).unit();
            let up = out.cross(side);
            let turn = Place { x: side, y: up, z: out, at: V3::default() };
            let mut add = |name: &str, eye: Eye| {
                let mut name = format!("{name}{mark}");
                while self.parts.iter().any(|p| p.name == name) {
                    name.push('+');
                }
                self.parts.push(Part {
                    eye: Some(eye), name, on: Some(on), joint: at, hair: at - up * (r * if matches!(eye, Eye::Lower { .. }) { -1.0 } else { 1.0 }) + out * (r * 0.3), loose: true,
                    moves: Vec::new(),
                });
                self.parts.len() - 1
            };
            let ball = add("eye", Eye::Ball { side, up, color: iris, pupil, size: r });
            let upper = add("lid", Eye::Upper { out, side, size: r, lash });
            let lower = add("underlid", Eye::Lower { side });
            let mut put = |part, form, used, at, color, blend| {
                self.shapes.push(Shape { part, form, used, at, turn, color, blend });
            };
            put(ball, Form::Ball { size: V3::all(r) }, Use::Add, at, iris, 0.0);
            let hole = Form::Ball { size: v3(r * pupil, r * pupil, r * 0.6) };
            put(ball, hole, Use::Paint, at + out * r, black, r * 0.06);
            for (part, way, thick) in [(upper, 1.0, 1.06), (lower, -1.0, 1.045)] {
                put(part, Form::Ball { size: V3::all(r * thick) }, Use::Add, at, lid, 0.0);
                let half = Form::Box { size: V3::all(r * 2.0), round: 0.002 };
                put(part, half, Use::Cut, at - up * (r * 2.0 * way), usize::MAX, r * 0.05);
                let edge = Form::Box { size: v3(r * 2.0, r * if way > 0.0 { 0.1 } else { 0.06 }, r * 2.0), round: 0.002 };
                put(part, edge, Use::Paint, at, rim, r * 0.05);
            }
        }
        Ok(())
    }

    fn read_shape(
        &mut self,
        first: &str,
        part: usize,
        twin: Option<usize>,
        words: &mut Words,
    ) -> Result<(), Error> {
        let used = match first {
            "cut" => Use::Cut,
            "paint" => Use::Paint,
            _ => Use::Add,
        };
        let at = words.place("the place")?;
        let mut to = None;
        let mut and = None;
        let (mut flat, mut square) = (false, false);
        let mut size = None;
        let mut round = 0.0;
        let mut turn = V3::default();
        let mut color = None;
        let mut blend = 0.0;
        let mut mirror = false;
        while let Some(word) = words.rest.next() {
            match word {
                "to" if first == "web" && to.is_some() => {
                    and = Some(words.place("the third corner")?)
                },
                "to" => to = Some(words.place("the other end")?),
                "size" => {
                    let x = words.size()?;
                    let y = if words.is_number() { Some(words.size()?) } else { None };
                    let z = if words.is_number() { Some(words.size()?) } else { None };
                    size = Some((x, y, z));
                },
                "round" => round = words.size()?,
                "turn" => {
                    turn = v3(
                        words.number("the turn", -360.0, 360.0)?,
                        words.number("the turn", -360.0, 360.0)?,
                        words.number("the turn", -360.0, 360.0)?,
                    )
                },
                "color" => color = Some(self.color(words)?),
                "blend" | "soft" => blend = words.number("the blend", 0.0, 2.0)?,
                "mirror" => mirror = true,
                // Limbs, cuts and paint with flat ends, and cuts and paint like a box.
                "flat" => flat = true,
                "square" => square = true,
                other => return words.fail(format!("unknown word {other}")),
            }
        }
        let Some((x, y, z)) = size else {
            return words.fail("the size is missing");
        };
        let form = match (first, to) {
            ("box" | "cut" | "paint", None) if first == "box" || square => {
                let size = v3(x, y.unwrap_or(x), z.unwrap_or(x));
                Form::Box { size, round: round.min(size.x.min(size.y).min(size.z)) }
            },
            ("web", Some(to)) => match and {
                Some(and) if (to - at).cross(and - at).length() > 1e-4 => {
                    Form::Web { to, and, thick: x }
                },
                _ => return words.fail("a web needs three corners that are not in a row"),
            },
            ("web", None) => return words.fail("a web needs \"to\" twice"),
            ("ring", None) => Form::Ring { wide: x, thick: y.unwrap_or(x / 4.0) },
            ("ball" | "cut" | "paint", None) => {
                Form::Ball { size: v3(x, y.unwrap_or(x), z.unwrap_or(y.unwrap_or(x))) }
            },
            ("limb" | "cut" | "paint", Some(to)) if flat => {
                if (to - at).length() < SMALLEST {
                    return words.fail("a flat limb needs some length");
                }
                let thin = y.unwrap_or(x);
                let round = round.min(x.min(thin)).min((to - at).length() * 0.5) * 0.99;
                Form::Rod { to, thick: x, thin, round }
            },
            ("limb" | "cut" | "paint", Some(to)) => {
                Form::Limb { to, thick: x, thin: y.unwrap_or(x) }
            },
            ("limb", None) => return words.fail("a limb needs \"to\" and its other end"),
            _ => return words.fail("only a limb, cut or paint has \"to\""),
        };
        let color = match (color, used) {
            (Some(color), _) => color,
            (None, Use::Cut) => usize::MAX,
            (None, _) => return words.fail("the color is missing"),
        };
        let shape = Shape { part, form, used, at, turn: Place::turned(turn), color, blend };
        let image = Shape {
            at: at.mirrored(),
            form: match form {
                Form::Limb { to, thick, thin } => Form::Limb { to: to.mirrored(), thick, thin },
                Form::Rod { to, thick, thin, round } => {
                    Form::Rod { to: to.mirrored(), thick, thin, round }
                },
                Form::Web { to, and, thick } => {
                    Form::Web { to: to.mirrored(), and: and.mirrored(), thick }
                },
                other => other,
            },
            turn: Place::turned(v3(turn.x, -turn.y, -turn.z)),
            ..shape.clone()
        };
        if let Some(twin) = twin {
            self.shapes.push(Shape { part: twin, ..image.clone() });
            if mirror {
                self.shapes.push(Shape { part: twin, ..shape.clone() });
            }
        }
        if mirror {
            self.shapes.push(image);
        }
        self.shapes.push(shape);
        if self.shapes.len() > MOST_SHAPES {
            return words.fail(format!("more than {MOST_SHAPES} shapes"));
        }
        Ok(())
    }
}

/// The move, and the one of the mirror image.
fn read_move(words: &mut Words) -> Result<(Option<Act>, Move, Move), Error> {
    let mut kind = words.word("the move")?;
    let act = Act::named(kind);
    if act.is_some() {
        kind = words.word("the move")?;
    }
    // What turns or goes sideways does so the other way in a mirror.
    let flip = |axis: Axis, turns: bool, by: f32| if (axis == Axis::X) == turns { by } else { -by };
    let (one, other) = match kind {
        "hold" => {
            let axis = words.axis()?;
            let by = words.number("how far", -180.0, 180.0)?;
            (Move::Hold { axis, by }, Move::Hold { axis, by: flip(axis, true, by) })
        },
        "shift" => {
            let axis = words.axis()?;
            let by = words.number("how far", -FARTHEST, FARTHEST)?;
            (Move::Shift { axis, by }, Move::Shift { axis, by: flip(axis, false, by) })
        },
        "swing" | "bob" => {
            let axis = words.axis()?;
            let turns = kind == "swing";
            let most = if turns { 180.0 } else { FARTHEST };
            let by = words.number("how far", -most, most)?;
            let every = words.every()?;
            let from = words.from()?;
            let apart = words.rest.next_if_eq(&"apart").is_some();
            let make = |by, from| match turns {
                true => Move::Swing { axis, by, every, from },
                false => Move::Bob { axis, by, every, from },
            };
            // "apart": left and right take turns, as legs do.
            let other = if apart { (from + 0.5) % 1.0 } else { from };
            (make(by, from), make(flip(axis, turns, by), other))
        },
        "dip" | "hop" => {
            let axis = words.axis()?;
            let turns = kind == "dip";
            let most = if turns { 180.0 } else { FARTHEST };
            let by = words.number("how far", -most, most)?;
            let every = words.every()?;
            let lasting = words.lasting(every)?;
            let make = |by| match turns {
                true => Move::Dip { axis, by, every, lasting },
                false => Move::Hop { axis, by, every, lasting },
            };
            (make(by), make(flip(axis, turns, by)))
        },
        "spin" => {
            let one = Move::Spin { axis: words.axis()?, every: words.every()? };
            (one, one)
        },
        "breathe" => {
            let one = Move::Breathe {
                by: words.number("how far", 0.0, 0.5)?,
                every: words.every()?,
            };
            (one, one)
        },
        "blink" => {
            let one = Move::Blink { every: words.every()? };
            (one, one)
        },
        "curl" => {
            let axis = words.axis()?;
            let by = words.number("how far", -180.0, 180.0)?;
            (Move::Curl { axis, by }, Move::Curl { axis, by: flip(axis, true, by) })
        },
        "keys" => {
            let name = words.word("what changes")?;
            let (channel, most) = match name {
                "turn-x" => (Channel::Turn(Axis::X), 180.0),
                "turn-y" => (Channel::Turn(Axis::Y), 180.0),
                "turn-z" => (Channel::Turn(Axis::Z), 180.0),
                "move-x" => (Channel::Shift(Axis::X), FARTHEST),
                "move-y" => (Channel::Shift(Axis::Y), FARTHEST),
                "move-z" => (Channel::Shift(Axis::Z), FARTHEST),
                "tall" => (Channel::Tall, 0.8),
                "fluff" => (Channel::Fluff, 2.0),
                "lid" => (Channel::Lid, 1.0),
                "glance-x" => (Channel::GlanceX, 1.0),
                "glance-y" => (Channel::GlanceY, 1.0),
                "brow" => (Channel::Brow, 1.0),
                "smile" => (Channel::Smile, 1.0),
                "wry" => (Channel::Wry, 1.0),
                other => return words.fail(format!("keys cannot change {other}")),
            };
            let every = words.every()?;
            let mut keys = [(0.0, 0.0); MOST_KEYS];
            let mut count = 0;
            while words.rest.peek().is_some() {
                if count == MOST_KEYS {
                    return words.fail(format!("more than {MOST_KEYS} keys"));
                }
                let least = if count == 0 { 0.0 } else { keys[count - 1].0 };
                let time = words.number("the time of a key", least, every)?;
                keys[count] = (time, words.number("how far", -most, most)?);
                count += 1;
            }
            if count == 0 {
                return words.fail("the keys are missing");
            }
            let mut other = keys;
            let turned = match channel {
                Channel::Turn(axis) => axis != Axis::X,
                Channel::Shift(axis) => axis == Axis::X,
                _ => false,
            };
            if turned {
                other.iter_mut().for_each(|k| k.1 = -k.1);
            }
            (
                Move::Keys { channel, every, keys, count },
                Move::Keys { channel, every, keys: other, count },
            )
        },
        "follow" => {
            let one = Move::Follow { by: words.number("how far", 0.0, 90.0)? };
            (one, one)
        },
        other => return words.fail(format!("unknown move {other}")),
    };
    Ok((act, one, other))
}
