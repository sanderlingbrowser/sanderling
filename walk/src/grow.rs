//! Grows a building from its description: a list of pieces, each one a mesh of `shapes` that is
//! moved, turned and stretched. That is some hundred small entries a house instead of a mesh of its
//! own, so every house can be another one.

use bytemuck::{Pod, Zeroable};
use glam::{Vec2, Vec3};

use crate::plan::{Dice, Plan, Said, Value, Word};
use crate::shapes::{Form, Stuff};
use crate::times::{Times, light};
use crate::town::House;

/// How deep foundations reach below the street, as the ground is not level.
const DOWN: f32 = 7.;
const MOST: usize = 6000;

/// A piece in metres from the middle of its building, the front at -z.
#[derive(Clone, Copy, Debug)]
pub struct Piece {
    pub form: Form,
    pub at: Vec3,
    /// Where its front looks.
    pub out: Vec2,
    pub half: Vec3,
    pub stuff: Stuff,
    /// How much smaller its top is, 0 to 1.
    pub taper: f32,
    pub color: Vec3,
    pub trim: Vec3,
    /// The stuff knows what it means.
    pub mark: u8,
}

impl Piece {
    /// Too small to be seen across the street and further.
    pub fn is_fine(&self) -> bool {
        match self.form {
            Form::Window | Form::Hooded | Form::Arched | Form::Pointed | Form::Arch => false,
            Form::Panels | Form::Shop | Form::Plate | Form::Slopes | Form::Dome => false,
            Form::Bracket => true,
            _ => {
                let [a, b, c] = self.half.to_array();
                // The second largest side decides, as a long thin thing is still thin.
                let second = a.max(b).min(a.max(c)).min(b.max(c));
                second < 0.17 && a.max(b).max(c) < 2.5
            }
        }
    }
}

/// A piece as the shader takes it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct Placed {
    /// On the map, with its height above the street, and how high the street is.
    at: [f32; 4],
    /// The number of its stuff, and behind the point how much smaller its top is.
    half: [f32; 3],
    stuff: f32,
    /// From the middle of the building, as the piece is turned.
    middle: [f32; 2],
    /// Cosine and sine of its turn, the building's seed and the colour of what is made of trim.
    turn: [u16; 4],
    /// Roots of red, green and blue, and the mark.
    color: [u8; 4],
}

impl Piece {
    pub fn placed(&self, house: &House, street: f32) -> Placed {
        let (right, front) = house.axes();
        // Its front is at -z.
        let turned = |v: Vec2| right * v.x - front * v.y;
        let place = house.place + turned(Vec2::new(self.at.x, self.at.z));
        let out = turned(self.out).normalize_or_zero();
        let (cos, sin) = (-out.y, out.x);
        let own = Vec2::new(-self.out.y, self.out.x);
        let middle = Vec2::new(
            self.at.x * own.x + self.at.z * own.y,
            self.at.z * own.x - self.at.x * own.y,
        );
        let whole = |n: f32| ((n.clamp(-1., 1.) + 1.) * 32767.).round() as u16;
        let root = |color: Vec3| color.clamp(Vec3::ZERO, Vec3::ONE).map(f32::sqrt);
        let color = root(self.color) * 255.;
        let trim = root(self.trim) * Vec3::new(31., 63., 31.) + 0.5;
        Placed {
            at: [place.x, self.at.y, place.y, street],
            half: self.half.to_array(),
            stuff: self.stuff as u8 as f32 + self.taper * 0.99,
            middle: middle.to_array(),
            turn: [
                whole(cos),
                whole(sin),
                (house.seed * 65535.) as u16,
                (trim.x as u16) << 11 | (trim.y as u16) << 5 | trim.z as u16,
            ],
            color: [color.x as u8, color.y as u8, color.z as u8, self.mark],
        }
    }
}

/// Where a building stands.
pub struct Site {
    pub half: Vec2,
    pub seed: f32,
    /// It has the ground around it, and its own size is that of its walls.
    pub single: bool,
    /// How high a neighbour's wall covers its left and right side, as seen from the street.
    pub beside: [f32; 2],
}

/// What one sees of a building from afar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outline {
    /// Where the roof begins, and the highest point, above the street.
    pub eaves: f32,
    pub top: f32,
    /// Its ridge runs away from the street.
    pub gable: bool,
    pub stuff: Stuff,
    pub color: Vec3,
}

#[derive(Clone, Copy, PartialEq)]
enum Roof {
    Flat,
    Gable,
    Along,
    Cross,
    Hip,
    Mansard,
    Shed,
    Dome,
    Cone,
    None,
}

/// The body of a building or of a part of it.
struct Mass {
    half: Vec2,
    /// The street, or what it stands on.
    foot: f32,
    base: f32,
    floors: u32,
    high: f32,
    top: f32,
    wall: (Stuff, Vec3),
    roof: Roof,
    /// How high the roof is, without a dome's lantern or the like.
    rise: f32,
    round: bool,
}

impl Mass {
    fn floor(&self, n: u32) -> f32 {
        self.foot + self.base + self.high * n as f32
    }
}

fn walls(said: Option<&mut Said>, times: &Times, seed: f32) -> (Stuff, Vec3) {
    let paint = |said: &mut Said, other: Vec3| match said.color() {
        Some(Value::Color(color)) => light(color),
        Some(Value::Word(Word::White)) => light(0xe6e1d3),
        Some(Value::Word(Word::Cream)) => light(0xd8caa4),
        Some(_) => times.paint(said.dice.roll()),
        None => other,
    };
    let Some(said) = said else {
        return (Stuff::Boards, times.paint(seed));
    };
    let words = [
        Word::Boards,
        Word::Bare,
        Word::Shingles,
        Word::Brick,
        Word::Stone,
        Word::Plaster,
        Word::Iron,
        Word::Earth,
        Word::Grass,
    ];
    let mut dice = said.dice;
    let (stuff, other) = match said.one_of(&words) {
        Some(Word::Bare) => (Stuff::Bare, light(0x8a7560)),
        Some(Word::Shingles) => (Stuff::Scales, times.paint(dice.roll())),
        Some(Word::Brick) => {
            let kinds = [0x8f4f3c, 0x7a4636, 0x9c6148, 0x6e4438, 0x96705a];
            (Stuff::Brick, light(kinds[(dice.roll() * 5.) as usize % 5]))
        }
        Some(Word::Stone) => (Stuff::Stone, light(0x9c9384)),
        Some(Word::Plaster) => (Stuff::Plaster, light(0xbdb29b)),
        Some(Word::Iron) => (Stuff::Metal, light(0x8b8a84)),
        Some(Word::Earth) => (Stuff::Earth, light(0x8a7a5c)),
        Some(Word::Grass) => (Stuff::Grass, light(0x77754a)),
        _ => (Stuff::Boards, times.paint(dice.roll())),
    };
    (stuff, paint(said, other))
}

fn roof_of(said: Option<&Said>) -> (Roof, f32) {
    let Some(said) = said else {
        return (Roof::Flat, 0.);
    };
    let pitch = said.number(Word::Pitch, 34., 3., 75.);
    let words = [
        (Word::Flat, Roof::Flat),
        (Word::Gable, Roof::Gable),
        (Word::Along, Roof::Along),
        (Word::Cross, Roof::Cross),
        (Word::Hip, Roof::Hip),
        (Word::Mansard, Roof::Mansard),
        (Word::Shed, Roof::Shed),
        (Word::Dome, Roof::Dome),
        (Word::Cone, Roof::Cone),
        (Word::Spire, Roof::Cone),
        (Word::None, Roof::None),
    ];
    let found = words.iter().find(|(word, _)| said.has(*word));
    (found.map_or(Roof::Flat, |(_, roof)| *roof), pitch)
}

fn rise(roof: Roof, half: Vec2, pitch: f32, high: Option<f32>) -> f32 {
    let slope = pitch.to_radians().tan();
    let wanted = match roof {
        Roof::Flat | Roof::None => return 0.,
        Roof::Gable => half.x * slope,
        Roof::Along | Roof::Cross => half.y * slope,
        Roof::Hip | Roof::Cone => half.min_element() * slope,
        Roof::Mansard => 2.7,
        Roof::Shed => half.y * 2. * slope,
        Roof::Dome => half.min_element(),
    };
    high.unwrap_or(wanted).clamp(0.2, 60.)
}

/// How much wider than high a wall of a mass is made, in numbers that a line can change.
fn mass(
    lines: &mut [Said],
    times: &Times,
    site: &Site,
    half: Vec2,
    foot: f32,
    main: Option<&Mass>,
) -> Mass {
    let at = |lines: &[Said], word| lines.iter().position(|said| said.about == word);
    let floors = at(lines, Word::Floors).map(|n| &lines[n]);
    let count = floors.and_then(|said| said.first(0)).unwrap_or(1.);
    let usual = if main.is_some() { 3.2 } else { 3.3 };
    let high = floors.map_or(usual, |said| said.number(Word::High, usual, 0.3, 30.));
    let base = at(lines, Word::Base)
        .and_then(|n| lines[n].first(0))
        .unwrap_or(if main.is_some() { 0. } else { 0.5 })
        .clamp(0., 12.);
    let (roof, pitch) = roof_of(at(lines, Word::Roof).map(|n| &lines[n]));
    let wanted = at(lines, Word::Roof).and_then(|n| lines[n].after(Word::High));
    let wall = match (at(lines, Word::Wall), main) {
        (None, Some(main)) => main.wall,
        (n, _) => walls(n.map(|n| &mut lines[n]), times, site.seed),
    };
    let floors = count.round().clamp(1., 20.) as u32;
    Mass {
        half,
        foot,
        base,
        floors,
        high,
        top: foot + base + high * floors as f32,
        wall,
        roof,
        rise: rise(roof, half, pitch, wanted),
        round: false,
    }
}

/// Only what is seen from afar, without making anything.
pub fn outline(plan: &Plan, times: &Times, seed: f32, half: Vec2) -> Outline {
    let site = Site {
        half,
        seed,
        single: true,
        beside: [0.; 2],
    };
    let mut lines: Vec<Said> = [
        Word::Floors,
        Word::Base,
        Word::Wall,
        Word::Roof,
        Word::Crown,
    ]
    .iter()
    .filter_map(|word| plan.about(seed, *word))
    .collect();
    let crown = lines.iter().find(|said| said.about == Word::Crown);
    let crown = crown.and_then(|said| said.first(0)).unwrap_or(0.45);
    let mass = mass(&mut lines, times, &site, half, 0., None);
    let flat = matches!(mass.roof, Roof::Flat | Roof::None);
    Outline {
        eaves: if flat { mass.top + crown } else { mass.top },
        top: if flat {
            mass.top + crown
        } else {
            mass.top + mass.rise
        },
        gable: mass.roof == Roof::Gable,
        stuff: mass.wall.0,
        color: mass.wall.1,
    }
}

/// A wall: the middle of its foot, the ways along it (to the right as seen from outside) and out,
/// and half its width.
#[derive(Clone, Copy)]
struct Face {
    at: Vec3,
    side: Vec3,
    out: Vec3,
    half: f32,
}

struct Grower<'a> {
    pieces: Vec<Piece>,
    trim: Vec3,
    roof: (Stuff, Vec3),
    /// Where the part that is being made stands, and its turn.
    place: Vec2,
    turn: f32,
    times: &'a Times,
}

fn faces(half: Vec2) -> [Face; 4] {
    let face = |side: Vec3, half: f32, deep: f32| {
        let out = side.cross(Vec3::Y);
        Face {
            at: out * deep,
            side,
            out,
            half,
        }
    };
    // In front, behind, and then the left and right side as seen from the street.
    [
        face(-Vec3::X, half.x, half.y),
        face(Vec3::X, half.x, half.y),
        face(-Vec3::Z, half.y, half.x),
        face(Vec3::Z, half.y, half.x),
    ]
}

impl Grower<'_> {
    fn add(&mut self, form: Form, at: Vec3, out: Vec3, half: Vec3, stuff: Stuff, color: Vec3) {
        self.tapered(form, at, out, half, (stuff, color), 0.);
    }

    /// `out` is where the front of the piece looks.
    fn tapered(
        &mut self,
        form: Form,
        at: Vec3,
        out: Vec3,
        half: Vec3,
        (stuff, color): (Stuff, Vec3),
        taper: f32,
    ) {
        if self.pieces.len() >= MOST {
            return;
        }
        let (sin, cos) = self.turn.sin_cos();
        let turned = |v: Vec3| Vec3::new(v.x * cos - v.z * sin, v.y, v.x * sin + v.z * cos);
        let out = turned(out);
        let at = turned(at) + Vec3::new(self.place.x, 0., self.place.y);
        self.pieces.push(Piece {
            form,
            at,
            out: Vec2::new(out.x, out.z),
            half: half.max(Vec3::splat(0.004)),
            stuff,
            taper: taper.clamp(0., 1.),
            color,
            trim: self.trim,
            mark: 0,
        });
    }

    fn mark(&mut self, mark: u8) {
        if let Some(piece) = self.pieces.last_mut() {
            piece.mark = mark;
        }
    }

    /// A box between two corners.
    fn block(&mut self, a: Vec3, b: Vec3, (stuff, color): (Stuff, Vec3)) {
        let half = (b - a).abs() / 2.;
        self.add(Form::Box, (a + b) / 2., -Vec3::Z, half, stuff, color);
    }

    /// A box on a wall, from `a` to `b` along it, up, and out of it.
    fn on(&mut self, face: &Face, a: Vec3, b: Vec3, (stuff, color): (Stuff, Vec3)) {
        let middle = (a + b) / 2.;
        let at = face.at + face.side * middle.x + Vec3::Y * middle.y + face.out * middle.z;
        self.add(Form::Box, at, face.out, (b - a).abs() / 2., stuff, color);
    }

    /// Something that hangs on a wall. Its middle is at `x` and `y`.
    fn hang(&mut self, face: &Face, form: Form, x: f32, y: f32, half: Vec2, color: (Stuff, Vec3)) {
        let at = face.at + face.side * x + Vec3::Y * y;
        self.add(form, at, face.out, half.extend(1.), color.0, color.1);
    }

    fn window(&mut self, face: &Face, form: Form, x: f32, foot: f32, size: Vec2) {
        let trim = (Stuff::Trim, self.trim);
        self.hang(face, form, x, foot + size.y / 2., size / 2., trim);
    }

    fn steps(
        &mut self,
        face: &Face,
        x: f32,
        high: f32,
        wide: f32,
        from: f32,
        stuff: (Stuff, Vec3),
    ) {
        let count = (high / 0.19).round().clamp(0., 24.) as u32;
        for n in 0..count {
            let top = high - 0.01 - n as f32 * (high / count as f32);
            self.on(
                face,
                Vec3::new(x - wide / 2., -3., from),
                Vec3::new(x + wide / 2., top, from + 0.3 + n as f32 * 0.28),
                stuff,
            );
        }
    }

    /// The moulding at the top of a wall. `y` is its upper edge.
    fn cornice(&mut self, face: &Face, y: f32, deep: f32, brackets: f32) {
        let v = Vec3::new;
        let (half, trim) = (face.half, (Stuff::Trim, self.trim));
        let high = (deep * 1.9).min(1.4);
        self.on(
            face,
            v(-half, y - high, 0.),
            v(half, y - high + 0.13, 0.08),
            trim,
        );
        self.on(face, v(-half, y - 0.3, 0.), v(half, y - 0.08, deep), trim);
        self.on(
            face,
            v(-half - 0.05, y - 0.08, 0.),
            v(half + 0.05, y + 0.06, deep + 0.12),
            trim,
        );
        let count = brackets.round().clamp(0., 80.) as u32;
        for n in 0..count {
            let x = -half
                + 0.16
                + (2. * half - 0.32) * n as f32 / count.saturating_sub(1).max(1) as f32;
            let at = face.at + face.side * x + Vec3::Y * (y - 0.3 - (high - 0.43) / 2.);
            let size = v(0.07, (high - 0.43) / 2., deep * 0.82);
            self.add(Form::Bracket, at, face.out, size, trim.0, trim.1);
        }
    }

    fn roof(&mut self, mass: &Mass, crown: f32, sides: f32) {
        let v = Vec3::new;
        let (half, y, wall) = (mass.half, mass.top, mass.wall);
        let (roof, trim) = (self.roof, (Stuff::Trim, self.trim));
        let over = 0.38;
        let pitched = |g: &mut Self, at: Vec3, half: Vec2, rise: f32, out: Vec3, front: f32| {
            let slope = rise / half.x;
            let middle = at + Vec3::Y * rise / 2.;
            g.add(
                Form::Wedge,
                middle,
                out,
                v(half.x, rise / 2., half.y),
                wall.0,
                wall.1,
            );
            let tall = (rise + over * slope) / 2.;
            let at = at + Vec3::Y * (rise - tall) + out * front / 2.;
            let size = v(half.x + over, tall, half.y + 0.15 + front / 2.);
            g.add(Form::Slopes, at, out, size, roof.0, roof.1);
        };
        let middle = Vec3::Y * y;
        match mass.roof {
            Roof::None => {}
            Roof::Flat => {
                let tar = (Stuff::Tar, light(0x6b665e));
                self.block(
                    v(-half.x, y - 0.1, -half.y),
                    v(half.x, y + 0.05, half.y),
                    tar,
                );
                for s in [-1f32, 1.] {
                    self.block(
                        v(s * half.x, y, -half.y),
                        v(s * (half.x - 0.2), y + sides, half.y),
                        wall,
                    );
                }
                self.block(
                    v(-half.x, y, half.y),
                    v(half.x, y + sides, half.y - 0.2),
                    wall,
                );
                if crown > 0. {
                    self.block(
                        v(-half.x, y, -half.y),
                        v(half.x, y + crown, 0.24 - half.y),
                        wall,
                    );
                }
            }
            Roof::Gable => pitched(self, middle, half, mass.rise, -Vec3::Z, 0.4),
            Roof::Along => {
                pitched(
                    self,
                    middle,
                    Vec2::new(half.y, half.x),
                    mass.rise,
                    Vec3::X,
                    0.15,
                );
            }
            Roof::Cross => {
                pitched(
                    self,
                    middle,
                    Vec2::new(half.y, half.x),
                    mass.rise,
                    Vec3::X,
                    0.15,
                );
                let wide = half.x * 0.42;
                let slope = mass.rise / half.y;
                let at = middle - Vec3::Z * half.y * 0.5 - Vec3::X * half.x * 0.4;
                pitched(
                    self,
                    at,
                    Vec2::new(wide, half.y * 0.5 + 0.05),
                    (wide * slope).max(1.),
                    -Vec3::Z,
                    0.3,
                );
            }
            Roof::Hip | Roof::Cone if mass.round => {
                let size = v(half.x + 0.25, mass.rise / 2., half.y + 0.25);
                let at = middle + Vec3::Y * mass.rise / 2.;
                self.tapered(Form::Round, at, -Vec3::Z, size, roof, 1.);
            }
            Roof::Cone => {
                let size = v(half.x + 0.2, mass.rise / 2., half.y + 0.2);
                let at = middle + Vec3::Y * mass.rise / 2.;
                self.tapered(Form::Box, at, -Vec3::Z, size, roof, 1.);
            }
            Roof::Hip => {
                let (out, size) = if half.x > half.y {
                    (Vec3::X, Vec2::new(half.y, half.x))
                } else {
                    (-Vec3::Z, half)
                };
                let size = size + 0.45;
                let at = middle + Vec3::Y * (mass.rise / 2. + 0.02);
                let taper = size.x / size.y;
                self.tapered(
                    Form::Wedge,
                    at,
                    out,
                    v(size.x, mass.rise / 2., size.y),
                    roof,
                    taper,
                );
                let edge = half + 0.47;
                self.block(
                    v(-edge.x, y - 0.14, -edge.y),
                    v(edge.x, y + 0.03, edge.y),
                    trim,
                );
            }
            Roof::Mansard => {
                let at = middle + Vec3::Y * mass.rise / 2.;
                let size = v(half.x + 0.05, mass.rise / 2., half.y + 0.05);
                self.add(Form::Mansard, at, -Vec3::Z, size, roof.0, roof.1);
            }
            Roof::Shed => {
                let at = middle + Vec3::Y * mass.rise / 2.;
                let size = v(half.x + 0.2, mass.rise / 2., half.y + 0.2);
                self.add(Form::Lean, at, -Vec3::Z, size, roof.0, roof.1);
            }
            Roof::Dome => {
                let size = v(half.x, mass.rise, half.y);
                self.add(Form::Dome, middle, -Vec3::Z, size, roof.0, roof.1);
            }
        }
    }
}

/// What is taken on the front of a building: from, to, and the first and last floor.
type Taken = (f32, f32, u32, u32);

fn is_free(taken: &[Taken], x: f32, half: f32, floor: u32) -> bool {
    taken.iter().all(|&(from, to, low, high)| {
        x + half <= from || x - half >= to || floor < low || floor > high
    })
}

pub fn grow(plan: &Plan, times: &Times, site: &Site) -> Vec<Piece> {
    let mut g = Grower {
        pieces: Vec::with_capacity(160),
        trim: Vec3::ONE,
        roof: (Stuff::Shingles, Vec3::ONE),
        place: Vec2::ZERO,
        turn: 0.,
        times,
    };
    let mut main: Option<Mass> = None;
    let mut back = Vec2::ZERO;
    for (n, part) in plan.parts(site.seed).enumerate() {
        let mut lines: Vec<Said> = part.collect();
        if n == 0 {
            g.colors(&mut lines, None, site.seed);
            // On the map a house and its front yard are one, so a yard or a porch takes its part.
            let mut half = site.half;
            if !site.single {
                let deep = lines.iter().filter_map(|said| match said.about {
                    Word::Fence => Some(said.number(Word::Deep, 3., 0.3, 40.)),
                    Word::Porch => Some(said.number(Word::Deep, 1.6, 0.6, 6.) + 0.6),
                    _ => None,
                });
                let yard = deep.fold(0., f32::max).min(half.y * 0.7);
                half.y -= yard / 2.;
                back.y = yard / 2.;
            }
            g.place = back;
            let body = mass(&mut lines, times, site, half, 0., None);
            g.build(&mut lines, &body, site);
            main = Some(body);
            continue;
        }
        // A part that this building does not have.
        let Some(at) = lines.iter().position(|said| said.about == Word::Part) else {
            continue;
        };
        let (Some(main), said) = (&main, &lines[at]) else {
            continue;
        };
        let size = said.values_after(Word::Size);
        let side = |n: usize, other: f32| size.map_or(other, |size| size[n]).clamp(0.3, 400.) / 2.;
        let half = Vec2::new(side(0, 3.), side(1, side(0, 3.) * 2.));
        // Metres from the middle, to the right as seen from the street, and back.
        let at = said.values_after(Word::At);
        let spot = at
            .unwrap_or(Vec2::ZERO)
            .clamp(Vec2::splat(-400.), Vec2::splat(400.));
        let foot = said.number(Word::From, 0., -20., 150.);
        g.place = Vec2::new(-spot.x, spot.y) + back;
        g.turn = said.number(Word::Turn, 0., -360., 360.).to_radians();
        let round = said.has(Word::Round);
        let own = Site {
            half,
            seed: site.seed,
            single: true,
            beside: [0.; 2],
        };
        let (trim, roof) = (g.trim, g.roof);
        g.colors(&mut lines, Some(main), site.seed);
        let mut body = mass(&mut lines, times, &own, half, foot, Some(main));
        body.round = round;
        g.build(&mut lines, &body, &own);
        (g.trim, g.roof) = (trim, roof);
    }
    g.pieces
}

impl Grower<'_> {
    /// Settles the colours of trim and roof.
    fn colors(&mut self, lines: &mut [Said], main: Option<&Mass>, seed: f32) {
        let find = |lines: &[Said], word| lines.iter().position(|said| said.about == word);
        let trim = find(lines, Word::Trim).map(|n| &mut lines[n]);
        if trim.is_some() || main.is_none() {
            self.trim = match trim.as_ref().and_then(|said| said.color()) {
                Some(Value::Color(color)) => light(color),
                Some(Value::Word(Word::Paint)) => {
                    self.times.paint(trim.map_or(0.5, |said| said.dice.roll()))
                }
                Some(Value::Word(Word::Cream)) => light(0xd3c8a8),
                Some(Value::Word(Word::Darker)) => light(0x4a3b2e),
                _ => light(0xdcd8cb),
            };
        }
        let roof = find(lines, Word::Roof).map(|n| &mut lines[n]);
        if let Some(said) = roof {
            let words = [
                Word::Slate,
                Word::Copper,
                Word::Iron,
                Word::Tar,
                Word::Shingles,
                Word::Painted,
            ];
            let (stuff, usual) = match said.one_of(&words) {
                Some(Word::Slate) => (Stuff::Shingles, 0x5b6068),
                Some(Word::Copper) => (Stuff::Metal, 0x6f8f80),
                Some(Word::Iron) => (Stuff::Metal, 0x83827c),
                Some(Word::Tar) => (Stuff::Tar, 0x6b665e),
                Some(Word::Painted) => (Stuff::Shingles, 0x7a4038),
                _ => {
                    let kinds = [0x7d6a58, 0x6a6058, 0x857460, 0x5f564e];
                    let luck = Dice::new(seed, 99).roll();
                    (Stuff::Shingles, kinds[(luck * 4.) as usize % 4])
                }
            };
            let color = match said.color() {
                Some(Value::Color(color)) => color,
                _ => usual,
            };
            self.roof = (stuff, light(color));
        }
    }

    fn build(&mut self, lines: &mut [Said], mass: &Mass, site: &Site) {
        let v = Vec3::new;
        let has = |lines: &[Said], word| lines.iter().any(|said| said.about == word);
        let (half, top, foot) = (mass.half, mass.top, mass.foot);
        let wall = mass.wall;
        let first = mass.floor(0);
        let stone = (Stuff::Stone, light(0x9a9182));
        let trim = (Stuff::Trim, self.trim);
        let wooden = matches!(wall.0, Stuff::Boards | Stuff::Scales);

        // The body on its foundation.
        let below = if foot > 0. { foot } else { -DOWN };
        let form = if mass.round { Form::Round } else { Form::Box };
        let tilt = lines.iter().find(|said| said.about == Word::Wall);
        let taper = tilt.map_or(0., |said| said.number(Word::Pitch, 0., 0., 89.));
        let taper = taper.to_radians().tan() * (top - first) / half.min_element();
        let body = |g: &mut Self, low: f32, high: f32, of: (Stuff, Vec3), taper: f32| {
            if high > low + 0.005 {
                let size = v(half.x, (high - low) / 2., half.y);
                g.tapered(form, Vec3::Y * (low + high) / 2., -Vec3::Z, size, of, taper);
            }
        };
        let plinth = if matches!(wall.0, Stuff::Earth | Stuff::Grass) {
            wall
        } else {
            stone
        };
        body(self, below, first.max(below), plinth, 0.);
        body(self, first, top, wall, taper);
        // Nobody paints the side that looks at the neighbour.
        if wooden && site.beside.iter().any(|high| *high > 2.) {
            self.mark(1);
        }

        let all = faces(half);
        let front = &all[0];
        let wide = front.half * 2.;
        let crown = lines.iter().find(|said| said.about == Word::Crown);
        let crown = crown
            .and_then(|said| said.first(0))
            .unwrap_or(0.45)
            .clamp(0., 5.);
        self.roof(mass, if mass.round { 0. } else { crown }, 0.4);

        let mut taken: Vec<Taken> = Vec::new();
        let mut is_shop = false;
        for said in lines.iter_mut() {
            match said.about {
                Word::Bay => self.bay(said, mass, front, &mut taken),
                Word::Door => self.door(said, mass, front, &mut taken),
                Word::Porch => self.porch(said, mass, front),
                Word::Shop => {
                    is_shop = true;
                    self.shop(said, mass, front);
                    taken.push((-front.half, front.half, 0, 0));
                }
                Word::Gates => {
                    let count = said.number(Word::Count, 1., 1., 60.) as u32;
                    let size = Vec2::new(
                        said.number(Word::Wide, 3., 0.8, 12.),
                        said.number(Word::High, 3.2, 1.5, 12.).min(top - first),
                    );
                    let at = said.number(Word::At, 0., -0.5, 0.5) * wide;
                    let color = (Stuff::Door, self.door_color(said));
                    let sides = if said.has(Word::Back) { 2 } else { 1 };
                    for face in &all[..sides] {
                        for n in 0..count {
                            let x = at
                                + ((n as f32 + 0.5) / count as f32 - 0.5)
                                    * (wide - 1.)
                                    * (count > 1) as u32 as f32;
                            self.hang(face, Form::Panels, x, first + size.y / 2., size / 2., color);
                            taken.push((x - size.x / 2., x + size.x / 2., 0, 0));
                        }
                    }
                }
                Word::Arcade => {
                    let count = said.number(Word::Count, 5., 1., 80.) as u32;
                    let each = wide / count as f32;
                    let from = said.number(Word::From, 0., 0., 19.) as u32;
                    let high = said.number(Word::High, mass.high * 0.9, 1., 30.);
                    let size = Vec2::new((each * 0.66).min(high * 0.9), high);
                    let inside = if said.has(Word::Glass) {
                        Stuff::Glass
                    } else {
                        Stuff::Dark
                    };
                    let sides = if said.has(Word::Back) { 4 } else { 1 };
                    for face in &all[..sides] {
                        let count = (face.half * 2. / each).round().max(1.) as u32;
                        for n in 0..count {
                            let x = ((n as f32 + 0.5) / count as f32 - 0.5) * face.half * 2.;
                            let y = mass.floor(from) + size.y / 2.;
                            self.hang(face, Form::Arch, x, y, size / 2., (inside, self.trim));
                        }
                    }
                    taken.push((
                        -front.half,
                        front.half,
                        from,
                        from + (high / mass.high) as u32,
                    ));
                }
                _ => {}
            }
        }
        for said in lines.iter_mut() {
            match said.about {
                Word::Cornice => {
                    let deep = said.first(0).unwrap_or(0.45).clamp(0.05, 3.);
                    let y = if mass.roof == Roof::Flat {
                        top + crown
                    } else {
                        top + 0.05
                    };
                    let each = said.number(Word::Brackets, 0., 0., 80.);
                    let sides = if said.has(Word::Back) { 4 } else { 1 };
                    for face in &all[..sides] {
                        self.cornice(face, y, deep, each * face.half / front.half);
                    }
                }
                Word::Bands => {
                    let sides = if said.has(Word::Back) { 4 } else { 1 };
                    for floor in 1..mass.floors {
                        let y = mass.floor(floor);
                        for face in &all[..sides] {
                            let h = face.half + 0.04;
                            let of = if wooden { trim } else { stone };
                            self.on(face, v(-h, y - 0.14, 0.), v(h, y + 0.1, 0.12), of);
                        }
                    }
                }
                Word::Pilasters => {
                    let count = said.number(Word::Count, 4., 2., 60.) as u32;
                    let of = if wooden { trim } else { stone };
                    for n in 0..count {
                        let x = (n as f32 / (count - 1) as f32 - 0.5) * (wide - 0.5);
                        self.on(front, v(x - 0.24, first, 0.), v(x + 0.24, top, 0.14), of);
                    }
                }
                Word::Columns if mass.round => {
                    // All around, as a dome stands on them.
                    let count = said.number(Word::Count, 16., 3., 60.) as u32;
                    let deep = said.number(Word::Deep, 1., 0.2, 8.);
                    let high = top - first;
                    let thick = (high * 0.05).clamp(0.1, 1.);
                    for n in 0..count {
                        let turn = n as f32 / count as f32 * std::f32::consts::TAU;
                        let out = v(turn.sin(), 0., -turn.cos());
                        let at = out * (half.x + deep) + Vec3::Y * (first + high / 2.);
                        self.add(
                            Form::Column,
                            at,
                            out,
                            v(thick, high / 2., thick),
                            trim.0,
                            trim.1,
                        );
                    }
                }
                Word::Columns => {
                    // A temple's front: columns on steps, and what they carry.
                    let count = said.number(Word::Count, 4., 2., 40.) as u32;
                    let high = said.number(Word::High, top - first, 1., 40.);
                    let deep = said.number(Word::Deep, 2.4, 0.5, 15.);
                    let span = wide * said.number(Word::Wide, 1., 0.1, 1.);
                    let at = said.number(Word::At, 0., -0.5, 0.5) * wide;
                    let thick = (high * 0.055).clamp(0.12, 1.);
                    for n in 0..count {
                        let x = at + (n as f32 / (count - 1) as f32 - 0.5) * (span - thick * 3.);
                        let place = front.at + front.side * x + front.out * (deep - thick * 1.4);
                        let size = v(thick, high / 2., thick);
                        self.add(
                            Form::Column,
                            place + Vec3::Y * (first + high / 2.),
                            front.out,
                            size,
                            trim.0,
                            trim.1,
                        );
                    }
                    let (a, b) = (at - span / 2., at + span / 2.);
                    let y = first + high;
                    self.on(front, v(a, y, 0.), v(b, y + high * 0.13, deep), trim);
                    self.on(front, v(a, -DOWN, 0.), v(b, first, deep), stone);
                    self.steps(front, at, first, span * 0.8, deep, stone);
                }
                Word::Pediment => {
                    let high = said.number(Word::High, wide * 0.1, 0.3, 12.);
                    let span = wide * said.number(Word::Wide, 0.5, 0.05, 1.);
                    let deep = said.number(Word::Deep, 0.5, 0.1, 15.);
                    let at = said.number(Word::At, 0., -0.5, 0.5) * wide;
                    let y = said.number(Word::From, top + crown - foot, 0., 100.) + foot;
                    let place = front.at
                        + front.side * at
                        + front.out * (deep / 2.)
                        + Vec3::Y * (y + high / 2.);
                    self.add(
                        Form::Wedge,
                        place,
                        front.out,
                        v(span / 2., high / 2., deep / 2.),
                        wall.0,
                        wall.1,
                    );
                    let size = v(span / 2. + 0.2, high / 2. + 0.05, deep / 2. + 0.2);
                    self.add(
                        Form::Slopes,
                        place + Vec3::Y * 0.05,
                        front.out,
                        size,
                        self.roof.0,
                        self.roof.1,
                    );
                }
                Word::Dormers => {
                    let count = said.number(Word::Count, 2., 1., 20.) as u32;
                    for n in 0..count {
                        let x = ((n as f32 + 0.5) / count as f32 - 0.5) * wide;
                        let inwards = if mass.roof == Roof::Mansard {
                            0.35
                        } else {
                            half.y * 0.45
                        };
                        let y = top
                            + if mass.roof == Roof::Mansard {
                                0.45
                            } else {
                                mass.rise * 0.28
                            };
                        let at = front.at + front.side * x - front.out * (inwards + 0.9)
                            + Vec3::Y * (y + 0.75);
                        self.add(Form::Box, at, front.out, v(0.62, 0.75, 1.1), wall.0, wall.1);
                        let roof = self.roof;
                        self.add(
                            Form::Wedge,
                            at + Vec3::Y * 1.05,
                            front.out,
                            v(0.78, 0.3, 1.2),
                            roof.0,
                            roof.1,
                        );
                        let face = Face {
                            at: front.at - front.out * (inwards - 0.2),
                            ..*front
                        };
                        self.window(&face, Form::Window, x, y + 0.2, Vec2::new(0.8, 1.15));
                    }
                }
                Word::Sign => {
                    let Some(text) = said.text().map(str::to_string) else {
                        continue;
                    };
                    let Some(mark) = self.times.texts.find_sign(&text) else {
                        continue;
                    };
                    self.sign(&text, mark, is_shop, mass, front, &mut said.dice);
                }
                Word::Advert | Word::Bills => self.papers(said, mass, site, &all),
                Word::Turret => self.turret(said, mass, front),
                Word::Chimney => {
                    let count = said.number(Word::Count, 1., 1., 12.) as u32;
                    for _ in 0..count {
                        let size =
                            Vec2::new(said.dice.between(0.25, 0.42), said.dice.between(0.3, 0.55));
                        let s = if said.dice.roll() < 0.5 { -1. } else { 1. };
                        let x = s * (half.x - size.x - 0.25).max(0.);
                        let z = said.dice.between(-0.5, 0.75) * half.y;
                        let high = top + mass.rise * 0.6 + said.dice.between(1.1, 2.);
                        let brick = (Stuff::Brick, light(0x85503e));
                        self.block(
                            v(x - size.x, top - 1., z - size.y),
                            v(x + size.x, high, z + size.y),
                            brick,
                        );
                        let (a, b) = (size.x + 0.07, size.y + 0.07);
                        self.block(
                            v(x - a, high - 0.3, z - b),
                            v(x + a, high - 0.12, z + b),
                            brick,
                        );
                        let pot = (Stuff::Brick, light(0xa06a50));
                        for p in [-0.5, 0.5] {
                            let at = v(x, high + 0.18, z + p * size.y);
                            self.add(Form::Round, at, -Vec3::Z, v(0.1, 0.2, 0.1), pot.0, pot.1);
                        }
                    }
                }
                Word::Clock => {
                    let wide = said.number(Word::Wide, 2., 0.3, 10.) / 2.;
                    let y = top - wide - 0.4;
                    let y = said.after(Word::At).map_or(y, |at| foot + at);
                    for face in &all {
                        let at = face.at + Vec3::Y * y;
                        self.add(
                            Form::Plate,
                            at,
                            face.out,
                            v(wide, wide, 0.12),
                            Stuff::Clock,
                            light(0xe9e4d2),
                        );
                        self.add(
                            Form::Plate,
                            at,
                            face.out,
                            v(wide * 1.1, wide * 1.1, 0.08),
                            trim.0,
                            trim.1,
                        );
                    }
                }
                Word::Flag => {
                    let high = said.number(Word::High, 9., 2., 40.);
                    let y = if mass.roof == Roof::None {
                        foot
                    } else {
                        top + mass.rise
                    };
                    self.add(
                        Form::Round,
                        Vec3::Y * (y + high / 2.),
                        -Vec3::Z,
                        v(0.07, high / 2., 0.07),
                        trim.0,
                        light(0xd8d4c8),
                    );
                    let cloth = (Stuff::Canvas, light(0xa63a32));
                    self.add(
                        Form::Box,
                        v(1.25, y + high - 0.8, 0.),
                        -Vec3::Z,
                        v(1.2, 0.7, 0.015),
                        cloth.0,
                        cloth.1,
                    );
                    self.mark(2);
                }
                Word::Figure => {
                    // A statue: seen from below, no more than its outline.
                    let high = said.number(Word::High, 3., 0.5, 12.);
                    let y = top + mass.rise;
                    let metal = (Stuff::Metal, light(0x8f8a7c));
                    self.tapered(
                        Form::Round,
                        Vec3::Y * (y + high * 0.38),
                        -Vec3::Z,
                        v(high * 0.15, high * 0.38, high * 0.13),
                        metal,
                        0.45,
                    );
                    self.add(
                        Form::Round,
                        Vec3::Y * (y + high * 0.84),
                        -Vec3::Z,
                        v(high * 0.055, high * 0.08, high * 0.06),
                        metal.0,
                        metal.1,
                    );
                    self.add(
                        Form::Box,
                        v(-high * 0.1, y + high * 0.86, 0.),
                        -Vec3::Z,
                        v(high * 0.02, high * 0.2, high * 0.02),
                        metal.0,
                        metal.1,
                    );
                }
                Word::Tank => {
                    let wide = said.number(Word::Wide, 2.4, 0.8, 8.) / 2.;
                    let x = said.dice.between(-0.5, 0.5) * (half.x - wide);
                    let z = said.dice.between(0., 0.8) * (half.y - wide);
                    let y = top + mass.rise * 0.5 + 0.1;
                    let wood = (Stuff::Bare, light(0x7f6a55));
                    for (a, b) in [(-1., -1.), (1., -1.), (-1., 1.), (1., 1.)] {
                        let at = v(x + a * wide * 0.6, y + 1., z + b * wide * 0.6);
                        self.add(Form::Box, at, -Vec3::Z, v(0.09, 1., 0.09), wood.0, wood.1);
                    }
                    self.tapered(
                        Form::Round,
                        v(x, y + 2. + wide, z),
                        -Vec3::Z,
                        v(wide, wide, wide),
                        wood,
                        0.06,
                    );
                    self.tapered(
                        Form::Round,
                        v(x, y + 2. + wide * 2.25, z),
                        -Vec3::Z,
                        v(wide, wide * 0.25, wide),
                        wood,
                        1.,
                    );
                }
                Word::Gun => {
                    let long = said.number(Word::Wide, 3.4, 1., 9.);
                    let count = said.number(Word::Count, 1., 1., 20.) as u32;
                    let iron = (Stuff::Metal, light(0x3a3a3c));
                    for n in 0..count {
                        let x = ((n as f32 + 0.5) / count as f32 - 0.5) * wide;
                        let at = v(x, top + 1.15, -half.y * 0.2);
                        self.add(
                            Form::Barrel,
                            at,
                            -Vec3::Z,
                            v(long * 0.14, long * 0.14, long / 2.),
                            iron.0,
                            iron.1,
                        );
                        let wood = (Stuff::Bare, light(0x66584a));
                        for s in [-1f32, 1.] {
                            let at = v(x + s * long * 0.14, top + 0.55, 0.);
                            self.tapered(
                                Form::Box,
                                at,
                                -Vec3::Z,
                                v(0.1, 0.55, long * 0.34),
                                wood,
                                0.25,
                            );
                        }
                    }
                }
                Word::Piles => {
                    let wood = (Stuff::Bare, light(0x5c5045));
                    let each = said.number(Word::Every, 4., 2., 20.);
                    let steps = |half: f32| (half * 2. / each).ceil().min(60.) as i32;
                    let (across, back) = (steps(half.x), steps(half.y));
                    for a in 0..=across {
                        for b in 0..=back {
                            if a % across.max(1) != 0 && b % back.max(1) != 0 {
                                continue;
                            }
                            let x = (a as f32 / across.max(1) as f32 * 2. - 1.) * (half.x - 0.2);
                            let z = (b as f32 / back.max(1) as f32 * 2. - 1.) * (half.y - 0.2);
                            self.add(
                                Form::Round,
                                v(x, -2.8, z),
                                -Vec3::Z,
                                v(0.19, 3., 0.19),
                                wood.0,
                                wood.1,
                            );
                        }
                    }
                }
                Word::Fence => self.fence(said, half),
                Word::Balcony => {
                    let floor = said.number(Word::From, 1., 0., 19.) as u32;
                    let deep = said.number(Word::Deep, 1.1, 0.4, 3.);
                    let span = wide * said.number(Word::Wide, 1., 0.1, 1.) / 2.;
                    let at = said.number(Word::At, 0., -0.5, 0.5) * wide;
                    let y = mass.floor(floor);
                    let of = match said.color() {
                        Some(Value::Color(color)) => (Stuff::Trim, light(color)),
                        _ => trim,
                    };
                    self.on(front, v(at - span, y - 0.16, 0.), v(at + span, y, deep), of);
                    self.rail(front, at - span, at + span, y, deep, of);
                }
                _ => {}
            }
        }
        if !matches!(wall.0, Stuff::Earth | Stuff::Grass) {
            self.windows(lines, mass, site, &all, &taken, is_shop);
        }
        // Boards at the corners of wooden houses.
        if wooden && !mass.round && top - first > 2. && !has(lines, Word::Pilasters) {
            for s in [-1f32, 1.] {
                let x = s * (front.half - 0.1);
                self.on(front, v(x - 0.1, first, 0.), v(x + 0.1, top, 0.055), trim);
            }
        }
        // What hangs on a wall that nobody dresses up.
        for (face, beside) in all[2..].iter().zip(site.beside) {
            if has(lines, Word::Pipes) && beside < top - 1. && !mass.round {
                let mut dice = Dice::new(site.seed, 7 + (face.side.z > 0.) as u32);
                let iron = (Stuff::Metal, light(0x77716a));
                for _ in 0..1 + (dice.roll() * 2.) as u32 {
                    let x = dice.between(-0.75, 0.85) * face.half;
                    let low = beside.max(first) + dice.between(0., 2.);
                    let at = face.at
                        + face.side * x
                        + face.out * 0.09
                        + Vec3::Y * (low + top + 1.1) / 2.;
                    self.add(
                        Form::Round,
                        at,
                        face.out,
                        v(0.055, (top + 1.1 - low) / 2., 0.055),
                        iron.0,
                        iron.1,
                    );
                }
            }
        }
    }

    /// A shop's name on the board above its windows, or on a board of its own.
    fn sign(
        &mut self,
        text: &str,
        mark: u8,
        is_shop: bool,
        mass: &Mass,
        front: &Face,
        dice: &mut Dice,
    ) {
        let v = Vec3::new;
        // As wide as its letters need.
        let long = text.chars().count() as f32;
        let most = front.half * 2. - 0.5;
        let (y, high) = match is_shop {
            true => (
                (mass.high + mass.floor(0) - 0.55).clamp(2.4, 5.5) + 0.22,
                0.52,
            ),
            false => (mass.floor(0) + (mass.high - 0.55).max(2.8), 0.7),
        };
        let wide = (long * high * 0.62 + 0.4).min(most);
        let high = high.min(wide * 0.3);
        let of = if is_shop { 0.235 } else { 0.1 };
        let at = front.at + Vec3::Y * y + front.out * of;
        let kinds = [0xd9c88f, 0xe0dcc8, 0xcfa64a, 0xe6e0cc];
        let color = light(kinds[(dice.roll() * 4.) as usize % 4]);
        self.add(
            Form::Box,
            at,
            front.out,
            v(wide / 2., high / 2., 0.012),
            Stuff::Sign,
            color,
        );
        self.mark(mark);
        if !is_shop {
            let board = light([0x2c2a26, 0x3a2f26, 0x27332c][(dice.roll() * 3.) as usize % 3]);
            let at = front.at + Vec3::Y * y + front.out * 0.05;
            self.add(
                Form::Box,
                at,
                front.out,
                v(wide / 2. + 0.08, high / 2. + 0.08, 0.045),
                Stuff::Trim,
                board,
            );
        }
        // Another one across the walk, for who comes along the street.
        if is_shop && dice.roll() < 0.4 {
            let x = front.half * if dice.roll() < 0.5 { -0.8 } else { 0.8 };
            let y = y + 1.15;
            let wide = (wide * 0.5).clamp(0.9, 1.8);
            let high = (wide / (long * 0.62 + 0.4)).clamp(0.16, 0.42);
            let at = front.at + front.side * x + front.out * (wide / 2. + 0.3) + Vec3::Y * y;
            let board = light(0x33291f);
            self.add(
                Form::Box,
                at,
                front.side,
                v(wide / 2. + 0.05, high / 2. + 0.05, 0.03),
                Stuff::Trim,
                board,
            );
            self.add(
                Form::Box,
                at,
                front.side,
                v(wide / 2., high / 2., 0.036),
                Stuff::Sign,
                color,
            );
            self.mark(mark);
            self.on(
                front,
                v(x - 0.02, y + high / 2. + 0.06, 0.),
                v(x + 0.02, y + high / 2. + 0.1, wide + 0.4),
                (Stuff::Metal, light(0x2a2826)),
            );
        }
    }

    /// Advertisements on walls that nobody has built against: painted ones above, pasted ones below.
    fn papers(&mut self, said: &mut Said, mass: &Mass, site: &Site, all: &[Face; 4]) {
        let v = Vec3::new;
        let own = said
            .text()
            .and_then(|text| self.times.texts.find_advert(text));
        let count = self.times.texts.adverts();
        for (face, beside) in all[2..].iter().zip(site.beside) {
            if mass.round || count == 0 {
                continue;
            }
            let low = beside.max(mass.foot + mass.base) + 0.3;
            let room = mass.top - low - 0.3;
            if said.about == Word::Bills || beside < 2. && said.dice.roll() < 0.5 {
                // Pasted over each other, as high as a man on a ladder reaches.
                if beside < 1. && mass.top > 3.5 {
                    let wide = said.dice.between(0.3, 0.8) * face.half;
                    let high = said.dice.between(1.1, 1.75);
                    let x = said.dice.between(-1., 1.) * (face.half - wide - 0.3);
                    let at = face.at + face.side * x + Vec3::Y * (high + 0.45) + face.out * 0.012;
                    self.add(
                        Form::Box,
                        at,
                        face.out,
                        v(wide, high, 0.012),
                        Stuff::Bills,
                        Vec3::ONE,
                    );
                }
                if said.about == Word::Bills {
                    continue;
                }
            }
            if room < 2.2 || said.dice.roll() < 0.25 {
                continue;
            }
            let wide =
                (face.half * 2. - 1.2).min(room * 1.9).min(12.) * said.dice.between(0.72, 1.);
            let high = wide * 0.5;
            let x = (face.half - wide / 2. - 0.5) * said.dice.between(-1., 1.);
            let y =
                mass.top - 0.35 - high / 2. - said.dice.between(0., 0.35) * (room - high).max(0.);
            let at = face.at + face.side * x + Vec3::Y * y + face.out * 0.004;
            let grounds = [0xd9d2bb, 0x26241f, 0x2f4257, 0xc9a04a, 0x7c2f24, 0x33452f];
            let ground = light(grounds[(said.dice.roll() * 6.) as usize % 6]);
            let mark = own.unwrap_or((said.dice.roll() * count as f32) as u8);
            self.add(
                Form::Box,
                at,
                face.out,
                v(wide / 2., high / 2., 0.006),
                Stuff::Advert,
                ground,
            );
            self.mark(mark | ((mass.wall.0 == Stuff::Brick) as u8 * 128));
        }
    }

    fn door_color(&self, said: &mut Said) -> Vec3 {
        match said.color() {
            Some(Value::Color(color)) => light(color),
            _ => {
                let kinds = [0x3b4a38, 0x6b2f26, 0x54382a, 0x2f3c4c, 0x4b3a2c, 0x6d5a44];
                light(kinds[(said.dice.roll() * 6.) as usize % 6])
            }
        }
    }

    fn bay(&mut self, said: &mut Said, mass: &Mass, front: &Face, taken: &mut Vec<Taken>) {
        let v = Vec3::new;
        let all = front.half * 2.;
        let wide = said.number(Word::Wide, 2.9, 1., 8.).min(all * 0.7);
        let deep = said.number(Word::Deep, 0.9, 0.2, 2.5);
        let most = (front.half - wide / 2. - 0.12).max(0.);
        let x = (said.number(Word::At, -0.22, -0.5, 0.5) * all).clamp(-most, most);
        let from = (said.number(Word::From, 0., 0., 19.) as u32).min(mass.floors - 1);
        let to = (said.number(Word::To, 19., 0., 19.) as u32).clamp(from, mass.floors - 1);
        taken.push((x - wide / 2. - 0.15, x + wide / 2. + 0.15, from, to));
        let round = said.has(Word::Round);
        let square = said.has(Word::Square);
        let (low, high) = (
            mass.floor(from),
            mass.floor(to + 1) - if mass.roof == Roof::Flat { 0. } else { 0.25 },
        );
        let at = front.at + front.side * x;
        let form = if round {
            Form::Round
        } else if square {
            Form::Box
        } else {
            Form::Bay
        };
        let size = |more: f32, y: f32| v(wide / 2. + more, y, deep + more);
        let ring = |g: &mut Self, y: f32, high: f32, more: f32, of: (Stuff, Vec3)| {
            g.add(
                form,
                at + Vec3::Y * (y + high / 2.),
                front.out,
                size(more, high / 2.),
                of.0,
                of.1,
            );
        };
        let trim = (Stuff::Trim, self.trim);
        ring(self, low, high - low, 0., mass.wall);
        if from == 0 {
            let stone = (Stuff::Stone, light(0x9a9182));
            ring(self, -DOWN, low + DOWN, 0.02, stone);
        } else {
            ring(self, low - 0.16, 0.16, -0.1, trim);
        }
        for floor in from..=to {
            ring(self, mass.floor(floor) - 0.1, 0.2, 0.07, trim);
        }
        ring(self, high - 0.3, 0.2, 0.06, trim);
        ring(self, high - 0.1, 0.14, 0.22, trim);
        // Its windows: one or two ahead, and one on each slanted side.
        let tall = (mass.high * 0.6).min(2.3);
        let hooded = if said.has(Word::Hooded) {
            Form::Hooded
        } else if said.has(Word::Arched) {
            Form::Arched
        } else {
            Form::Window
        };
        let flat = if round {
            wide * 0.42
        } else if square {
            wide
        } else {
            wide - 1.44
        };
        let ahead = Face {
            at: front.at + front.out * deep,
            ..*front
        };
        for floor in from..=to {
            let y = mass.floor(floor) + mass.high * 0.21;
            let count = if flat > 2.1 { 2 } else { 1 };
            let each = flat / count as f32;
            for n in 0..count {
                let at = x + (n as f32 + 0.5) * each - flat / 2.;
                self.window(
                    &ahead,
                    hooded,
                    at,
                    y,
                    Vec2::new((each - 0.42).clamp(0.4, 1.15), tall),
                );
            }
            for s in [-1f32, 1.] {
                let (place, out) = if square {
                    if deep < 0.75 {
                        continue;
                    }
                    (
                        front.side * (x + s * wide / 2.) + front.out * deep / 2.,
                        front.side * s,
                    )
                } else if round {
                    let out = (front.side * s * 0.78 + front.out * 0.62).normalize();
                    (
                        front.side * (x + s * wide / 2. * 0.78) + front.out * deep * 0.62,
                        out,
                    )
                } else {
                    let out = (front.side * s * deep + front.out * 0.72).normalize();
                    (
                        front.side * (x + s * (wide / 2. - 0.36)) + front.out * deep / 2.,
                        out,
                    )
                };
                let face = Face {
                    at: front.at + place,
                    side: Vec3::Y.cross(out),
                    out,
                    half: 1.,
                };
                let narrow = if square {
                    (deep - 0.35).clamp(0.3, 0.8)
                } else {
                    0.56
                };
                self.window(&face, Form::Window, 0., y, Vec2::new(narrow, tall));
            }
        }
    }

    fn door(&mut self, said: &mut Said, mass: &Mass, front: &Face, taken: &mut Vec<Taken>) {
        let v = Vec3::new;
        let double = said.has(Word::Double);
        let wide = said.number(Word::Wide, if double { 1.5 } else { 1. }, 0.7, 5.);
        let high = said.number(Word::High, 2.25, 1.8, 6.).min(mass.high - 0.3);
        let most = (front.half - wide / 2. - 0.3).max(0.);
        let x = (said.number(Word::At, 0.28, -0.5, 0.5) * front.half * 2.).clamp(-most, most);
        let y = mass.floor(0);
        taken.push((x - wide / 2. - 0.3, x + wide / 2. + 0.3, 0, 0));
        let color = self.door_color(said);
        let trim = (Stuff::Trim, self.trim);
        let leaves = if double { 2 } else { 1 };
        let each = wide / leaves as f32;
        for n in 0..leaves {
            let at = x + (n as f32 + 0.5) * each - wide / 2.;
            self.hang(
                front,
                Form::Panels,
                at,
                y + high / 2.,
                Vec2::new(each, high) / 2.,
                (Stuff::Door, color),
            );
        }
        // The pane above it.
        self.on(
            front,
            v(x - wide / 2., y + high + 0.14, 0.),
            v(x + wide / 2., y + high + 0.5, 0.05),
            (Stuff::Glass, self.trim),
        );
        let hood = y + (high + 0.55).min(mass.high - 0.2);
        if said.has(Word::Hooded) || said.has(Word::Pediment) {
            self.on(
                front,
                v(x - wide / 2. - 0.35, hood, 0.),
                v(x + wide / 2. + 0.35, hood + 0.2, 0.75),
                trim,
            );
            for s in [-1f32, 1.] {
                let at =
                    front.at + front.side * (x + s * (wide / 2. + 0.2)) + Vec3::Y * (hood - 0.35);
                self.add(
                    Form::Bracket,
                    at,
                    front.out,
                    v(0.08, 0.35, 0.6),
                    trim.0,
                    trim.1,
                );
            }
            if said.has(Word::Pediment) {
                let at = front.at + front.side * x + front.out * 0.38 + Vec3::Y * (hood + 0.48);
                self.add(
                    Form::Wedge,
                    at,
                    front.out,
                    v(wide / 2. + 0.4, 0.28, 0.4),
                    trim.0,
                    trim.1,
                );
            }
        } else {
            self.on(
                front,
                v(x - wide / 2. - 0.16, hood, 0.),
                v(x + wide / 2. + 0.16, hood + 0.16, 0.2),
                trim,
            );
        }
        if !said.has(Word::None) && y > 0.2 {
            let stone = said.has(Word::Stone);
            let of = if stone {
                (Stuff::Stone, light(0x9a9182))
            } else {
                (Stuff::Bare, light(0x93816b))
            };
            self.steps(front, x, y, wide + 0.7, 0.55, of);
            self.on(
                front,
                v(x - wide / 2. - 0.35, -3., 0.),
                v(x + wide / 2. + 0.35, y - 0.02, 0.6),
                of,
            );
        }
    }

    fn rail(&mut self, face: &Face, a: f32, b: f32, y: f32, deep: f32, of: (Stuff, Vec3)) {
        let half = (b - a) / 2.;
        let count = (half / 1.).round().max(1.) as u32;
        for n in 0..count {
            let x = a + (n as f32 + 0.5) * 2. * half / count as f32;
            let at = face.at + face.side * x + face.out * (deep - 0.05) + Vec3::Y * (y + 0.47);
            self.add(
                Form::Pickets,
                at,
                face.out,
                Vec3::new(half / count as f32, 0.46, 0.03),
                of.0,
                of.1,
            );
        }
    }

    fn porch(&mut self, said: &mut Said, mass: &Mass, front: &Face) {
        let v = Vec3::new;
        let all = front.half * 2.;
        let span = all * said.number(Word::Wide, 1., 0.1, 1.);
        let deep = said.number(Word::Deep, 1.6, 0.6, 6.);
        let x = (said.number(Word::At, 0., -0.5, 0.5) * all)
            .clamp(span / 2. - front.half, front.half - span / 2.);
        let floors = said
            .number(Word::Floors, 1., 1., 5.)
            .min(mass.floors as f32) as u32;
        let y = mass.floor(0);
        let (a, b) = (x - span / 2., x + span / 2.);
        let trim = (Stuff::Trim, self.trim);
        let wood = (Stuff::Bare, light(0x93816b));
        self.on(
            front,
            v(a, -DOWN, 0.1),
            v(b, y - 0.12, deep - 0.1),
            (Stuff::Dark, light(0x3c352d)),
        );
        self.on(front, v(a, y - 0.16, 0.), v(b, y, deep), wood);
        let posts = said.number(Word::Posts, (span / 2.2).round() + 1., 2., 40.) as u32;
        for floor in 0..floors {
            let y = mass.floor(floor);
            let high = mass.high - 0.35;
            for n in 0..posts {
                let x = a + 0.12 + (span - 0.24) * n as f32 / (posts - 1).max(1) as f32;
                let at = front.at
                    + front.side * x
                    + front.out * (deep - 0.14)
                    + Vec3::Y * (y + high / 2.);
                self.add(
                    Form::Column,
                    at,
                    front.out,
                    v(0.075, high / 2., 0.075),
                    trim.0,
                    trim.1,
                );
            }
            self.on(
                front,
                v(a, y + high - 0.22, deep - 0.24),
                v(b, y + high, deep),
                trim,
            );
            if floor > 0 {
                self.on(front, v(a, y - 0.14, 0.), v(b, y, deep), wood);
            }
            if floor > 0 || y > 0.7 {
                let gap = if floor == 0 { 0.8 } else { 0. };
                let gate = said
                    .after(Word::Steps)
                    .map_or(x, |at| at.clamp(-0.5, 0.5) * all);
                if gate - gap > a + 0.4 {
                    self.rail(front, a, gate - gap, y, deep, trim);
                }
                if gate + gap < b - 0.4 {
                    self.rail(front, gate + gap, b, y, deep, trim);
                }
            }
        }
        let gate = said
            .after(Word::Steps)
            .map_or(x, |at| at.clamp(-0.5, 0.5) * all);
        self.steps(front, gate, y, 1.5, deep, wood);
        let low = mass.floor(floors - 1) + mass.high - 0.35;
        let rise = (deep * 0.3).clamp(0.25, 1.2);
        let at = front.at + front.side * x + front.out * deep / 2. + Vec3::Y * (low + rise / 2.);
        let roof = self.roof;
        self.add(
            Form::Lean,
            at,
            front.out,
            v(span / 2. + 0.12, rise / 2., deep / 2. + 0.1),
            roof.0,
            roof.1,
        );
    }

    fn shop(&mut self, said: &mut Said, mass: &Mass, front: &Face) {
        let v = Vec3::new;
        let (half, trim) = (front.half, (Stuff::Trim, self.trim));
        let panes = said.number(Word::Count, (half / 1.2).round(), 1., 24.) as u32;
        let high = (mass.high + mass.floor(0) - 0.55).clamp(2.4, 5.5);
        let paint = self.door_color(said);
        let each = (half * 2. - 0.3) / panes as f32;
        let door = (said.dice.roll() * panes as f32) as u32;
        for n in 0..panes {
            let x = -half + 0.15 + each * (n as f32 + 0.5);
            if n == door {
                let wide = (each - 0.2).min(1.5);
                self.hang(
                    front,
                    Form::Panels,
                    x,
                    1.15,
                    Vec2::new(wide / 2., 1.15),
                    (Stuff::Door, paint),
                );
                self.on(
                    front,
                    v(x - each / 2., 2.45, 0.),
                    v(x + each / 2., high, 0.05),
                    (Stuff::Glass, trim.1),
                );
            } else {
                self.hang(
                    front,
                    Form::Shop,
                    x,
                    high / 2.,
                    Vec2::new(each / 2., high / 2.),
                    (Stuff::Trim, paint),
                );
            }
        }
        // The long board above it, where the name stands.
        self.on(
            front,
            v(-half, high, 0.),
            v(half, high + 0.62, 0.22),
            (Stuff::Trim, paint),
        );
        self.on(
            front,
            v(-half, high + 0.62, 0.),
            v(half, high + 0.74, 0.36),
            trim,
        );
        if said.has(Word::Awning) {
            let colors = [0xb9ab8c, 0x8f3b30, 0x4d5f4a, 0xa9986f, 0x9c8a6a];
            let color = light(colors[(said.dice.roll() * 5.) as usize % 5]);
            let deep = said.dice.between(1.3, 2.);
            let drop = said.dice.between(0.7, 1.);
            let at = front.at + front.out * (deep / 2. + 0.2) + Vec3::Y * (high - drop / 2. - 0.05);
            self.add(
                Form::Lean,
                at,
                front.out,
                v(half - 0.1, drop / 2., deep / 2.),
                Stuff::Canvas,
                color,
            );
        }
    }

    fn turret(&mut self, said: &mut Said, mass: &Mass, front: &Face) {
        let v = Vec3::new;
        let radius = said.number(Word::Wide, 2.8, 1., 9.) / 2.;
        let s = if said.has(Word::Left) { -1. } else { 1. };
        let from = said.number(Word::From, 0., 0., 19.) as u32;
        let low = mass.floor(from.min(mass.floors - 1));
        let high = mass.top + said.number(Word::High, 1.6, 0., 12.);
        let at =
            front.at + front.side * s * (front.half - radius * 0.75) - front.out * radius * 0.45;
        let trim = (Stuff::Trim, self.trim);
        let ring = |g: &mut Self, a: f32, b: f32, more: f32, of: (Stuff, Vec3)| {
            let size = v(radius + more, (b - a) / 2., radius + more);
            g.add(
                Form::Round,
                at + Vec3::Y * (a + b) / 2.,
                front.out,
                size,
                of.0,
                of.1,
            );
        };
        ring(
            self,
            if from == 0 { -DOWN } else { low },
            high,
            0.,
            mass.wall,
        );
        ring(self, high - 0.35, high + 0.05, 0.14, trim);
        for floor in from.max(1)..=mass.floors {
            let y = mass.floor(floor);
            ring(self, y - 0.1, y + 0.1, 0.06, trim);
        }
        let rise = radius * said.number(Word::Pitch, 60., 15., 80.).to_radians().tan();
        let roof = self.roof;
        let size = v(radius + 0.3, rise / 2., radius + 0.3);
        if said.has(Word::Dome) {
            self.add(
                Form::Dome,
                at + Vec3::Y * high,
                front.out,
                v(radius + 0.1, radius * 1.1, radius + 0.1),
                roof.0,
                roof.1,
            );
        } else {
            self.tapered(
                Form::Round,
                at + Vec3::Y * (high + rise / 2.),
                front.out,
                size,
                roof,
                1.,
            );
            self.add(
                Form::Round,
                at + Vec3::Y * (high + rise),
                front.out,
                v(0.05, 0.5, 0.05),
                trim.0,
                trim.1,
            );
        }
        for floor in from..mass.floors {
            let y = mass.floor(floor) + mass.high * 0.24;
            for turn in [-0.9f32, 0., 0.9] {
                let out = front.out * turn.cos() + front.side * turn.sin();
                let face = Face {
                    at: at + out * radius,
                    side: Vec3::Y.cross(out),
                    out,
                    half: 1.,
                };
                self.window(&face, Form::Window, 0., y, Vec2::new(0.7, mass.high * 0.55));
            }
        }
    }

    fn fence(&mut self, said: &mut Said, half: Vec2) {
        let high = said.first(0).unwrap_or(1.1).clamp(0.3, 4.) / 2.;
        let deep = said.number(Word::Deep, 3., 0.3, 40.);
        let more = said.number(Word::Wide, 0., 0., 40.);
        let hedge = said.has(Word::Hedge);
        let form = if said.has(Word::Picket) {
            Form::Pickets
        } else {
            Form::Box
        };
        let of = match (said.color(), hedge) {
            (Some(Value::Color(color)), _) => (Stuff::Trim, light(color)),
            (_, true) => (Stuff::Grass, light(0x3f4a2c)),
            _ if form == Form::Pickets => (Stuff::Trim, self.trim),
            _ => (Stuff::Bare, light(0x85725d)),
        };
        let wide = half.x + more;
        let thick = if hedge { 0.4 } else { 0.05 };
        let line = |g: &mut Self, from: Vec2, to: Vec2, gate: bool| {
            let way = (to - from).normalize_or_zero();
            let long = from.distance(to);
            let count = (long / 2.).round().clamp(1., 60.) as u32;
            for n in 0..count {
                if gate && n == count / 2 {
                    continue;
                }
                let at = from + way * (n as f32 + 0.5) * long / count as f32;
                let out = Vec3::new(-way.y, 0., way.x);
                let size = Vec3::new(long / count as f32 / 2., high + 0.6, thick);
                if form == Form::Pickets {
                    let size = Vec3::new(size.x, high, thick);
                    g.add(form, Vec3::new(at.x, high, at.y), out, size, of.0, of.1);
                } else {
                    g.add(
                        form,
                        Vec3::new(at.x, high - 0.6, at.y),
                        out,
                        size,
                        of.0,
                        of.1,
                    );
                }
            }
        };
        let z = -half.y - deep;
        line(self, Vec2::new(wide, z), Vec2::new(-wide, z), true);
        for x in [-wide, wide] {
            line(
                self,
                Vec2::new(x, z),
                Vec2::new(x, if more > 0. { half.y } else { -half.y }),
                false,
            );
        }
    }

    fn windows(
        &mut self,
        lines: &mut [Said],
        mass: &Mass,
        site: &Site,
        all: &[Face; 4],
        taken: &[Taken],
        is_shop: bool,
    ) {
        let find = |word| lines.iter().position(|said| said.about == word);
        let mut dice = Dice::new(site.seed, 31);
        let (mut form, mut every, mut size, mut none, mut from) =
            (Form::Window, 2.2, Vec2::new(0.95, 1.85), false, 0);
        if let Some(n) = find(Word::Windows) {
            let said = &lines[n];
            form = match said.one_of(&[Word::Arched, Word::Pointed, Word::Hooded]) {
                Some(Word::Arched) => Form::Arched,
                Some(Word::Pointed) => Form::Pointed,
                Some(Word::Hooded) => Form::Hooded,
                _ => Form::Window,
            };
            every = said.number(Word::Every, every, 0.8, 20.);
            size = Vec2::new(
                said.number(Word::Wide, size.x, 0.3, 8.),
                said.number(Word::High, size.y, 0.3, 14.),
            );
            none = said.has(Word::None);
            from = said.number(Word::From, 0., 0., 19.) as u32;
        }
        size.y = size.y.min(mass.high - 0.55);
        size.x = size.x.min(every - 0.3);
        if none || size.y < 0.3 {
            return;
        }
        if mass.round {
            let around = (mass.half.x * std::f32::consts::TAU / every)
                .floor()
                .max(1.) as u32;
            for floor in from..mass.floors {
                let y = mass.floor(floor) + (mass.high - size.y) * 0.5;
                for n in 0..around {
                    let turn = n as f32 / around as f32 * std::f32::consts::TAU;
                    let out = Vec3::new(turn.sin(), 0., -turn.cos());
                    let side = Vec3::Y.cross(out);
                    let face = Face {
                        at: out * mass.half.x,
                        side,
                        out,
                        half: 1.,
                    };
                    self.window(&face, form, 0., y, size);
                }
            }
            return;
        }
        let painted = find(Word::Advert).is_some();
        let side =
            find(Word::Side).map(|n| (lines[n].has(Word::Windows), lines[n].has(Word::None)));
        let up = ((mass.high - size.y) * 0.5).clamp(0.25, 1.);
        for (n, face) in all.iter().enumerate() {
            // The front, the back, and the two sides.
            let beside = if n < 2 { 0. } else { site.beside[n - 2] };
            let (dressed, blank) = side.unwrap_or((beside == 0. && n < 2, false));
            if blank && n >= 2 {
                continue;
            }
            let full = n == 0 || dressed;
            let every = if full { every } else { every.max(2.6) * 1.3 };
            let count = ((face.half * 2. - 0.5) / every).floor().max(1.) as u32;
            let each = (face.half * 2. - 0.3) / count as f32;
            for floor in from..mass.floors {
                let y = mass.floor(floor) + up;
                if y < beside + 0.3 {
                    continue;
                }
                for at in 0..count {
                    let x = ((at as f32 + 0.5) - count as f32 / 2.) * each;
                    if n == 0 && !is_free(taken, x, size.x / 2., floor) {
                        continue;
                    }
                    if n == 0 || dressed {
                        self.window(face, form, x, y, size);
                    } else if n == 1 {
                        if dice.roll() < 0.8 {
                            self.window(face, Form::Window, x, y, size.min(Vec2::new(0.9, 1.7)));
                        }
                    } else if !painted && dice.roll() < if is_shop { 0.22 } else { 0.34 } {
                        // A small one for the stairs or the bath.
                        let small = Vec2::new(dice.between(0.5, 0.8), dice.between(0.7, 1.4));
                        self.window(face, Form::Window, x, y + 0.3, small.min(size));
                    }
                }
            }
            // And one in the gable.
            let gable = matches!((mass.roof, n), (Roof::Gable, 0 | 1) | (Roof::Along, 2 | 3));
            if gable && mass.rise > 2. && beside < mass.top {
                let small = Vec2::new(0.8, (mass.rise * 0.42).min(1.5));
                let form = if form == Form::Pointed {
                    form
                } else if n == 0 {
                    Form::Hooded
                } else {
                    Form::Window
                };
                self.window(face, form, 0., mass.top + 0.3, small);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::times::{Bounds, GUESS};

    const TOWN: &str = include_str!("../page/san-francisco-1899.txt");
    const BOUNDS: Bounds = Bounds {
        west: -122.4995,
        south: 37.7505,
        east: -122.2505,
        north: 37.935,
        size: Vec2::new(21889., 20538.),
    };

    /// Everything a building has must lie near it, or it would be drawn across the town.
    fn check(plan: &Plan, times: &Times, seed: f32, half: Vec2, single: bool) -> usize {
        let site = Site {
            half,
            seed,
            single,
            beside: [0., seed * 12.],
        };
        let pieces = grow(plan, times, &site);
        let far = half.length() + 900.;
        for piece in &pieces {
            let fits = |v: Vec3| v.is_finite() && v.abs().max_element() < far;
            assert!(
                fits(piece.at) && fits(piece.half),
                "{}: {piece:?}",
                plan.name
            );
            assert!(piece.out.is_finite() && piece.taper.is_finite());
        }
        let outline = outline(plan, times, seed, half);
        assert!(outline.eaves.is_finite() && outline.top >= outline.eaves);
        pieces.len()
    }

    #[test]
    fn every_building_of_the_town_grows() {
        let (times, wrong) = Times::read(TOWN, &BOUNDS);
        assert!(wrong.is_empty(), "{wrong:?}");
        for plan in &times.plans {
            let mut counts = Vec::new();
            for n in 0..40 {
                let half = plan.size(0.3).map_or(Vec2::new(3.7, 7.), |(wide, deep)| {
                    Vec2::new(wide, deep) / 2.
                });
                counts.push(check(plan, &times, n as f32 / 40., half, n % 2 == 0));
            }
            assert!(counts.iter().all(|&n| n > 5 && n < MOST), "{}", plan.name);
            counts.sort_unstable();
            counts.dedup();
            assert!(
                counts.len() > 1 || plan.size(0.3).is_some(),
                "{}",
                plan.name
            );
        }
    }

    #[test]
    fn nonsense_does_no_harm() {
        let lines: Vec<&str> = GUESS.lines().chain(TOWN.lines()).collect();
        let lines: Vec<&str> = lines
            .into_iter()
            .filter(|line| line.starts_with("  ") && !line.contains(" at -122"))
            .collect();
        let mut dice = Dice::new(0.7, 1);
        let mut luck = |n: usize| ((dice.roll() * n as f32) as usize).min(n - 1);
        let numbers = [
            "0", "-1", "0.001", "400", "9999", "-9999", "3", "0..400", "9..2", "#ffffff", "back",
        ];
        let (mut grown, mut kept) = (0, 0);
        for round in 0..3000 {
            let mut text = String::from("building odd\n");
            for _ in 0..luck(30) {
                // Lines that are right, with wrong words and numbers put in.
                for word in lines[luck(lines.len())].split_whitespace() {
                    text += if luck(4) == 0 {
                        numbers[luck(numbers.len())]
                    } else {
                        word
                    };
                    text.push(' ');
                }
                text.push('\n');
            }
            let (times, _) = Times::read(&text, &BOUNDS);
            let half = Vec2::new(0.1 + luck(200) as f32, 0.1 + luck(200) as f32);
            for plan in times.plans.iter().filter(|plan| plan.name == "odd") {
                grown += check(plan, &times, round as f32 / 3000., half, round % 2 == 0);
                kept += 1;
            }
        }
        assert!(kept > 2000 && grown > kept * 20, "{kept} {grown}");
    }
}
