//! Tells whether a page fits what somebody works on. All of it happens on this computer.
#![deny(unsafe_op_in_unsafe_fn)]
mod judge;
pub mod model;
pub mod sites;
mod words;

pub use judge::{Judge, LIMIT, Page};
