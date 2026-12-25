//! Shader and program objects, and their uniforms.

use std::cell::{Cell, RefCell};
use std::hash::Hash;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use glow::{
    BOOL, BOOL_VEC2, BOOL_VEC3, BOOL_VEC4, FLOAT, FLOAT_MAT2, FLOAT_MAT2x3, FLOAT_MAT2x4,
    FLOAT_MAT3, FLOAT_MAT3x2, FLOAT_MAT3x4, FLOAT_MAT4, FLOAT_MAT4x2, FLOAT_MAT4x3, FLOAT_VEC2,
    FLOAT_VEC3, FLOAT_VEC4, INT, INT_VEC2, INT_VEC3, INT_VEC4, INVALID_OPERATION, UNSIGNED_INT,
    UNSIGNED_INT_VEC2, UNSIGNED_INT_VEC3, UNSIGNED_INT_VEC4, VERTEX_SHADER,
};
use rustc_hash::FxHashMap;
use sanderling_shader::{
    self as shader, FragmentVariant, LinkOptions, Shader, Stage, UniformPlace, VertexVariant,
};

use crate::gpu::{Gpu, Recorder};
use crate::stats;

pub struct ShaderObject {
    pub ty: u32,
    pub source: String,
    pub parsed: Option<Arc<Shader>>,
    pub log: String,
}

impl ShaderObject {
    pub fn compile(&mut self) {
        let stage = if self.ty == VERTEX_SHADER {
            Stage::Vertex
        } else {
            Stage::Fragment
        };
        match stats::SHADERS.time(|| shader::parse(stage, &self.source)) {
            Ok(parsed) => {
                self.parsed = Some(Arc::new(parsed));
                self.log.clear();
            }
            Err(error) => {
                log::warn!("WebGL: a shader could not be translated: {error}");
                self.parsed = None;
                self.log = error;
            }
        }
    }
}

#[derive(Default)]
pub struct ProgramObject {
    pub shaders: Vec<(u32, Rc<RefCell<ShaderObject>>)>,
    pub attribute_locations: Vec<(String, u32)>,
    pub feedback_varyings: Vec<String>,
    pub feedback_mode: u32,
    /// The feedback mode at the time of linking.
    pub linked_feedback_mode: u32,
    pub linked: Option<Rc<Linked>>,
    pub log: String,
}

impl ProgramObject {
    pub fn link(&mut self, gpu: &Gpu, serial: u64) {
        self.linked = None;
        self.log.clear();
        self.linked_feedback_mode = self.feedback_mode;
        let stage = |ty: u32| {
            let shader = self.shaders.iter().find(|(_, s)| s.borrow().ty == ty)?;
            shader.1.borrow().parsed.clone()
        };
        let (Some(vertex), Some(fragment)) = (stage(VERTEX_SHADER), stage(glow::FRAGMENT_SHADER))
        else {
            self.log = "The program needs two compiled shaders".into();
            return;
        };
        let options = LinkOptions {
            attribute_locations: &self.attribute_locations,
            feedback_varyings: &self.feedback_varyings,
            feedback_separate: self.feedback_mode == glow::SEPARATE_ATTRIBS,
            max_attributes: crate::vertices::MAX_ATTRIBUTES as u32,
        };
        match stats::SHADERS.time(|| shader::link(&vertex, &fragment, &options)) {
            Ok(program) => self.linked = Some(Rc::new(Linked::new(gpu, program, serial))),
            Err(error) => {
                log::warn!("WebGL: a program could not be linked: {error}");
                self.log = error;
            }
        }
    }
}

/// Where the values of the plain uniforms were last put.
#[derive(Clone, Copy)]
pub struct Placed {
    pub batch: u64,
    pub chunk: usize,
    pub offset: u32,
}

/// Modules for the graphics card, each made by whoever needs it first.
struct Modules<V>(Mutex<FxHashMap<V, Arc<OnceLock<Option<wgpu::ShaderModule>>>>>);

impl<V: Clone + Eq + Hash> Modules<V> {
    fn get(
        &self,
        device: &wgpu::Device,
        variant: &V,
        make: impl FnOnce(&V) -> Result<naga::Module, String>,
    ) -> Option<wgpu::ShaderModule> {
        let module = {
            let mut known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            known.entry(variant.clone()).or_default().clone()
        };
        module
            .get_or_init(|| self::module(device, make(variant)))
            .clone()
    }
}

/// What it takes to make a pipeline of a program, on any thread.
pub struct Parts {
    pub program: Arc<shader::Program>,
    pub uniform_layout: wgpu::BindGroupLayout,
    vertex: Modules<VertexVariant>,
    fragment: Modules<FragmentVariant>,
}

impl Parts {
    pub fn vertex_module(
        &self,
        device: &wgpu::Device,
        variant: &VertexVariant,
    ) -> Option<wgpu::ShaderModule> {
        self.vertex.get(device, variant, |variant| {
            self.program.vertex_module(variant)
        })
    }

    pub fn fragment_module(
        &self,
        device: &wgpu::Device,
        variant: &FragmentVariant,
    ) -> Option<wgpu::ShaderModule> {
        self.fragment.get(device, variant, |variant| {
            self.program.fragment_module(variant)
        })
    }
}

/// A program that can be drawn with.
pub struct Linked {
    pub serial: u64,
    pub program: Arc<shader::Program>,
    pub parts: Arc<Parts>,
    /// The uniform and the element of it that each location stands for.
    pub locations: Vec<(u32, u32)>,
    first_location: Vec<Option<u32>>,
    /// The buffer of the plain uniforms.
    values: RefCell<Vec<u8>>,
    pub placed: Cell<Option<Placed>>,
    /// The texture unit of each sampler.
    pub units: RefCell<Vec<u32>>,
    /// The binding point of each uniform block.
    pub block_bindings: RefCell<Vec<u32>>,
    depth_range: Option<[u32; 3]>,
}

/// Rows and columns of a uniform's type.
#[allow(non_upper_case_globals)]
pub fn shape(ty: u32) -> (u32, u32) {
    match ty {
        FLOAT | INT | UNSIGNED_INT | BOOL => (1, 1),
        FLOAT_VEC2 | INT_VEC2 | UNSIGNED_INT_VEC2 | BOOL_VEC2 => (2, 1),
        FLOAT_VEC3 | INT_VEC3 | UNSIGNED_INT_VEC3 | BOOL_VEC3 => (3, 1),
        FLOAT_VEC4 | INT_VEC4 | UNSIGNED_INT_VEC4 | BOOL_VEC4 => (4, 1),
        FLOAT_MAT2 => (2, 2),
        FLOAT_MAT3 => (3, 3),
        FLOAT_MAT4 => (4, 4),
        FLOAT_MAT2x3 => (3, 2),
        FLOAT_MAT2x4 => (4, 2),
        FLOAT_MAT3x2 => (2, 3),
        FLOAT_MAT3x4 => (4, 3),
        FLOAT_MAT4x2 => (2, 4),
        FLOAT_MAT4x3 => (3, 4),
        // Samplers.
        _ => (1, 1),
    }
}

fn is_bool(ty: u32) -> bool {
    matches!(ty, BOOL | BOOL_VEC2 | BOOL_VEC3 | BOOL_VEC4)
}

impl Linked {
    fn new(gpu: &Gpu, program: shader::Program, serial: u64) -> Self {
        let mut locations = Vec::new();
        let first_location = program
            .uniforms
            .iter()
            .enumerate()
            .map(|(at, uniform)| {
                if matches!(uniform.place, UniformPlace::Block { .. })
                    || uniform.name.starts_with("gl_")
                {
                    return None;
                }
                let first = locations.len() as u32;
                locations.extend((0..uniform.size as u32).map(|element| (at as u32, element)));
                Some(first)
            })
            .collect();
        let mut entries = Vec::new();
        let mut entry = |binding, visibility, size: u32| {
            entries.push(wgpu::BindGroupLayoutEntry {
                binding,
                visibility,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: std::num::NonZeroU64::new(size.into()),
                },
                count: None,
            });
        };
        if program.default_block_size > 0 {
            let both = wgpu::ShaderStages::VERTEX_FRAGMENT;
            entry(0, both, program.default_block_size);
        }
        for block in &program.blocks {
            let mut stages = wgpu::ShaderStages::NONE;
            stages.set(wgpu::ShaderStages::VERTEX, block.vertex);
            stages.set(wgpu::ShaderStages::FRAGMENT, block.fragment);
            entry(block.binding, stages, block.size);
        }
        let uniform_layout =
            gpu.device
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("uniforms"),
                    entries: &entries,
                });
        let place = |name: &str| {
            let uniform = program.uniforms.iter().find(|u| u.name == name)?;
            match uniform.place {
                UniformPlace::Default { offset, .. } => Some(offset),
                _ => None,
            }
        };
        let depth_range = [
            place("gl_DepthRange.near"),
            place("gl_DepthRange.far"),
            place("gl_DepthRange.diff"),
        ];
        let depth_range = match depth_range {
            [None, None, None] => None,
            // Offsets that are not there point past the end.
            places => Some(places.map(|place| place.unwrap_or(u32::MAX))),
        };
        let program = Arc::new(program);
        let parts = Arc::new(Parts {
            program: program.clone(),
            uniform_layout,
            vertex: Modules(Mutex::default()),
            fragment: Modules(Mutex::default()),
        });
        Self {
            serial,
            parts,
            locations,
            first_location,
            values: RefCell::new(vec![0; program.default_block_size as usize]),
            placed: Cell::new(None),
            units: RefCell::new(vec![0; program.samplers.len()]),
            block_bindings: RefCell::new(vec![0; program.blocks.len()]),
            depth_range,
            program,
        }
    }

    pub fn uniform_index(&self, name: &str) -> Option<u32> {
        let same = |known: &str| known == name || known.strip_suffix("[0]") == Some(name);
        self.program
            .uniforms
            .iter()
            .position(|uniform| same(&uniform.name))
            .map(|at| at as u32)
    }

    pub fn location(&self, name: &str) -> Option<u32> {
        if let Some(at) = self.uniform_index(name) {
            return self.first_location[at as usize];
        }
        // `name[3]`
        let (array, element) = name.strip_suffix(']')?.rsplit_once('[')?;
        let element: u32 = element.parse().ok()?;
        let at = self.uniform_index(array)? as usize;
        let uniform = &self.program.uniforms[at];
        if !uniform.name.ends_with("[0]") || element >= uniform.size as u32 {
            return None;
        }
        Some(self.first_location[at]? + element)
    }

    /// The uniform at a location, the first element, and how many there are from there on.
    fn at(&self, location: u32) -> Option<(&shader::Uniform, u32, u32)> {
        let (uniform, element) = *self.locations.get(location as usize)?;
        let uniform = &self.program.uniforms[uniform as usize];
        Some((uniform, element, uniform.size as u32 - element))
    }

    /// Sets uniforms from words that the page passed as floats (`float`) or integers.
    pub fn set(
        &self,
        location: u32,
        rows: u32,
        columns: u32,
        words: &[u32],
        float: bool,
    ) -> Result<(), u32> {
        let (uniform, element, left) = self.at(location).ok_or(INVALID_OPERATION)?;
        let each = (rows * columns) as usize;
        match uniform.place {
            UniformPlace::Sampler { first_slot } => {
                let mut units = self.units.borrow_mut();
                let slots = units.iter_mut().skip((first_slot + element) as usize);
                for (unit, word) in slots.zip(words).take(left as usize) {
                    *unit = *word;
                }
            }
            UniformPlace::Default {
                offset,
                array_stride,
                matrix_stride,
            } => {
                if shape(uniform.ty) != (rows, columns) {
                    return Err(INVALID_OPERATION);
                }
                let bool = is_bool(uniform.ty);
                let mut values = self.values.borrow_mut();
                let mut changed = false;
                for (at, value) in words.chunks_exact(each).take(left as usize).enumerate() {
                    let start = offset + (element + at as u32) * array_stride;
                    for (column, value) in value.chunks_exact(rows as usize).enumerate() {
                        let start = (start + column as u32 * matrix_stride) as usize;
                        let Some(to) = values.get_mut(start..start + rows as usize * 4) else {
                            return Err(INVALID_OPERATION);
                        };
                        for (to, word) in to.chunks_exact_mut(4).zip(value) {
                            let word = match (bool, float) {
                                (false, _) => *word,
                                (true, true) => u32::from(f32::from_bits(*word) != 0.),
                                (true, false) => u32::from(*word != 0),
                            };
                            let word = word.to_le_bytes();
                            changed |= to != word;
                            to.copy_from_slice(&word);
                        }
                    }
                }
                if changed {
                    self.placed.set(None);
                }
            }
            UniformPlace::Block { .. } => return Err(INVALID_OPERATION),
        }
        Ok(())
    }

    /// The words of one element, by columns.
    pub fn get(&self, location: u32) -> Vec<u32> {
        let Some((uniform, element, _)) = self.at(location) else {
            return Vec::new();
        };
        match uniform.place {
            UniformPlace::Sampler { first_slot } => {
                let slot = (first_slot + element) as usize;
                self.units.borrow().get(slot).copied().into_iter().collect()
            }
            UniformPlace::Default {
                offset,
                array_stride,
                matrix_stride,
            } => {
                let (rows, columns) = shape(uniform.ty);
                let values = self.values.borrow();
                let start = offset + element * array_stride;
                (0..columns)
                    .flat_map(|column| (0..rows).map(move |row| (column, row)))
                    .map(|(column, row)| {
                        let at = (start + column * matrix_stride + row * 4) as usize;
                        values.get(at..at + 4).map_or(0, |bytes| {
                            u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
                        })
                    })
                    .collect()
            }
            UniformPlace::Block { .. } => Vec::new(),
        }
    }

    pub fn is_sampler(&self, location: u32) -> bool {
        self.at(location)
            .is_some_and(|(uniform, ..)| matches!(uniform.place, UniformPlace::Sampler { .. }))
    }

    pub fn is_float(&self, location: u32) -> bool {
        self.at(location).is_some_and(|(uniform, ..)| {
            matches!(uniform.place, UniformPlace::Default { .. })
                && !matches!(
                    uniform.ty,
                    INT | INT_VEC2
                        | INT_VEC3
                        | INT_VEC4
                        | UNSIGNED_INT
                        | UNSIGNED_INT_VEC2
                        | UNSIGNED_INT_VEC3
                        | UNSIGNED_INT_VEC4
                )
                && !is_bool(uniform.ty)
        })
    }

    /// Puts the plain uniforms where the next draw finds them.
    pub fn place(&self, recorder: &mut Recorder, depth_range: [f32; 2]) -> Placed {
        if let Some(places) = self.depth_range {
            let [near, far] = depth_range;
            let mut values = self.values.borrow_mut();
            for (place, value) in places.into_iter().zip([near, far, far - near]) {
                let place = place as usize;
                if let Some(to) = values.get_mut(place..place.saturating_add(4))
                    && to != value.to_le_bytes()
                {
                    to.copy_from_slice(&value.to_le_bytes());
                    self.placed.set(None);
                }
            }
        }
        if let Some(placed) = self.placed.get()
            && placed.batch == recorder.batch()
        {
            return placed;
        }
        let alignment = recorder.gpu().limits.min_uniform_buffer_offset_alignment;
        let (chunk, offset) = recorder.push(&self.values.borrow(), alignment as usize);
        let placed = Placed {
            batch: recorder.batch(),
            chunk,
            offset,
        };
        self.placed.set(Some(placed));
        placed
    }
}

fn module(
    device: &wgpu::Device,
    module: Result<naga::Module, String>,
) -> Option<wgpu::ShaderModule> {
    let module = module
        .inspect_err(|error| log::error!("WebGL: a shader could not be built: {error}"))
        .ok()?;
    let descriptor = wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Naga(std::borrow::Cow::Owned(module)),
    };
    // With all checks, those for loops without an end too. Compilers of drivers may take such a loop
    // as a reason to leave out the checks of memory after it, so a page could read what is not its.
    Some(device.create_shader_module(descriptor))
}
