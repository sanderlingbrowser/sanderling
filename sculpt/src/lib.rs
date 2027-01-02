//! Living 3D figures from a few kilobytes of text.
//!
//! [`Scene::parse`] reads and checks the text, [`Sculpture::new`] turns it into triangles once,
//! and [`Sculpture::draw`] makes one picture of one moment. Nothing runs between two pictures.

mod cast;
mod draw;
mod field;
mod fire;
mod fur;
mod math;
mod matter;
mod mend;
mod mesh;
mod plume;
mod pose;
mod scene;
mod wish;

pub use cast::MOST_CORNERS;
pub use draw::{Easel, Point, Posed, Sculpture, Strand, StrandKind};
pub use math::{V3, v3};
pub use mend::mend;
pub use pose::Pose;
pub use scene::{Act, Error, MOST_BYTES, Scene, Surface};
pub use wish::{Wish, wish};

/// How every figure moves, to be added to its text.
pub const MOVES: &str =
    concat!(include_str!("../scenes/moves.txt"), include_str!("../scenes/plain.txt"));

/// What all figures do the same way. A character from [`CHARACTERS`] goes after it.
pub const COMMON_MOVES: &str = include_str!("../scenes/moves.txt");

/// Ways to be, for any figure. They change how it stands and looks around at rest.
pub const CHARACTERS: [(&str, &str); 3] = [
    ("bold", include_str!("../scenes/bold.txt")),
    ("shy", include_str!("../scenes/shy.txt")),
    ("mischievous", include_str!("../scenes/mischievous.txt")),
];

pub const SANDERLING: &str = include_str!("../scenes/sanderling.txt");
