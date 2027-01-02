//! Pictures of 3D scenes with the light, lens and color of an animated film. See README.md.

mod bvh;
pub mod make;
mod math;
mod scene;
mod tracer;
pub mod water;

pub use math::{Luck, V3, hills, mix, noise, smooth, v3};
pub use scene::{Camera, Grade, Kind, Lamp, Mesh, Mist, Scene, Sky, Surface, Thing};
pub use tracer::{Cost, Error, Picture, Studio, Take};
