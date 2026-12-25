//! Translates the shaders of WebGL pages for wgpu.
//!
//! ANGLE checks each shader first and prints it again. [`parse`] reads what it prints, [`link`]
//! joins the two shaders of a program and decides where every variable goes, and [`Program`] then
//! builds a naga module for each stage. There can be several modules for one stage, since some
//! details depend on the state at the time of drawing; see [`VertexVariant`] and
//! [`FragmentVariant`].

mod ast;
mod builtins;
mod gl;
mod link;
mod lower;
mod parser;
mod program;
mod types;

pub use link::link;
pub use program::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Vertex,
    Fragment,
}

/// A shader on its own, before it is part of a program.
#[derive(Debug)]
pub struct Shader(ast::Ast);

/// Reads a shader as ANGLE prints it.
pub fn parse(stage: Stage, source: &str) -> Result<Shader, String> {
    parser::parse(stage, source).map(Shader)
}
