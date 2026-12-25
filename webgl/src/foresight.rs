//! Guesses what pages will draw with a new program, so that its pipeline can be prepared on
//! another thread.
//!
//! OpenGL has no pipelines: only the first draw shows which formats and which state go with a
//! program. Making the pipeline then stops the page, for up to a tenth of a second with a big
//! shader. But pages link most programs long before they draw with them, and similar programs are
//! drawn in the same way. So the guess for a new program is taken from the most similar one that
//! was drawn with, and from how attributes and textures with the same names looked before. When a
//! page draws in a new way, the programs that still wait get another guess.
//!
//! A wrong guess costs some work on another thread. The draw then makes its pipeline itself.

use std::rc::Rc;

use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use sanderling_shader::{InputKind, Program, UniformPlace};
use wgpu::{TextureSampleType, VertexFormat};

use crate::draw::sampler_kind;
use crate::pipeline::{Key, Slot, VertexSlot};
use crate::program::{Linked, shape};
use crate::vertices::MAX_ATTRIBUTES;

/// Ways to draw that are remembered.
const MAX_EXAMPLES: usize = 64;
/// Guesses for one program.
const MAX_GUESSES: usize = 3;
/// Programs that wait for their first draw. Pages with more of them get no guesses for the rest.
const MAX_WAITING: usize = 256;

/// What a program looks like, to find similar ones.
struct Traits {
    /// The hashes of the names of its uniforms and attributes.
    names: FxHashSet<u64>,
    /// A bit for each output.
    outputs: u32,
    point_size: bool,
}

impl Traits {
    fn new(program: &Program) -> Self {
        let uniforms = program.uniforms.iter().map(|uniform| &uniform.name);
        let attributes = program.attributes.iter().map(|attribute| &attribute.name);
        Self {
            names: uniforms.chain(attributes).map(|name| hash(name)).collect(),
            outputs: program
                .outputs
                .iter()
                .flat_map(|output| output.location..output.location + output.size.max(1) as u32)
                .filter(|location| *location < 32)
                .fold(0, |bits, location| bits | 1 << location),
            point_size: program.uses_point_size,
        }
    }

    /// From 0 to 1. None if one cannot stand for the other.
    fn similarity(&self, other: &Self) -> Option<f32> {
        if self.outputs != other.outputs || self.point_size != other.point_size {
            return None;
        }
        let shared = self.names.intersection(&other.names).count();
        let all = self.names.len() + other.names.len() - shared;
        Some(shared as f32 / all.max(1) as f32)
    }
}

fn hash(name: &str) -> u64 {
    use std::hash::Hasher;
    let mut hasher = FxHasher::default();
    hasher.write(name.as_bytes());
    hasher.finish()
}

struct Waiting {
    linked: Rc<Linked>,
    traits: Traits,
    guesses: Vec<Key>,
}

struct Example {
    traits: Rc<Traits>,
    key: Key,
}

#[derive(Default)]
pub struct Foresight {
    /// Programs that nothing was drawn with.
    waiting: FxHashMap<u64, Waiting>,
    /// Pipelines that were drawn with, the newest last.
    examples: Vec<Example>,
    /// How the data for an attribute looked, by name and column.
    attributes: FxHashMap<(u64, u32), VertexSlot>,
    /// What was bound for a sampler, by name and element.
    textures: FxHashMap<(u64, u32), TextureSampleType>,
}

impl Foresight {
    pub fn expect(&mut self, linked: Rc<Linked>) {
        if self.waiting.len() < MAX_WAITING {
            let waiting = Waiting {
                traits: Traits::new(&linked.program),
                guesses: Vec::new(),
                linked,
            };
            self.waiting.insert(waiting.linked.serial, waiting);
        }
    }

    pub fn forget(&mut self, program: u64) {
        self.waiting.remove(&program);
    }

    /// Whether nothing was drawn with this program yet.
    pub fn is_new(&self, program: u64) -> bool {
        self.waiting.contains_key(&program)
    }

    /// The pipeline that a program will probably need.
    pub fn guess(&mut self, linked: &Linked) -> Option<Key> {
        let waiting = self.waiting.get(&linked.serial)?;
        if waiting.guesses.len() >= MAX_GUESSES {
            return None;
        }
        let (key, _) = self
            .examples
            .iter()
            .filter_map(|example| {
                let similarity = example.traits.similarity(&waiting.traits)?;
                Some((&example.key, similarity))
            })
            // Of equal ones the newest.
            .max_by(|a, b| a.1.total_cmp(&b.1))?;
        let key = self.adapt(key, linked);
        let guesses = &mut self.waiting.get_mut(&linked.serial)?.guesses;
        if guesses.contains(&key) {
            return None;
        }
        guesses.push(key.clone());
        Some(key)
    }

    /// Notes how something was drawn for the first time. Returns new guesses for programs that
    /// wait.
    pub fn learn(&mut self, linked: &Linked, key: &Key) -> Vec<(Rc<Linked>, Key)> {
        self.waiting.remove(&linked.serial);
        let program = &linked.program;
        if key.feedback {
            return Vec::new();
        }
        for (slot, (name, column, _)) in key.vertices.iter().flatten().zip(columns(program)) {
            self.attributes.insert((name, column), *slot);
        }
        for (uniform, first) in samplers(program) {
            for element in 0..uniform.size as u32 {
                if let Some(slot) = key.textures.get((first + element) as usize) {
                    self.textures
                        .insert((hash(&uniform.name), element), slot.sample_type);
                }
            }
        }
        if self.examples.len() >= MAX_EXAMPLES {
            self.examples.remove(0);
        }
        self.examples.push(Example {
            traits: Rc::new(Traits::new(program)),
            key: key.clone(),
        });
        let mut waiting: Vec<_> = self
            .waiting
            .values()
            .map(|waiting| waiting.linked.clone())
            .collect();
        // The oldest will probably be drawn first.
        waiting.sort_by_key(|linked| linked.serial);
        waiting
            .into_iter()
            .filter_map(|linked| {
                let key = self.guess(&linked)?;
                Some((linked, key))
            })
            .collect()
    }

    /// The key of a similar program, with the inputs of this one.
    fn adapt(&self, example: &Key, linked: &Linked) -> Key {
        let program = &linked.program;
        let mut vertices = [None; MAX_ATTRIBUTES];
        for (slot, (name, column, (location, ty))) in vertices.iter_mut().zip(columns(program)) {
            let known = self.attributes.get(&(name, column)).copied();
            *slot = Some(VertexSlot {
                location,
                ..known.unwrap_or_else(|| usual_slot(ty))
            });
        }
        let mut textures: Vec<_> = program
            .samplers
            .iter()
            .map(|sampler| {
                let (_, dimension, sample_type) = sampler_kind(sampler.ty);
                let mut stages = wgpu::ShaderStages::NONE;
                stages.set(wgpu::ShaderStages::VERTEX, sampler.vertex);
                stages.set(wgpu::ShaderStages::FRAGMENT, sampler.fragment);
                Slot {
                    sample_type,
                    dimension,
                    stages,
                }
            })
            .collect();
        for (uniform, first) in samplers(program) {
            for element in 0..uniform.size as u32 {
                let known = self.textures.get(&(hash(&uniform.name), element));
                if let Some(known) = known
                    && let Some(slot) = textures.get_mut((first + element) as usize)
                    && std::mem::discriminant(known) == std::mem::discriminant(&slot.sample_type)
                {
                    slot.sample_type = *known;
                }
            }
        }
        Key {
            program: linked.serial,
            vertices,
            textures,
            ..example.clone()
        }
    }
}

/// The attributes in the order in which draws look for their data: the hash of the name, the
/// column, and the location and type.
fn columns(program: &Program) -> impl Iterator<Item = (u64, u32, (u32, u32))> {
    program
        .attributes
        .iter()
        .filter(|attribute| !attribute.name.starts_with("gl_"))
        .flat_map(|attribute| {
            let name = hash(&attribute.name);
            let count = attribute.columns * attribute.size.max(1) as u32;
            (0..count)
                .map(move |column| (name, column, (attribute.location + column, attribute.ty)))
        })
}

fn samplers(program: &Program) -> impl Iterator<Item = (&sanderling_shader::Uniform, u32)> {
    program
        .uniforms
        .iter()
        .filter_map(|uniform| match uniform.place {
            UniformPlace::Sampler { first_slot } => Some((uniform, first_slot)),
            _ => None,
        })
}

/// Data that has just what the shader declares.
fn usual_slot(ty: u32) -> VertexSlot {
    use glow::*;
    let (rows, _) = shape(ty);
    let (kind, formats) = match ty {
        INT | INT_VEC2 | INT_VEC3 | INT_VEC4 => (
            InputKind::Int,
            [
                VertexFormat::Sint32,
                VertexFormat::Sint32x2,
                VertexFormat::Sint32x3,
                VertexFormat::Sint32x4,
            ],
        ),
        UNSIGNED_INT | UNSIGNED_INT_VEC2 | UNSIGNED_INT_VEC3 | UNSIGNED_INT_VEC4 => (
            InputKind::Uint,
            [
                VertexFormat::Uint32,
                VertexFormat::Uint32x2,
                VertexFormat::Uint32x3,
                VertexFormat::Uint32x4,
            ],
        ),
        _ => (
            InputKind::Float,
            [
                VertexFormat::Float32,
                VertexFormat::Float32x2,
                VertexFormat::Float32x3,
                VertexFormat::Float32x4,
            ],
        ),
    };
    VertexSlot {
        location: 0,
        format: formats[rows.clamp(1, 4) as usize - 1],
        kind,
        stride: rows * 4,
        offset: 0,
        instanced: false,
    }
}
