//! What a description may hold. Fields that are not known are left out, since they do no harm.

use serde::Deserialize;

pub type Point = [f32; 3];

#[derive(Debug, Deserialize)]
pub struct Description {
    pub title: String,
    /// One or two sentences under the title.
    #[serde(default)]
    pub about: String,
    /// What is simplified or not to scale.
    #[serde(default)]
    pub simplified: String,
    pub parts: Vec<Part>,
}

#[derive(Debug, Deserialize)]
pub struct Part {
    pub name: String,
    #[serde(default)]
    pub note: String,
    /// As `#rrggbb`.
    pub color: String,
    #[serde(default)]
    pub finish: Finish,
    /// Where the part is, and how it is turned: degrees around x, then y, then z.
    #[serde(default)]
    pub at: Point,
    #[serde(default)]
    pub turn: Point,
    /// How far the part moves when the model is taken apart.
    pub apart: Option<Point>,
    /// Turns all the time around its own place.
    pub spin: Option<Spin>,
    pub shapes: Vec<Shape>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Finish {
    #[default]
    Plastic,
    Matte,
    Metal,
    Glass,
    Glow,
}

impl Finish {
    pub fn name(self) -> &'static str {
        match self {
            Self::Plastic => "plastic",
            Self::Matte => "matte",
            Self::Metal => "metal",
            Self::Glass => "glass",
            Self::Glow => "glow",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Axis {
    X,
    #[default]
    Y,
    Z,
}

#[derive(Debug, Deserialize)]
pub struct Spin {
    #[serde(default)]
    pub around: Axis,
    /// Degrees in a second.
    pub speed: f32,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Ball,
    Box,
    Rod,
    Ring,
    Tube,
    Coil,
    Turned,
    Flat,
}

/// Which fields count depends on the kind. One struct for all keeps the format easy to write.
#[derive(Debug, Deserialize)]
pub struct Shape {
    #[serde(rename = "shape")]
    pub kind: Kind,
    #[serde(default)]
    pub at: Point,
    #[serde(default)]
    pub turn: Point,
    pub copies: Option<Copies>,
    /// The size of a box, or how a ball is stretched.
    pub size: Option<Point>,
    pub radius: Option<f32>,
    /// The radius at the other end of a rod or a tube.
    pub end_radius: Option<f32>,
    /// How thick a ring or a coil is, as a radius.
    pub thickness: Option<f32>,
    /// Makes a ball or a turned shape hollow.
    pub wall: Option<f32>,
    /// How many degrees of something round are cut away, on the side towards the viewer (z).
    #[serde(default)]
    pub cut: f32,
    /// How round the edges of a box are.
    #[serde(default)]
    pub round: f32,
    pub from: Option<Point>,
    pub to: Option<Point>,
    /// What a tube goes through.
    #[serde(default)]
    pub points: Vec<Point>,
    /// Whether a tube comes back to its start.
    #[serde(default)]
    pub closed: bool,
    /// Distance from the axis and height, for what is turned around the y axis.
    #[serde(default)]
    pub profile: Vec<[f32; 2]>,
    /// Whether the profile or the outline is a curve through its points.
    #[serde(default)]
    pub curved: bool,
    /// The border of something flat, in x and y.
    #[serde(default)]
    pub outline: Vec<[f32; 2]>,
    /// How thick something flat is.
    pub depth: Option<f32>,
    pub height: Option<f32>,
    pub turns: Option<f32>,
}

#[derive(Debug, Deserialize)]
pub struct Copies {
    pub count: u32,
    /// Spread evenly around this axis of the part.
    pub around: Option<Axis>,
    /// Leaves out this many degrees on the side towards the viewer, as `cut` does.
    #[serde(default)]
    pub cut: f32,
    /// Or each this far from the one before.
    pub step: Option<Point>,
    /// Or strewn over a ball with these radii. `seed` chooses another arrangement.
    pub scatter: Option<Point>,
    #[serde(default)]
    pub seed: u32,
}
