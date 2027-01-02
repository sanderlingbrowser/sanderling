//! Checks a description and makes its triangles, sized so that every model fills the same space.

use std::fmt;

use serde::Serialize;
use serde_json::Value;

use crate::description::{Axis, Copies, Description, Kind, Part, Point, Shape};
use crate::mesh::{Ends, Mesh, STEPS, add, dot, length, scale, sub, turned};

const LONGEST_TEXT: usize = 128 * 1024;
const MOST_PARTS: usize = 60;
const MOST_SHAPES: usize = 400;
const MOST_COPIES: u32 = 400;
const MOST_POINTS: usize = 128;
/// Of all outlines together, once they are curves. Filling one takes up to the third power of its
/// points.
const MOST_OUTLINE: usize = 2_000;
const MOST_TURNS: f32 = 60.;
/// About 20 MB for the graphics card.
const MOST_VERTICES: usize = 600_000;
/// Numbers larger than this are a mistake, and could become infinite further on.
const LARGEST: f32 = 10_000.;
const SMALLEST: f32 = 1e-4;

/// Why a description cannot be used, in words for whoever wrote it, which can be a model.
#[derive(Debug, PartialEq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub(crate) fn wrong<T>(reason: impl Into<String>) -> Result<T, Error> {
    Err(Error(reason.into()))
}

/// What the page needs to know. The triangles are apart from it.
#[derive(Debug, Serialize)]
pub struct About {
    pub(crate) title: String,
    pub(crate) about: String,
    pub(crate) simplified: String,
    pub(crate) parts: Vec<BuiltPart>,
    /// Only how something looks, in one piece and with colors of its own.
    pub(crate) is_figure: bool,
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct BuiltPart {
    pub(crate) name: String,
    pub(crate) note: String,
    /// From 0 to 1 each.
    pub(crate) color: Point,
    pub(crate) finish: &'static str,
    pub(crate) apart: Point,
    /// Where the label points to, and the middle of the part.
    pub(crate) label: Point,
    pub(crate) middle: Point,
    /// Axis (0 to 2), degrees in a second, and the place it turns around.
    pub(crate) spin: Option<(usize, f32, Point)>,
    /// Its triangles: first corner and how many corners.
    pub(crate) first: usize,
    pub(crate) count: usize,
}

pub struct Built {
    pub about: About,
    pub(crate) mesh: Mesh,
    /// Red, green, blue and nothing for each vertex of a figure. Empty for a model.
    pub(crate) paint: Vec<[u8; 4]>,
}

impl Built {
    /// All in one piece, little endian: the length of the JSON and the number of vertices, the JSON
    /// filled up with spaces to a multiple of four, six floats for each vertex, then the corners,
    /// and for a figure four bytes of color for each vertex.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut json = serde_json::to_vec(&self.about).expect("has only names and numbers");
        json.resize(json.len().next_multiple_of(4), b' ');
        let size = 8 + json.len() + self.mesh.vertices.len() * 24 + self.mesh.triangles.len() * 12;
        let size = size + self.paint.len() * 4;
        let mut bytes = Vec::with_capacity(size);
        bytes.extend((json.len() as u32).to_le_bytes());
        bytes.extend((self.mesh.vertices.len() as u32).to_le_bytes());
        bytes.extend(json);
        let numbers = self.mesh.vertices.iter().flatten();
        bytes.extend(numbers.flat_map(|number| number.to_le_bytes()));
        let corners = self.mesh.triangles.iter().flatten();
        bytes.extend(corners.flat_map(|corner| corner.to_le_bytes()));
        bytes.extend(self.paint.iter().flatten());
        bytes
    }

    /// All that it says, for checking whether it is fit to be shown.
    pub fn texts(&self) -> impl Iterator<Item = &str> {
        let About {
            title,
            about,
            simplified,
            parts,
            ..
        } = &self.about;
        let parts = parts.iter().flat_map(|part| [&part.name, &part.note]);
        [title, about, simplified]
            .into_iter()
            .chain(parts)
            .map(String::as_str)
    }

    pub fn vertex_count(&self) -> usize {
        self.mesh.vertices.len()
    }
}

fn unreadable(error: serde_json::Error) -> Error {
    Error(short(&error.to_string(), 200))
}

/// Some models have to write null for what they leave out.
fn drop_nulls(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|_, value| !value.is_null());
            fields.values_mut().for_each(drop_nulls);
        }
        Value::Array(all) => all.iter_mut().for_each(drop_nulls),
        _ => {}
    }
}

/// Reads, checks and builds a description.
pub fn build(text: &str) -> Result<Built, Error> {
    if text.len() > LONGEST_TEXT {
        return wrong("the description is too long");
    }
    let mut description: Value = serde_json::from_str(text).map_err(unreadable)?;
    drop_nulls(&mut description);
    let description: Description = serde_json::from_value(description).map_err(unreadable)?;
    let Description {
        title,
        about,
        simplified,
        parts,
    } = description;
    if title.trim().is_empty() {
        return wrong("the model has no title");
    }
    if parts.is_empty() || parts.len() > MOST_PARTS {
        return wrong(format!("a model has 1 to {MOST_PARTS} parts"));
    }
    if parts.iter().map(|part| part.shapes.len()).sum::<usize>() > MOST_SHAPES {
        return wrong(format!("a model has at most {MOST_SHAPES} shapes"));
    }
    let shapes = parts.iter().flat_map(|part| &part.shapes);
    let outline = shapes.map(|shape| match shape.curved {
        true => shape.outline.len().saturating_mul(STEPS),
        false => shape.outline.len(),
    });
    if outline.fold(0, usize::saturating_add) > MOST_OUTLINE {
        return wrong("the outlines have too many points together");
    }
    let mut mesh = Mesh::default();
    let mut built = Vec::with_capacity(parts.len());
    for part in &parts {
        built.push(
            add_part(&mut mesh, part)
                .map_err(|Error(why)| Error(format!("{}: {why}", short(&part.name, 60))))?,
        );
    }
    // In the middle, and with a radius of 1.
    let (low, high) = bounds(&mesh, 0, mesh.triangles.len());
    let middle = scale(add(low, high), 0.5);
    let farthest = (mesh.vertices.iter())
        .map(|[x, y, z, ..]| length(sub([*x, *y, *z], middle)))
        .fold(0., f32::max);
    if farthest < SMALLEST {
        return wrong("the model has no size");
    }
    let fit = |place: Point| scale(sub(place, middle), 1. / farthest);
    mesh.change(0, fit, |normal| normal);
    for (part, built) in parts.iter().zip(&mut built) {
        let (low, high) = bounds(&mesh, built.first / 3, built.count / 3);
        built.middle = scale(add(low, high), 0.5);
        built.apart = match part.apart {
            Some(apart) => scale(apart, 1. / farthest),
            None => built.middle,
        };
        if let Some((_, _, place)) = &mut built.spin {
            *place = fit(*place);
        }
        // On the outside, so that the label of a shell does not point to what is in it.
        let mut towards = built.middle;
        if length(towards) < 0.1 {
            towards = [0.5, 0.6, 0.4];
        }
        let corners = &mesh.triangles[built.first / 3..(built.first + built.count) / 3];
        let place = |corner: &u32| {
            let [x, y, z, ..] = mesh.vertices[*corner as usize];
            [x, y, z]
        };
        built.label = (corners.iter().flatten().map(place))
            .max_by(|a, b| dot(*a, towards).total_cmp(&dot(*b, towards)))
            .unwrap_or(built.middle);
    }
    let about = About {
        title: short(&title, 80),
        about: short(&about, 600),
        simplified: short(&simplified, 400),
        parts: built,
        is_figure: false,
    };
    Ok(Built {
        about,
        mesh,
        paint: Vec::new(),
    })
}

fn bounds(mesh: &Mesh, first: usize, count: usize) -> (Point, Point) {
    let mut low = [f32::INFINITY; 3];
    let mut high = [f32::NEG_INFINITY; 3];
    for corner in mesh.triangles[first..first + count].iter().flatten() {
        for axis in 0..3 {
            let number = mesh.vertices[*corner as usize][axis];
            low[axis] = low[axis].min(number);
            high[axis] = high[axis].max(number);
        }
    }
    (low, high)
}

/// On one line, without what could hide or turn around other text.
pub(crate) fn short(text: &str, most: usize) -> String {
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let is_hidden = |letter: char| {
        letter.is_control()
            || matches!(letter, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    words
        .chars()
        .filter(|letter| !is_hidden(*letter))
        .take(most)
        .collect()
}

fn add_part(mesh: &mut Mesh, part: &Part) -> Result<BuiltPart, Error> {
    if part.name.trim().is_empty() {
        return wrong("a part has no name");
    }
    check(&part.at)?;
    check(&part.turn)?;
    check(&part.apart.unwrap_or_default())?;
    let start = mesh.vertices.len();
    let first = mesh.triangles.len();
    for shape in &part.shapes {
        add_shape(mesh, shape)?;
    }
    if mesh.triangles.len() == first {
        return wrong("the part has no shapes");
    }
    mesh.change(
        start,
        |place| add(turned(place, part.turn), part.at),
        |normal| turned(normal, part.turn),
    );
    let spin = match &part.spin {
        Some(spin) => {
            check(&[spin.speed])?;
            let axis = match spin.around {
                Axis::X => 0,
                Axis::Y => 1,
                Axis::Z => 2,
            };
            // Nothing that flashes.
            Some((axis, spin.speed.clamp(-360., 360.), part.at))
        }
        None => None,
    };
    Ok(BuiltPart {
        name: short(&part.name, 60),
        note: short(&part.note, 500),
        color: color(&part.color)?,
        finish: part.finish.name(),
        apart: [0.; 3],
        label: [0.; 3],
        middle: [0.; 3],
        spin,
        first: first * 3,
        count: (mesh.triangles.len() - first) * 3,
    })
}

fn color(text: &str) -> Result<Point, Error> {
    let digits = text.strip_prefix('#').filter(|digits| digits.len() == 6);
    let number = digits
        .filter(|digits| digits.bytes().all(|digit| digit.is_ascii_hexdigit()))
        .and_then(|digits| u32::from_str_radix(digits, 16).ok());
    match number {
        Some(number) => Ok([16, 8, 0].map(|shift| (number >> shift & 255) as f32 / 255.)),
        None => wrong(format!("{:?} is no color like #c8552b", short(text, 20))),
    }
}

fn check(numbers: &[f32]) -> Result<(), Error> {
    match numbers.iter().all(|number| number.abs() <= LARGEST) {
        true => Ok(()),
        false => wrong("a number is too large"),
    }
}

/// A size that the shape cannot be without.
fn needed(number: Option<f32>, name: &str) -> Result<f32, Error> {
    match number {
        Some(number) if (SMALLEST..=LARGEST).contains(&number) => Ok(number),
        Some(_) => wrong(format!("{name} has to be between {SMALLEST} and {LARGEST}")),
        None => wrong(format!("{name} is missing")),
    }
}

fn given(number: Option<f32>, name: &str) -> Result<Option<f32>, Error> {
    number.map(|_| needed(number, name)).transpose()
}

fn add_shape(mesh: &mut Mesh, shape: &Shape) -> Result<(), Error> {
    check(&shape.at)?;
    check(&shape.turn)?;
    check(&[shape.round])?;
    if !(0. ..=350.).contains(&shape.cut) {
        return wrong("cut has to be between 0 and 350 degrees");
    }
    if shape
        .points
        .len()
        .max(shape.profile.len())
        .max(shape.outline.len())
        > MOST_POINTS
    {
        return wrong(format!("a shape has at most {MOST_POINTS} points"));
    }
    shape.points.iter().try_for_each(|point| check(point))?;
    shape
        .profile
        .iter()
        .chain(&shape.outline)
        .try_for_each(|point| check(point))?;
    let wall = given(shape.wall, "wall")?;
    let copies = shape.copies.as_ref();
    let count = copies.map_or(1, |copies| copies.count);
    if !(1..=MOST_COPIES).contains(&count) {
        return wrong(format!("there can be 1 to {MOST_COPIES} copies"));
    }
    let mut one = Mesh::for_copies(count);
    match shape.kind {
        Kind::Ball => {
            let size = match shape.size {
                Some([x, y, z]) => [
                    needed(Some(x), "size")?,
                    needed(Some(y), "size")?,
                    needed(Some(z), "size")?,
                ],
                None => [needed(shape.radius, "radius")?; 3],
            };
            one.ball(size, wall, shape.cut);
        }
        Kind::Box => {
            let Some([x, y, z]) = shape.size else {
                return wrong("size is missing");
            };
            let size = [
                needed(Some(x), "size")?,
                needed(Some(y), "size")?,
                needed(Some(z), "size")?,
            ];
            one.cuboid(size, shape.round);
        }
        Kind::Rod => {
            let (Some(from), Some(to)) = (shape.from, shape.to) else {
                return wrong("a rod goes from one point to another");
            };
            check(&from)?;
            check(&to)?;
            let radius = needed(shape.radius, "radius")?;
            let end = given(shape.end_radius, "end_radius")?.unwrap_or(radius);
            one.tube(&[from, to], [radius, end], false, Ends::Flat);
        }
        Kind::Tube => {
            if shape.points.len() < if shape.closed { 3 } else { 2 } {
                return wrong("a tube has too few points");
            }
            let radius = needed(shape.radius, "radius")?;
            let end = match shape.closed {
                true => radius,
                false => given(shape.end_radius, "end_radius")?.unwrap_or(radius),
            };
            one.tube(&shape.points, [radius, end], shape.closed, Ends::Round);
        }
        Kind::Ring => {
            let radius = needed(shape.radius, "radius")?;
            let thickness = needed(shape.thickness, "thickness")?;
            let points: Vec<Point> = (0..12)
                .map(|step| {
                    let (sin, cos) = (step as f32 * 30_f32).to_radians().sin_cos();
                    [radius * sin, 0., radius * cos]
                })
                .collect();
            one.tube(&points, [thickness; 2], true, Ends::Round);
        }
        Kind::Coil => {
            let turns = needed(shape.turns, "turns")?;
            if turns > MOST_TURNS {
                return wrong(format!("a coil has at most {MOST_TURNS} turns"));
            }
            one.coil(
                needed(shape.radius, "radius")?,
                needed(shape.thickness, "thickness")?,
                needed(shape.height, "height")?,
                turns,
            );
        }
        Kind::Turned => {
            if shape.profile.len() < 2 {
                return wrong("a profile has at least 2 points");
            }
            one.turned(&shape.profile, shape.curved, wall, shape.cut);
        }
        Kind::Flat => {
            let depth = needed(shape.depth, "depth")?;
            if !one.flat(&shape.outline, shape.curved, depth) {
                return wrong("the outline crosses itself or has too few points");
            }
        }
    }
    if one.triangles.is_empty() {
        return wrong("a shape has no size");
    }
    if mesh.vertices.len() + one.vertices.len() * count as usize > MOST_VERTICES {
        return wrong("the model is too detailed");
    }
    for index in 0..count {
        let first = mesh.vertices.len();
        mesh.vertices.extend(&one.vertices);
        let moved = |corners: &[u32; 3]| corners.map(|corner| corner + first as u32);
        mesh.triangles.extend(one.triangles.iter().map(moved));
        let (turn, place) = match copies {
            Some(copies) => copy(copies, index)?,
            None => Default::default(),
        };
        let is_scattered = copies.is_some_and(|copies| copies.scatter.is_some());
        // What is strewn turns in its own place, what goes around an axis turns with it.
        let put = |point: Point, at: Point| match is_scattered {
            true => add(turned(turned(point, shape.turn), turn), add(at, place)),
            false => add(turned(add(turned(point, shape.turn), at), turn), place),
        };
        mesh.change(
            first,
            |point| put(point, shape.at),
            |normal| turned(turned(normal, shape.turn), turn),
        );
    }
    Ok(())
}

/// How one of the copies is turned and moved.
fn copy(copies: &Copies, index: u32) -> Result<(Point, Point), Error> {
    if let Some(radii) = copies.scatter {
        check(&radii)?;
        // Any numbers will do, as long as they are the same each time.
        let mut state = u64::from(copies.seed) << 32 | u64::from(index);
        let mut random = || {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut mixed = state;
            mixed = (mixed ^ mixed >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            mixed = (mixed ^ mixed >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
            (mixed >> 40) as f32 / (1 << 24) as f32
        };
        let (up, around, far) = (2. * random() - 1., 360. * random(), random().cbrt());
        let (sin, cos) = around.to_radians().sin_cos();
        let flat = (1. - up * up).max(0.).sqrt();
        let place = [flat * sin * radii[0], up * radii[1], flat * cos * radii[2]];
        let turn = [360. * random(), 360. * random(), 360. * random()];
        return Ok((turn, scale(place, far)));
    }
    if let Some(step) = copies.step {
        check(&step)?;
        return Ok(([0.; 3], scale(step, index as f32)));
    }
    if !(0. ..=350.).contains(&copies.cut) {
        return wrong("cut has to be between 0 and 350 degrees");
    }
    let count = copies.count as f32;
    let angle = match copies.cut > 0. {
        true => copies.cut / 2. + (360. - copies.cut) * (index as f32 + 0.5) / count,
        false => 360. * index as f32 / count,
    };
    let turn = match copies.around.unwrap_or_default() {
        Axis::X => [angle, 0., 0.],
        Axis::Y => [0., angle, 0.],
        Axis::Z => [0., 0., angle],
    };
    Ok((turn, [0.; 3]))
}
