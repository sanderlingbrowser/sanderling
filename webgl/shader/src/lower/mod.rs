//! Builds the naga modules of a program.

mod body;
mod builtin;
mod entry;
mod expression;
mod place;
mod statement;
mod texture;

use std::cell::Cell;
use std::collections::HashMap;
use std::num::NonZeroU32;

use naga::{
    AddressSpace, ArraySize, Expression, FastHashMap, GlobalVariable, Handle, ImageClass,
    ImageDimension, Module, ResourceBinding, ScalarKind, Span, StructMember, TypeInner, VectorSize,
};

use crate::ast::*;
use crate::link::Place;
use crate::program::*;
use crate::types::{Dimension, SamplerType, Scalar, Type};
use body::Body;

pub use entry::{fragment, vertex};

/// How deeply constants may refer to each other and still be known when translating.
const DEEPEST_CONSTANT: u32 = 32;
/// How many expressions a module may look at to find constants. Constants that mention others
/// several times could take exponential time.
const MOST_EVALUATED: u32 = 1 << 22;
/// How deeply calls that pass on samplers may nest.
const DEEPEST_SAMPLER_CALL: u32 = 32;
/// How deeply statements and expressions may nest in all functions of such a chain together, which
/// is as much as a single function may have.
const DEEPEST_NESTING: u32 = 600;
/// How much a module may contain. Copies of functions for many samplers could add up without end.
const MOST_EXPRESSIONS: usize = 2_000_000;
const MOST_FUNCTIONS: usize = 4096;

/// A module while it is being built. Everything is added when something first needs it.
struct Builder<'a> {
    ast: &'a Ast,
    program: &'a Program,
    places: &'a HashMap<GlobalId, Place>,
    module: Module,
    types: FastHashMap<Type, Handle<naga::Type>>,
    globals: FastHashMap<GlobalId, Global>,
    buffers: FastHashMap<u32, Handle<GlobalVariable>>,
    textures: FastHashMap<u32, Texture>,
    /// Arrays of constants, by the expression that lists them.
    tables: FastHashMap<ExprId, Handle<GlobalVariable>>,
    /// Functions, by the samplers that their parameters stand for.
    functions: FastHashMap<(FunctionId, Vec<u32>), Handle<naga::Function>>,
    expressions: usize,
    sampler_calls: u32,
    /// How deeply everything nests in the functions that are being built.
    nesting: u32,
    /// How many expressions may still be looked at to find constants.
    evaluations: Cell<u32>,
}

/// What became of a global.
#[derive(Clone, Copy)]
enum Global {
    Variable(Handle<GlobalVariable>),
    Constant(Handle<naga::Constant>),
    /// In the uniform buffer with this binding.
    Uniform {
        binding: u32,
        offset: u32,
    },
}

#[derive(Clone, Copy)]
struct Texture {
    image: Handle<GlobalVariable>,
    sampler: Handle<GlobalVariable>,
}

fn naga_scalar(scalar: Scalar) -> naga::Scalar {
    match scalar {
        Scalar::Float => naga::Scalar::F32,
        Scalar::Int => naga::Scalar::I32,
        Scalar::Uint => naga::Scalar::U32,
        Scalar::Bool => naga::Scalar::BOOL,
    }
}

fn naga_size(size: u8) -> VectorSize {
    match size {
        2 => VectorSize::Bi,
        3 => VectorSize::Tri,
        _ => VectorSize::Quad,
    }
}

/// None for numbers that are not finite, which naga does not allow.
fn naga_literal(literal: Literal) -> Option<naga::Literal> {
    Some(match literal {
        Literal::Float(value) if !value.is_finite() => return None,
        Literal::Float(value) => naga::Literal::F32(value),
        Literal::Int(value) => naga::Literal::I32(value),
        Literal::Uint(value) => naga::Literal::U32(value),
        Literal::Bool(value) => naga::Literal::Bool(value),
    })
}

impl<'a> Builder<'a> {
    fn new(program: &'a Program, ast: &'a Ast, places: &'a HashMap<GlobalId, Place>) -> Self {
        let mut module = Module::default();
        // GLSL allows derivatives everywhere. Their values are just not defined in some places.
        let filter = naga::diagnostic_filter::DiagnosticFilterNode {
            inner: naga::diagnostic_filter::DiagnosticFilter {
                new_severity: naga::diagnostic_filter::Severity::Off,
                triggering_rule: naga::diagnostic_filter::FilterableTriggeringRule::Standard(
                    naga::diagnostic_filter::StandardFilterableTriggeringRule::DerivativeUniformity,
                ),
            },
            parent: None,
        };
        module.diagnostic_filter_leaf =
            Some(module.diagnostic_filters.append(filter, Span::UNDEFINED));
        Builder {
            ast,
            program,
            places,
            module,
            types: FastHashMap::default(),
            globals: FastHashMap::default(),
            buffers: FastHashMap::default(),
            textures: FastHashMap::default(),
            tables: FastHashMap::default(),
            functions: FastHashMap::default(),
            expressions: 0,
            sampler_calls: 0,
            nesting: 0,
            evaluations: Cell::new(MOST_EVALUATED),
        }
    }

    fn add_type(&mut self, name: Option<String>, inner: TypeInner) -> Handle<naga::Type> {
        self.module
            .types
            .insert(naga::Type { name, inner }, Span::UNDEFINED)
    }

    fn ty(&mut self, ty: Type) -> Result<Handle<naga::Type>, String> {
        if let Some(&handle) = self.types.get(&ty) {
            return Ok(handle);
        }
        let mut name = None;
        let inner = match ty {
            Type::Void | Type::Sampler(_) => return Err("a value of a type without values".into()),
            Type::Scalar(scalar) => TypeInner::Scalar(naga_scalar(scalar)),
            Type::Vector(scalar, size) => TypeInner::Vector {
                size: naga_size(size),
                scalar: naga_scalar(scalar),
            },
            Type::Matrix { columns, rows } => TypeInner::Matrix {
                columns: naga_size(columns),
                rows: naga_size(rows),
                scalar: naga::Scalar::F32,
            },
            Type::Array(index) => {
                let (element, length) = self.ast.types.array(index);
                let base = self.ty(element)?;
                let (size, align) = self.measure(element);
                let length = NonZeroU32::new(length).ok_or("an empty array")?;
                TypeInner::Array {
                    base,
                    size: ArraySize::Constant(length),
                    stride: size.next_multiple_of(align),
                }
            }
            Type::Struct(index) => {
                let structure = self.ast.types.structure(index);
                name = Some(structure.name.clone());
                let mut members = Vec::new();
                let (mut end, mut align) = (0u32, 1);
                for field in structure
                    .fields
                    .iter()
                    .filter(|field| field.member.is_some())
                {
                    let (field_size, field_align) = self.measure(field.ty);
                    let offset = end.next_multiple_of(field_align);
                    let ty = self.ty(field.ty)?;
                    members.push(StructMember {
                        name: Some(field.name.clone()),
                        ty,
                        binding: None,
                        offset,
                    });
                    end = offset + field_size;
                    align = align.max(field_align);
                }
                if members.is_empty() {
                    return Err("a struct without values".into());
                }
                TypeInner::Struct {
                    members,
                    span: end.next_multiple_of(align),
                }
            }
        };
        let handle = self.add_type(name, inner);
        self.types.insert(ty, handle);
        Ok(handle)
    }

    /// The size and alignment that naga expects of a type outside of buffers.
    fn measure(&self, ty: Type) -> (u32, u32) {
        let vector = |scalar, size: u8| {
            let width = if scalar == Scalar::Bool { 1 } else { 4 };
            (
                width * u32::from(size),
                width * u32::from(size).next_power_of_two(),
            )
        };
        match ty {
            Type::Void | Type::Sampler(_) => (0, 1),
            Type::Scalar(scalar) => vector(scalar, 1),
            Type::Vector(scalar, size) => vector(scalar, size),
            Type::Matrix { columns, rows } => {
                let (_, align) = vector(Scalar::Float, rows);
                (align * u32::from(columns), align)
            }
            Type::Array(index) => {
                let (element, length) = self.ast.types.array(index);
                let (size, align) = self.measure(element);
                (size.next_multiple_of(align) * length, align)
            }
            Type::Struct(index) => {
                let (mut end, mut align) = (0u32, 1);
                for field in &self.ast.types.structure(index).fields {
                    let (field_size, field_align) = self.measure(field.ty);
                    end = end.next_multiple_of(field_align) + field_size;
                    align = align.max(field_align);
                }
                (end.next_multiple_of(align), align)
            }
        }
    }

    fn add_variable(
        &mut self,
        name: &str,
        space: AddressSpace,
        binding: Option<(u32, u32)>,
        ty: Handle<naga::Type>,
        init: Option<Handle<Expression>>,
    ) -> Handle<GlobalVariable> {
        let variable = GlobalVariable {
            name: (!name.is_empty()).then(|| name.into()),
            space,
            binding: binding.map(|(group, binding)| ResourceBinding { group, binding }),
            ty,
            init,
            memory_decorations: naga::MemoryDecorations::empty(),
        };
        self.module
            .global_variables
            .append(variable, Span::UNDEFINED)
    }

    /// Finds or makes what stands for a global.
    fn global(&mut self, id: GlobalId) -> Result<Global, String> {
        if let Some(&global) = self.globals.get(&id) {
            return Ok(global);
        }
        let ast = self.ast;
        let source = ast.global(id);
        let global = match (source.storage, self.places.get(&id)) {
            (Storage::Uniform, Some(&Place::Uniform { offset, .. })) => {
                Global::Uniform { binding: 0, offset }
            }
            (Storage::Block, Some(&Place::Block { first })) => Global::Uniform {
                binding: 1 + first,
                offset: 0,
            },
            (Storage::Uniform | Storage::Block, _) => {
                return Err(format!("the uniform {} has no place", source.name));
            }
            _ => {
                let ty = self.ty(source.ty)?;
                let init = source
                    .init
                    .and_then(|init| self.constant(init, &[]).transpose());
                let init = init.transpose()?;
                match init {
                    // Anything else might be indexed at run time, which needs a variable.
                    Some(init)
                        if source.storage == Storage::Const
                            && matches!(source.ty, Type::Scalar(_) | Type::Vector(..)) =>
                    {
                        let constant = naga::Constant {
                            name: None,
                            ty,
                            init,
                        };
                        Global::Constant(self.module.constants.append(constant, Span::UNDEFINED))
                    }
                    _ => Global::Variable(self.add_variable(
                        &source.name,
                        AddressSpace::Private,
                        None,
                        ty,
                        init,
                    )),
                }
            }
        };
        self.globals.insert(id, global);
        Ok(global)
    }

    /// The variable for something that is neither uniform nor constant.
    fn variable(&mut self, id: GlobalId) -> Result<Handle<GlobalVariable>, String> {
        match self.global(id)? {
            Global::Variable(variable) => Ok(variable),
            _ => Err(format!("{} is no variable", self.ast.global(id).name)),
        }
    }

    /// The uniform buffer with a binding of group 0. All are arrays of `vec4<u32>`: that needs no
    /// types of their own for the many cases where std140 and naga differ, and costs nothing,
    /// since this is how the hardware sees them.
    fn buffer(&mut self, binding: u32) -> Result<Handle<GlobalVariable>, String> {
        if let Some(&buffer) = self.buffers.get(&binding) {
            return Ok(buffer);
        }
        let (name, size) = match binding.checked_sub(1) {
            None => ("uniforms", self.program.default_block_size),
            Some(block) => {
                let block = self
                    .program
                    .blocks
                    .get(block as usize)
                    .ok_or("an unknown block")?;
                (block.name.as_str(), block.size)
            }
        };
        let base = self.ty(Type::Vector(Scalar::Uint, 4))?;
        let length = NonZeroU32::new(size / 16).ok_or("an empty uniform buffer")?;
        let size = ArraySize::Constant(length);
        let ty = self.add_type(
            None,
            TypeInner::Array {
                base,
                size,
                stride: 16,
            },
        );
        let buffer = self.add_variable(name, AddressSpace::Uniform, Some((0, binding)), ty, None);
        self.buffers.insert(binding, buffer);
        Ok(buffer)
    }

    fn sampler_type(&self, slot: u32) -> Result<SamplerType, String> {
        let samplers = &self.program.interface.samplers;
        samplers
            .get(slot as usize)
            .copied()
            .ok_or("an unknown sampler".into())
    }

    fn texture(&mut self, slot: u32) -> Result<Texture, String> {
        if let Some(&texture) = self.textures.get(&slot) {
            return Ok(texture);
        }
        let ty = self.sampler_type(slot)?;
        let class = if ty.shadow {
            ImageClass::Depth { multi: false }
        } else {
            let kind = match ty.scalar {
                Scalar::Int => ScalarKind::Sint,
                Scalar::Uint => ScalarKind::Uint,
                _ => ScalarKind::Float,
            };
            ImageClass::Sampled { kind, multi: false }
        };
        let dim = match ty.dimension {
            Dimension::D2 | Dimension::D2Array => ImageDimension::D2,
            Dimension::D3 => ImageDimension::D3,
            Dimension::Cube => ImageDimension::Cube,
        };
        let arrayed = ty.dimension == Dimension::D2Array;
        let image = self.add_type(
            None,
            TypeInner::Image {
                dim,
                arrayed,
                class,
            },
        );
        let sampler = self.add_type(
            None,
            TypeInner::Sampler {
                comparison: ty.shadow,
            },
        );
        let mut add =
            |ty, binding| self.add_variable("", AddressSpace::Handle, Some((1, binding)), ty, None);
        let texture = Texture {
            image: add(image, 2 * slot),
            sampler: add(sampler, 2 * slot + 1),
        };
        self.textures.insert(slot, texture);
        Ok(texture)
    }

    /// Builds an expression that is constant. None if it is not.
    fn constant(
        &mut self,
        id: ExprId,
        locals: &[Option<ExprId>],
    ) -> Result<Option<Handle<Expression>>, String> {
        let Some(literals) = self.evaluate(id, locals) else {
            return Ok(None);
        };
        let ty = self.ast.expr(id).ty;
        self.compose_constant(ty, &mut literals.iter().copied())
            .map(Some)
    }

    /// The scalars in a constant expression. None if it is not constant or not finite.
    fn evaluate(&self, id: ExprId, locals: &[Option<ExprId>]) -> Option<Vec<Literal>> {
        let mut literals = Vec::new();
        self.evaluate_into(id, locals, DEEPEST_CONSTANT, &mut literals)?;
        Some(literals)
    }

    /// `locals` has the values of locals that never change.
    fn evaluate_into(
        &self,
        id: ExprId,
        locals: &[Option<ExprId>],
        depth: u32,
        literals: &mut Vec<Literal>,
    ) -> Option<()> {
        let depth = depth.checked_sub(1)?;
        self.evaluations.set(self.evaluations.get().checked_sub(1)?);
        let expr = self.ast.expr(id);
        match &expr.kind {
            ExprKind::Literal(literal) => {
                naga_literal(*literal)?;
                literals.push(*literal);
            }
            ExprKind::Global(global) => {
                let global = self.ast.global(*global);
                let init = global.init.filter(|_| global.storage == Storage::Const)?;
                self.evaluate_into(init, &[], depth, literals)?;
            }
            ExprKind::Local(local) => {
                let init = (*locals.get(*local as usize)?)?;
                self.evaluate_into(init, locals, depth, literals)?;
            }
            ExprKind::Construct(arguments) => {
                let first = literals.len();
                for &argument in arguments {
                    self.evaluate_into(argument, locals, depth, literals)?;
                }
                let Some(scalar) = expr.ty.scalar() else {
                    return Some(());
                };
                for literal in &mut literals[first..] {
                    *literal = literal.convert(scalar);
                }
                let size = usize::from(expr.ty.components());
                let single = literals.len() - first == 1;
                match expr.ty {
                    Type::Matrix { columns, rows } if single => {
                        let value = literals.pop()?;
                        for index in 0..usize::from(columns * rows) {
                            let diagonal = index % (usize::from(rows) + 1) == 0;
                            literals.push(if diagonal { value } else { Literal::Float(0.0) });
                        }
                    }
                    // Taking a matrix apart is left to run time.
                    Type::Matrix { .. } if literals.len() - first != size => return None,
                    _ if single => literals.resize(first + size, literals[first]),
                    _ => literals.truncate(first + size),
                }
            }
            _ => return None,
        }
        Some(())
    }

    fn compose_constant(
        &mut self,
        ty: Type,
        literals: &mut impl Iterator<Item = Literal>,
    ) -> Result<Handle<Expression>, String> {
        let handle = self.ty(ty)?;
        let ast = self.ast;
        let mut parts = Vec::new();
        match ty {
            Type::Vector(scalar, size) => {
                for _ in 0..size {
                    parts.push(self.compose_constant(Type::Scalar(scalar), literals)?);
                }
            }
            Type::Matrix { columns, rows } => {
                for _ in 0..columns {
                    parts.push(self.compose_constant(Type::Vector(Scalar::Float, rows), literals)?);
                }
            }
            Type::Array(index) => {
                let (element, length) = ast.types.array(index);
                for _ in 0..length {
                    parts.push(self.compose_constant(element, literals)?);
                }
            }
            Type::Struct(index) => {
                for field in &ast.types.structure(index).fields {
                    parts.push(self.compose_constant(field.ty, literals)?);
                }
            }
            _ => {
                let literal = literals
                    .next()
                    .and_then(naga_literal)
                    .ok_or("a constant is short")?;
                return Ok(self.add_constant_expression(Expression::Literal(literal)));
            }
        }
        Ok(self.add_constant_expression(Expression::Compose {
            ty: handle,
            components: parts,
        }))
    }

    fn add_constant_expression(&mut self, expression: Expression) -> Handle<Expression> {
        self.expressions += 1;
        self.module
            .global_expressions
            .append(expression, Span::UNDEFINED)
    }

    /// A variable that holds an array of constants and never changes.
    fn table(
        &mut self,
        id: ExprId,
        locals: &[Option<ExprId>],
    ) -> Result<Option<Handle<GlobalVariable>>, String> {
        if let Some(&table) = self.tables.get(&id) {
            return Ok(Some(table));
        }
        let Some(init) = self.constant(id, locals)? else {
            return Ok(None);
        };
        let ty = self.ty(self.ast.expr(id).ty)?;
        let table = self.add_variable("", AddressSpace::Private, None, ty, Some(init));
        self.tables.insert(id, table);
        Ok(Some(table))
    }

    /// Refuses modules without bounds. `new` counts what is not part of the module yet.
    fn check_size(&self, new: usize) -> Result<(), String> {
        if self.expressions + new > MOST_EXPRESSIONS {
            return Err("the shader is too large".into());
        }
        Ok(())
    }

    /// Finds or builds the copy of a function for these samplers.
    fn function(
        &mut self,
        id: FunctionId,
        samplers: Vec<u32>,
    ) -> Result<Handle<naga::Function>, String> {
        let key = (id, samplers);
        if let Some(&function) = self.functions.get(&key) {
            return Ok(function);
        }
        let nesting = self.nesting + u32::from(self.ast.function(id).depth);
        if self.sampler_calls == DEEPEST_SAMPLER_CALL
            || nesting > DEEPEST_NESTING
            || self.functions.len() == MOST_FUNCTIONS
        {
            return Err("the shader passes samplers around too much".into());
        }
        let outer = std::mem::replace(&mut self.nesting, nesting);
        self.sampler_calls += 1;
        let function = Body::function(self, id, &key.1)?;
        self.sampler_calls -= 1;
        self.nesting = outer;
        self.expressions += function.expressions.len();
        let function = self.module.functions.append(function, Span::UNDEFINED);
        self.functions.insert(key, function);
        Ok(function)
    }

    /// Builds all functions without samplers, callees first, so that a chain of calls does not
    /// nest here. The others follow when they are called, as it takes the call to know them.
    fn functions(&mut self) -> Result<Handle<naga::Function>, String> {
        let ast = self.ast;
        for &id in &ast.reachable {
            let function = ast.function(id);
            let parameters = &function.locals[..function.parameters.len()];
            if parameters
                .iter()
                .all(|local| ast.types.sampler_count(local.ty) == 0)
            {
                self.function(id, Vec::new())?;
            }
        }
        self.function(ast.main, Vec::new())
    }
}
