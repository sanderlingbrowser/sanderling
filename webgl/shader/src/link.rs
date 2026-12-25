//! Joins two shaders: matches their variables and gives each its place.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::ast::*;
use crate::gl::type_number;
use crate::program::*;
use crate::types::{Dimension, Precision, SamplerType, Scalar, Struct, Type, Types};
use crate::{Shader, Stage};

/// What both vertex and fragment shader may write to or read from between them.
const MAX_VARYING_LOCATIONS: usize = 31;
const MAX_FEEDBACK_BUFFERS: usize = 4;
const MAX_OUTPUTS: u32 = 8;
/// The most bytes that the plain uniforms or a block may take, which every device can bind.
const LARGEST_BLOCK: u32 = 1 << 16;
/// Far above what any device can bind, but few enough to list.
const MAX_BLOCKS: u32 = 256;
const MAX_SAMPLERS: u32 = 1024;
/// The most bytes in the names of all uniforms. A name comes again for each element of an array
/// of structs.
const LONGEST_NAMES: usize = 16 << 20;

/// What the modules need to know about the program and the public fields do not say.
#[derive(Clone, Debug, Default)]
pub struct Interface {
    pub vertex: HashMap<GlobalId, Place>,
    pub fragment: HashMap<GlobalId, Place>,
    pub varyings: Vec<VaryingLocation>,
    pub samplers: Vec<SamplerType>,
    pub feedback: Vec<FeedbackSource>,
}

/// Where a global of one of the shaders went.
#[derive(Clone, Copy, Debug)]
pub enum Place {
    Attribute {
        location: u32,
    },
    Uniform {
        offset: u32,
        first_sampler: u32,
    },
    /// The first of [`Program::blocks`] that belongs to it.
    Block {
        first: u32,
    },
    Output {
        location: u32,
    },
}

/// Up to four numbers that go from the vertex to the fragment shader together.
#[derive(Clone, Debug)]
pub struct VaryingLocation {
    pub scalar: Scalar,
    pub flat: bool,
    pub centroid: bool,
    pub size: u8,
    pub parts: Vec<VaryingPart>,
}

/// A scalar or vector within a varying.
#[derive(Clone, Debug)]
pub struct VaryingPart {
    /// The variable in the vertex and in the fragment shader.
    pub vertex: GlobalId,
    pub fragment: GlobalId,
    pub leaf: Leaf,
}

/// A scalar or vector within a variable, and the indices that lead to it.
#[derive(Clone, Debug)]
pub struct Leaf {
    pub path: Vec<u32>,
    pub ty: Type,
}

#[derive(Clone, Debug)]
pub struct FeedbackSource {
    pub global: GlobalId,
    pub element: Option<u32>,
}

/// Joins a vertex and a fragment shader.
pub fn link(
    vertex: &Arc<Shader>,
    fragment: &Arc<Shader>,
    options: &LinkOptions,
) -> Result<Program, String> {
    if (vertex.0.stage, fragment.0.stage) != (Stage::Vertex, Stage::Fragment) {
        return Err("a program needs a vertex and a fragment shader".into());
    }
    let uses = |shader: &Shader, special| {
        shader
            .0
            .used_globals()
            .any(|(_, global)| global.storage == Storage::Special(special))
    };
    let mut program = Program {
        attributes: Vec::new(),
        uniforms: Vec::new(),
        default_block_size: 0,
        blocks: Vec::new(),
        samplers: Vec::new(),
        outputs: Vec::new(),
        feedback: Vec::new(),
        feedback_strides: Vec::new(),
        uses_point_size: uses(vertex, Special::PointSize),
        uses_point_coord: uses(fragment, Special::PointCoord),
        writes_depth: uses(fragment, Special::FragDepth),
        uses_discard: fragment.0.reachable.iter().any(|&function| {
            fragment
                .0
                .function(function)
                .body
                .as_deref()
                .is_some_and(discards)
        }),
        uses_vertex_id: uses(vertex, Special::VertexId),
        uses_instance_id: uses(vertex, Special::InstanceId),
        vertex: vertex.clone(),
        fragment: fragment.clone(),
        interface: Interface::default(),
    };
    link_attributes(&mut program, &vertex.0, options)?;
    link_uniforms(&mut program, &vertex.0, &fragment.0)?;
    link_blocks(&mut program, &vertex.0, &fragment.0)?;
    program.interface.varyings = link_varyings(&vertex.0, &fragment.0)?;
    link_outputs(&mut program, &fragment.0)?;
    link_feedback(&mut program, &vertex.0, options)?;
    Ok(program)
}

fn discards(statements: &[Stmt]) -> bool {
    statements.iter().any(|statement| match statement {
        Stmt::Discard => true,
        Stmt::Block(body) | Stmt::Loop { body, .. } => discards(body),
        Stmt::If { accept, reject, .. } => discards(accept) || discards(reject),
        Stmt::Switch { cases, .. } => cases.iter().any(|case| discards(&case.body)),
        _ => false,
    })
}

fn globals(ast: &Ast, storage: Storage) -> impl Iterator<Item = (GlobalId, &Global)> {
    ast.used_globals()
        .filter(move |(_, global)| global.storage == storage)
}

fn link_attributes(
    program: &mut Program,
    vertex: &Ast,
    options: &LinkOptions,
) -> Result<(), String> {
    let limit = if options.max_attributes == 0 {
        16
    } else {
        options.max_attributes.min(32)
    };
    let mut taken = 0u64;
    let mask = |location: u32, columns: u32| ((1u64 << columns) - 1) << location;
    let mut unplaced = Vec::new();
    for (id, global) in globals(vertex, Storage::Attribute) {
        let columns = match global.ty {
            Type::Matrix { columns, .. } => columns.into(),
            Type::Scalar(_) | Type::Vector(..) => 1,
            _ => return Err(format!("the attribute {} has the wrong type", global.name)),
        };
        let bound = options.attribute_locations.iter().rev();
        let bound = bound.into_iter().find(|(name, _)| *name == global.name);
        let Some(location) = global.location.or(bound.map(|(_, location)| *location)) else {
            unplaced.push((id, global, columns));
            continue;
        };
        if location >= limit || location + columns > limit {
            return Err(format!(
                "the attribute {} has too high a location",
                global.name
            ));
        }
        if taken & mask(location, columns) != 0 {
            return Err(format!("the attribute {} shares its location", global.name));
        }
        taken |= mask(location, columns);
        add_attribute(program, id, global, location, columns);
    }
    for (id, global, columns) in unplaced {
        let location = (0..(limit + 1).saturating_sub(columns))
            .find(|location| taken & mask(*location, columns) == 0)
            .ok_or("there are too many attributes")?;
        taken |= mask(location, columns);
        add_attribute(program, id, global, location, columns);
    }
    Ok(())
}

fn add_attribute(
    program: &mut Program,
    id: GlobalId,
    global: &Global,
    location: u32,
    columns: u32,
) {
    program
        .interface
        .vertex
        .insert(id, Place::Attribute { location });
    program.attributes.push(Attribute {
        name: global.name.clone(),
        location,
        ty: type_number(global.ty),
        size: 1,
        columns,
    });
}

/// A uniform variable or block with its number in each shader that uses it.
struct Shared<'a> {
    ast: &'a Ast,
    global: &'a Global,
    vertex: Option<GlobalId>,
    fragment: Option<GlobalId>,
}

impl Shared<'_> {
    fn place(&self, interface: &mut Interface, place: Place) {
        if let Some(id) = self.vertex {
            interface.vertex.insert(id, place);
        }
        if let Some(id) = self.fragment {
            interface.fragment.insert(id, place);
        }
    }
}

/// Finds what both shaders have under the same name.
fn share<'a>(
    vertex: impl Iterator<Item = (GlobalId, &'a Global)>,
    fragment: impl Iterator<Item = (GlobalId, &'a Global)>,
    asts: [&'a Ast; 2],
) -> Result<Vec<Shared<'a>>, String> {
    let mut shared: Vec<Shared> = vertex
        .map(|(id, global)| Shared {
            ast: asts[0],
            global,
            vertex: Some(id),
            fragment: None,
        })
        .collect();
    let names: HashMap<&str, usize> = shared
        .iter()
        .enumerate()
        .map(|(index, one)| (one.global.name.as_str(), index))
        .collect();
    for (id, global) in fragment {
        let Some(&index) = names.get(global.name.as_str()) else {
            shared.push(Shared {
                ast: asts[1],
                global,
                vertex: None,
                fragment: Some(id),
            });
            continue;
        };
        let first = &mut shared[index];
        // Structs within structs may have more fields than it is fair to compare.
        for (ast, ty) in [(first.ast, first.global.ty), (asts[1], global.ty)] {
            let ty = match ty {
                Type::Array(index) => ast.types.array(index).0,
                ty => ty,
            };
            if ast.types.layout(ty, false).size > LARGEST_BLOCK {
                return Err(format!("{} is too large", global.name));
            }
        }
        if !first
            .ast
            .types
            .same(first.global.ty, &asts[1].types, global.ty)
            || first.global.instanced != global.instanced
            || global.ty.scalar().is_some()
                && !same_precision(first.global.precision, global.precision)
        {
            return Err(format!("{} differs between the shaders", global.name));
        }
        first.fragment = Some(id);
    }
    Ok(shared)
}

fn same_precision(a: Precision, b: Precision) -> bool {
    a == b || a == Precision::Default || b == Precision::Default
}

fn link_uniforms(program: &mut Program, vertex: &Ast, fragment: &Ast) -> Result<(), String> {
    let shared = share(
        globals(vertex, Storage::Uniform),
        globals(fragment, Storage::Uniform),
        [vertex, fragment],
    )?;
    let mut end = 0u32;
    let mut names = 0;
    for one in shared {
        let types = &one.ast.types;
        let layout = types.layout(one.global.ty, false);
        let offset = if layout.size > 0 {
            end.next_multiple_of(layout.align)
        } else {
            end
        };
        end = offset + layout.size;
        let first_sampler = program.samplers.len() as u32;
        let last_sampler = types
            .sampler_count(one.global.ty)
            .saturating_add(first_sampler);
        if end > LARGEST_BLOCK || last_sampler > MAX_SAMPLERS {
            return Err("there are too many uniforms".into());
        }
        one.place(
            &mut program.interface,
            Place::Uniform {
                offset,
                first_sampler,
            },
        );
        flatten_uniforms(types, one.global.ty, &one.global.name, &mut |leaf| {
            let place = if let Type::Sampler(sampler) = leaf.ty {
                for _ in 0..leaf.length.unwrap_or(1) {
                    program.interface.samplers.push(sampler);
                    program.samplers.push(SamplerSlot {
                        ty: type_number(leaf.ty),
                        vertex: one.vertex.is_some(),
                        fragment: one.fragment.is_some(),
                    });
                }
                UniformPlace::Sampler {
                    first_slot: first_sampler + leaf.first_sampler,
                }
            } else {
                UniformPlace::Default {
                    offset: offset + leaf.offset,
                    array_stride: leaf.array_stride,
                    matrix_stride: leaf.matrix_stride,
                }
            };
            names += leaf.name.len();
            program.uniforms.push(leaf.uniform(place));
        });
        if names > LONGEST_NAMES {
            return Err("the names of the uniforms are too long".into());
        }
    }
    program.default_block_size = end.next_multiple_of(16);
    Ok(())
}

/// A uniform that is neither a struct nor an array of structs.
struct UniformLeaf {
    name: String,
    ty: Type,
    length: Option<u32>,
    offset: u32,
    first_sampler: u32,
    array_stride: u32,
    matrix_stride: u32,
    row_major: bool,
}

impl UniformLeaf {
    fn uniform(self, place: UniformPlace) -> Uniform {
        Uniform {
            name: self.name,
            ty: type_number(self.ty),
            size: self.length.unwrap_or(1) as i32,
            place,
        }
    }
}

fn flatten_uniforms(types: &Types, ty: Type, name: &str, visit: &mut impl FnMut(UniformLeaf)) {
    let leaf = UniformLeaf {
        name: name.into(),
        ty,
        length: None,
        offset: 0,
        first_sampler: 0,
        array_stride: 0,
        matrix_stride: 0,
        row_major: false,
    };
    flatten(types, leaf, visit);
}

/// Visits all uniforms in `part`, whose layout is not filled in yet.
fn flatten(types: &Types, part: UniformLeaf, visit: &mut impl FnMut(UniformLeaf)) {
    match part.ty {
        Type::Struct(index) => flatten_fields(
            types,
            types.structure(index),
            &format!("{}.", part.name),
            &part,
            visit,
        ),
        Type::Array(index) => {
            let (element, length) = types.array(index);
            let layout = types.layout(part.ty, part.row_major);
            if let Type::Struct(_) | Type::Array(_) = element {
                for number in 0..length {
                    let element = UniformLeaf {
                        name: format!("{}[{number}]", part.name),
                        ty: element,
                        offset: part.offset + number * layout.array_stride,
                        first_sampler: part.first_sampler + number * types.sampler_count(element),
                        ..part
                    };
                    flatten(types, element, visit);
                }
            } else {
                visit(UniformLeaf {
                    name: format!("{}[0]", part.name),
                    ty: element,
                    length: Some(length),
                    array_stride: layout.array_stride,
                    matrix_stride: layout.matrix_stride,
                    ..part
                });
            }
        }
        _ => {
            let matrix_stride = types.layout(part.ty, part.row_major).matrix_stride;
            visit(UniformLeaf {
                matrix_stride,
                ..part
            });
        }
    }
}

fn flatten_fields(
    types: &Types,
    structure: &Struct,
    prefix: &str,
    part: &UniformLeaf,
    visit: &mut impl FnMut(UniformLeaf),
) {
    for field in &structure.fields {
        let leaf = UniformLeaf {
            name: format!("{prefix}{}", field.name),
            ty: field.ty,
            length: None,
            offset: part.offset + types.field_offset(field, part.row_major),
            first_sampler: part.first_sampler + field.first_sampler,
            array_stride: 0,
            matrix_stride: 0,
            row_major: part.row_major || field.row_major,
        };
        flatten(types, leaf, visit);
    }
}

fn link_blocks(program: &mut Program, vertex: &Ast, fragment: &Ast) -> Result<(), String> {
    // std140 blocks are active even if nothing reads them.
    fn blocks(ast: &Ast) -> impl Iterator<Item = (GlobalId, &Global)> {
        (0..)
            .zip(&ast.globals)
            .filter(|(_, global)| global.storage == Storage::Block)
    }
    let mut names = 0;
    for one in share(blocks(vertex), blocks(fragment), [vertex, fragment])? {
        let types = &one.ast.types;
        let (ty, length) = match one.global.ty {
            Type::Array(index) => {
                let (ty, length) = types.array(index);
                (ty, Some(length))
            }
            ty => (ty, None),
        };
        let Type::Struct(index) = ty else {
            return Err("a uniform block is not a struct".into());
        };
        let first = program.blocks.len() as u32;
        let size = types.layout(ty, false).size;
        if size > LARGEST_BLOCK || length.unwrap_or(1) > MAX_BLOCKS - first.min(MAX_BLOCKS) {
            return Err("the uniform blocks are too large".into());
        }
        one.place(&mut program.interface, Place::Block { first });
        let first_uniform = program.uniforms.len() as u32;
        let name = &one.global.name;
        let prefix = if one.global.instanced {
            format!("{name}.")
        } else {
            String::new()
        };
        let whole = UniformLeaf {
            name: String::new(),
            ty,
            length: None,
            offset: 0,
            first_sampler: 0,
            array_stride: 0,
            matrix_stride: 0,
            row_major: false,
        };
        flatten_fields(
            types,
            types.structure(index),
            &prefix,
            &whole,
            &mut |leaf| {
                let place = UniformPlace::Block {
                    block: first,
                    offset: leaf.offset,
                    array_stride: leaf.array_stride,
                    matrix_stride: leaf.matrix_stride,
                    row_major: leaf.row_major && leaf.ty.is_matrix(),
                };
                names += leaf.name.len();
                program.uniforms.push(leaf.uniform(place));
            },
        );
        if names > LONGEST_NAMES {
            return Err("the names of the uniforms are too long".into());
        }
        let uses = |ast: &Ast, id: Option<GlobalId>| id.is_some_and(|id| ast.global(id).used);
        for element in 0..length.unwrap_or(1) {
            program.blocks.push(Block {
                name: match length {
                    Some(_) => format!("{name}[{element}]"),
                    None => name.clone(),
                },
                size,
                binding: 1 + first + element,
                vertex: uses(vertex, one.vertex),
                fragment: uses(fragment, one.fragment),
                uniforms: (first_uniform..program.uniforms.len() as u32).collect(),
            });
        }
    }
    Ok(())
}

/// Visits all scalars, vectors and columns of matrices in a type.
fn visit_leaves(types: &Types, ty: Type, path: &mut Vec<u32>, visit: &mut impl FnMut(Leaf)) {
    let mut each = |ty: Type, index: u32| {
        path.push(index);
        visit_leaves(types, ty, path, visit);
        path.pop();
    };
    match ty {
        Type::Struct(index) => {
            for field in &types.structure(index).fields {
                if let Some(member) = field.member {
                    each(field.ty, member);
                }
            }
        }
        Type::Array(index) => {
            let (element, length) = types.array(index);
            (0..length).for_each(|index| each(element, index));
        }
        Type::Matrix { columns, rows } => {
            let column = Type::Vector(Scalar::Float, rows);
            (0..columns.into()).for_each(|index| each(column, index));
        }
        Type::Scalar(_) | Type::Vector(..) => visit(Leaf {
            path: path.clone(),
            ty,
        }),
        Type::Void | Type::Sampler(_) => {}
    }
}

pub fn leaves(types: &Types, ty: Type) -> Vec<Leaf> {
    let mut found = Vec::new();
    visit_leaves(types, ty, &mut Vec::new(), &mut |leaf| found.push(leaf));
    found
}

fn link_varyings(vertex: &Ast, fragment: &Ast) -> Result<Vec<VaryingLocation>, String> {
    let sources: HashMap<&str, (GlobalId, &Global)> = (0..)
        .zip(&vertex.globals)
        .filter(|(_, global)| global.storage == Storage::Varying)
        .map(|(id, global)| (global.name.as_str(), (id, global)))
        .collect();
    let mut parts = Vec::new();
    for (id, global) in globals(fragment, Storage::Varying) {
        let name = &global.name;
        let &(source_id, source) = sources
            .get(name.as_str())
            .ok_or_else(|| format!("the vertex shader does not declare the varying {name}"))?;
        // Each number of an array takes a part, so ask before making a list of them.
        if fragment.types.layout(global.ty, false).size > 16 * 4 * MAX_VARYING_LOCATIONS as u32 {
            return Err("there are too many varyings".into());
        }
        if !vertex.types.same(source.ty, &fragment.types, global.ty) || source.flat != global.flat {
            return Err(format!("the varying {name} differs between the shaders"));
        }
        for leaf in leaves(&fragment.types, global.ty) {
            let part = VaryingPart {
                vertex: source_id,
                fragment: id,
                leaf,
            };
            parts.push((part, global.flat, global.centroid));
        }
        if parts.len() > 4 * MAX_VARYING_LOCATIONS {
            return Err("there are too many varyings".into());
        }
    }
    // Large ones first, so that small ones fill the gaps.
    parts.sort_by_key(|(part, ..)| std::cmp::Reverse(part.leaf.ty.components()));
    let mut locations: Vec<VaryingLocation> = Vec::new();
    for (part, flat, centroid) in parts {
        let size = part.leaf.ty.components();
        let scalar = part
            .leaf
            .ty
            .scalar()
            .filter(|scalar| *scalar != Scalar::Bool);
        let scalar = scalar.ok_or("a varying cannot be a bool")?;
        let fitting = locations.iter_mut().find(|location| {
            (location.scalar, location.flat, location.centroid) == (scalar, flat, centroid)
                && location.size + size <= 4
        });
        match fitting {
            Some(location) => {
                location.size += size;
                location.parts.push(part);
            }
            None => locations.push(VaryingLocation {
                scalar,
                flat,
                centroid,
                size,
                parts: vec![part],
            }),
        }
    }
    if locations.len() > MAX_VARYING_LOCATIONS {
        return Err("there are too many varyings".into());
    }
    Ok(locations)
}

fn link_outputs(program: &mut Program, fragment: &Ast) -> Result<(), String> {
    let mut taken = HashSet::new();
    for (id, global) in fragment.used_globals() {
        let (ty, size) = match global.ty {
            Type::Array(index) => fragment.types.array(index),
            ty => (ty, 1),
        };
        let (location, size) = match global.storage {
            Storage::Special(Special::FragColor) if fragment.broadcasts => (0, MAX_OUTPUTS),
            Storage::Output | Storage::Special(Special::FragColor | Special::FragData) => {
                (global.location.unwrap_or(0), size)
            }
            _ => continue,
        };
        for location in location..location.saturating_add(size) {
            if location >= MAX_OUTPUTS || !taken.insert(location) {
                return Err(format!("the output {} has a wrong location", global.name));
            }
        }
        program
            .interface
            .fragment
            .insert(id, Place::Output { location });
        program.outputs.push(Output {
            name: global.name.clone(),
            location,
            ty: type_number(ty),
            size: size as i32,
        });
    }
    Ok(())
}

fn link_feedback(program: &mut Program, vertex: &Ast, options: &LinkOptions) -> Result<(), String> {
    let names = options.feedback_varyings;
    if options.feedback_separate && names.len() > MAX_FEEDBACK_BUFFERS {
        return Err("there are too many feedback varyings".into());
    }
    let mut seen = HashSet::new();
    let mut offset = 0;
    for (index, name) in names.iter().enumerate() {
        let missing = || format!("there is no varying {name}");
        if !seen.insert(name) {
            return Err(format!("the varying {name} is captured twice"));
        }
        let (variable, element) = match name.strip_suffix(']').and_then(|name| name.split_once('['))
        {
            Some((variable, element)) => (
                variable,
                Some(element.parse::<u32>().map_err(|_| missing())?),
            ),
            None => (name.as_str(), None),
        };
        let captured = Storage::Varying;
        let (id, global) = (0..)
            .zip(&vertex.globals)
            .find(|(_, global)| {
                let special = matches!(
                    global.storage,
                    Storage::Special(Special::Position | Special::PointSize)
                );
                global.name == variable && (global.storage == captured || special)
            })
            .ok_or_else(missing)?;
        let (ty, length) = match global.ty {
            Type::Array(index) => vertex.types.array(index),
            ty => (ty, 1),
        };
        if element.is_some_and(|element| element >= length || global.ty == ty)
            || matches!(ty, Type::Struct(_) | Type::Array(_))
        {
            return Err(missing());
        }
        let size = if element.is_some() { 1 } else { length };
        let words = size * u32::from(ty.components());
        // Far above every limit that WebGL reports, and the caller checks those.
        if words + offset > 256 {
            return Err("the feedback varyings are too large".into());
        }
        program.feedback.push(Feedback {
            name: name.clone(),
            ty: type_number(ty),
            size: size as i32,
            buffer: if options.feedback_separate {
                index as u32
            } else {
                0
            },
            offset,
            words,
        });
        program.interface.feedback.push(FeedbackSource {
            global: id,
            element,
        });
        if options.feedback_separate {
            program.feedback_strides.push(words);
        } else {
            offset += words;
        }
    }
    if !options.feedback_separate && !names.is_empty() {
        program.feedback_strides.push(offset);
    }
    Ok(())
}

impl SamplerType {
    /// The number of coordinates, without the layer of an array.
    pub fn coordinates(self) -> u8 {
        match self.dimension {
            Dimension::D2 | Dimension::D2Array => 2,
            Dimension::D3 | Dimension::Cube => 3,
        }
    }
}
