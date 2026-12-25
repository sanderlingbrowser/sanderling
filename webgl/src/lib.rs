//! OpenGL ES 3.0, as WebGL needs it, drawn with wgpu.
//!
//! The browser's WebGL thread checks what pages ask for and calls [`Context`], whose functions
//! have the names and parameters of glow's.
//!
//! Pictures lie in memory as in OpenGL, with the bottom row first. The vertex shaders turn y
//! around for that, and everything else uses OpenGL's coordinates as they are.

mod buffer;
mod context;
pub mod copies;
mod draw;
mod foresight;
pub mod format;
mod framebuffer;
mod getters;
pub mod gpu;
mod pipeline;
mod pixels;
mod program;
mod state;
pub mod stats;
pub mod texture;
mod vertices;

pub use context::{Context, ContextOptions};
pub use gpu::Gpu;
