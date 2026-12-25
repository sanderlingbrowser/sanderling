//! j8's JIT: when to compile, what runs, and the way back to the interpreter.
//!
//! Hot code goes from bytecode to a graph (`j8graph`, `j8ir`) to machine code (`j8codegen`); this crate counts, installs, enters and leaves it, and
//! has the functions it calls.

extern crate alloc;

mod background;
mod js;
mod runtime;
mod wasm;

pub use js::Jit;
