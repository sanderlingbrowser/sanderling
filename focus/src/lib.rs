//! Tells whether a page fits what somebody works on. All of it happens on this computer.
#![deny(unsafe_op_in_unsafe_fn)]
pub mod hearing;
mod judge;
pub mod model;
pub mod sites;
mod numbers;
mod words;

pub use judge::{Judge, LIMIT, Page};
