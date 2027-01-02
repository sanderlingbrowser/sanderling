//! PDF files for the engine's viewer. Runs in the process of the page, which is locked in, because
//! a PDF file can be made to do harm. Nothing in a file is ever run: its scripts, its programs to
//! start and its files inside are not looked at.
//!
//! A [`Worker`] has a file and a thread for it. Everything is asked for with a function that gets
//! the answer on that thread.

mod document;
mod form;
mod text;
mod worker;

pub use document::{Document, Picture, Problem, View};
pub use worker::{MOST_BYTES, Worker};
