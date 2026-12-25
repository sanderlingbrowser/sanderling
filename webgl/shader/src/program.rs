//! What is known about a program after linking.

use std::sync::Arc;

use crate::link::Interface;
use crate::{Shader, lower};

/// Two linked shaders.
///
/// Names are those of the source, so names of the page keep the prefix that ANGLE gave them.
/// Parts of structs read as in `lights[2].colour`, and arrays end in `[0]`.
#[derive(Clone, Debug)]
pub struct Program {
    pub attributes: Vec<Attribute>,
    /// Those of blocks come last. `gl_DepthRange` counts as three of them, `gl_DepthRange.near`,
    /// `far` and `diff`, which the drawing code has to fill in.
    pub uniforms: Vec<Uniform>,
    /// The bytes of the uniform buffer for all uniforms outside of blocks, at group 0, binding 0.
    /// Zero if there is none.
    pub default_block_size: u32,
    pub blocks: Vec<Block>,
    /// Textures of integers need a sampler that does not filter.
    pub samplers: Vec<SamplerSlot>,
    pub outputs: Vec<Output>,
    pub feedback: Vec<Feedback>,
    /// The words that each vertex takes in each feedback buffer.
    pub feedback_strides: Vec<u32>,
    pub uses_point_size: bool,
    pub uses_point_coord: bool,
    pub writes_depth: bool,
    pub uses_discard: bool,
    pub uses_vertex_id: bool,
    pub uses_instance_id: bool,
    pub(crate) vertex: Arc<Shader>,
    pub(crate) fragment: Arc<Shader>,
    pub(crate) interface: Interface,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attribute {
    pub name: String,
    pub location: u32,
    /// The type as a number of OpenGL, such as `glow::FLOAT_VEC3`. The same goes for all others.
    pub ty: u32,
    pub size: i32,
    /// How many locations it takes: one for each column of a matrix.
    pub columns: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Uniform {
    pub name: String,
    pub ty: u32,
    /// The length of an array, otherwise 1.
    pub size: i32,
    pub place: UniformPlace,
}

/// Where a uniform is. Offsets and strides are in bytes, and a stride is 0 if there is nothing
/// that it could apply to. A `bool` takes a whole word, which is not zero if it is true.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UniformPlace {
    /// In the buffer of the plain uniforms.
    Default {
        offset: u32,
        array_stride: u32,
        matrix_stride: u32,
    },
    /// In one of [`Program::blocks`], or in the first of an array of blocks.
    Block {
        block: u32,
        offset: u32,
        array_stride: u32,
        matrix_stride: u32,
        row_major: bool,
    },
    /// In [`Program::samplers`], where the elements of an array follow each other.
    Sampler { first_slot: u32 },
}

/// A uniform block, or one element of an array of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub name: String,
    pub size: u32,
    /// Its binding in group 0.
    pub binding: u32,
    /// Whether the vertex shader reads it.
    pub vertex: bool,
    pub fragment: bool,
    /// Indices into [`Program::uniforms`].
    pub uniforms: Vec<u32>,
}

/// A texture at group 1, binding `2 * i`, with its sampler at the binding after that.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SamplerSlot {
    pub ty: u32,
    pub vertex: bool,
    pub fragment: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub name: String,
    pub location: u32,
    pub ty: u32,
    /// How many locations it takes.
    pub size: i32,
}

/// A value that transform feedback writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Feedback {
    pub name: String,
    pub ty: u32,
    pub size: i32,
    pub buffer: u32,
    /// Where it is among the words of a vertex.
    pub offset: u32,
    pub words: u32,
}

#[derive(Clone, Debug, Default)]
pub struct LinkOptions<'a> {
    /// The locations that the page asked for, by the names of the source.
    pub attribute_locations: &'a [(String, u32)],
    pub feedback_varyings: &'a [String],
    /// Whether each feedback varying gets a buffer of its own.
    pub feedback_separate: bool,
    /// How many locations there are for attributes. Zero stands for 16.
    pub max_attributes: u32,
}

/// The kind of numbers that a vertex buffer delivers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum InputKind {
    #[default]
    Float,
    Int,
    Uint,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct VertexVariant {
    /// What each location gets, which need not be what the shader declares.
    pub inputs: [InputKind; 16],
    /// Whether to write the feedback varyings to the storage buffers in group 2.
    pub feedback: bool,
    /// Whether to output the size of points, which only drawing points allows.
    pub point_size: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FragmentVariant {
    /// Whether points are drawn. Otherwise `gl_PointCoord` is 0.
    pub point_coord: bool,
    /// A bit for each location that has an attachment. The others are left out.
    pub outputs: u32,
}

impl Program {
    /// Builds the vertex stage. The entry point is `main`.
    pub fn vertex_module(&self, variant: &VertexVariant) -> Result<naga::Module, String> {
        lower::vertex(self, variant)
    }

    /// Builds the fragment stage. The entry point is `main`.
    pub fn fragment_module(&self, variant: &FragmentVariant) -> Result<naga::Module, String> {
        lower::fragment(self, variant)
    }
}
