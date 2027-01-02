//! 3D models that are written as text: a list of parts, each made of simple shapes. A person, or a
//! language model, can write one. README.md describes the format.
//!
//! A description holds only names, numbers and words, never code. Everything in it is checked and
//! has a limit, so that a bad one is refused instead of costing memory or time.

#![forbid(unsafe_code)]

pub mod asking;
mod build;
mod description;
mod figure;
mod library;
mod mesh;

pub use build::{Built, Error, build};
pub use description::Description;
pub use figure::figure;
pub use library::{Entry, find, get};
