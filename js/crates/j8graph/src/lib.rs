//! Bytecode and its feedback to the graph of `j8ir`.

extern crate alloc;

mod build;
mod cfg;
mod unit;
mod wasm;

pub use build::{Builder, Built, Direct, HINT_FLOAT, HINT_GENERIC, HINT_NO_INLINE, Hints, Realm, directs_from, wasm_graphs};
