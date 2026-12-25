//! Variables and parts of them: how to read and write them wherever they are.

use naga::{Expression, Handle, Statement};

use super::Global;
use super::body::{Body, Local};
use crate::ast::*;
use crate::types::{Scalar, Type};

type Value = Handle<Expression>;

/// Something that an expression refers to.
#[derive(Clone, Copy)]
pub(super) enum Place {
    /// Behind a pointer.
    Memory(Value),
    /// Some components of the vector behind a pointer.
    Components(Value, Swizzle),
    Uniform(Uniform),
    /// Not in memory, so it cannot be written.
    Value(Value),
}

/// A part of a uniform buffer.
#[derive(Clone, Copy)]
pub(super) struct Uniform {
    buffer: Value,
    /// In bytes.
    offset: u32,
    /// What run time adds to it, in units of 16 bytes.
    dynamic: Option<Value>,
    row_major: bool,
    /// Whether this is a column of a row-major matrix, so that its components are 16 bytes apart.
    scattered: bool,
}

impl Uniform {
    fn at(self, offset: u32) -> Uniform {
        Uniform {
            offset: self.offset + offset,
            ..self
        }
    }

    fn component(self, index: u32) -> Uniform {
        Uniform {
            offset: self.offset + index * if self.scattered { 16 } else { 4 },
            scattered: false,
            ..self
        }
    }
}

impl Body<'_, '_> {
    /// Finds what an expression refers to. Indices in it are evaluated here, once.
    pub(super) fn place(&mut self, id: ExprId) -> Result<Place, String> {
        let ast = self.builder.ast;
        match ast.expr(id).kind {
            ExprKind::Local(local) => match self.locals.get(local as usize) {
                Some(&Local::Value(value)) => Ok(Place::Value(value)),
                Some(&Local::Pointer(pointer)) => Ok(Place::Memory(pointer)),
                // Its declaration is in the part of a `switch` that a jump cuts off.
                Some(Local::None) if ast.types.has_data(ast.expr(id).ty) => {
                    let pointer = self.variable(ast.expr(id).ty)?;
                    self.locals[local as usize] = Local::Pointer(pointer);
                    Ok(Place::Memory(pointer))
                }
                _ => Err("a sampler is no value".into()),
            },
            ExprKind::Global(global) => Ok(match self.builder.global(global)? {
                Global::Variable(variable) => Place::Memory(self.global_variable(variable)),
                Global::Constant(constant) => {
                    Place::Value(self.add(Expression::Constant(constant)))
                }
                Global::Uniform { binding, offset } => self.uniform(binding, offset)?,
            }),
            ExprKind::Member { base, field } => {
                if let Some(block) = self.block_element(base)? {
                    return self.member(block, ast.expr(base).ty, field);
                }
                let place = self.place(base)?;
                self.member(place, ast.expr(base).ty, field)
            }
            ExprKind::Index { base, index } => {
                let place = self.place(base)?;
                let ty = ast.expr(base).ty;
                match ast.expr(index).kind {
                    ExprKind::Literal(literal) => {
                        self.element(place, ty, literal.index().ok_or("a negative index")?)
                    }
                    _ => {
                        let index = self.index(index)?;
                        self.dynamic_element(place, ty, index)
                    }
                }
            }
            ExprKind::Swizzle { base, swizzle } => {
                let place = self.place(base)?;
                let ty = ast.expr(base).ty;
                Ok(match place {
                    Place::Memory(pointer) if swizzle.size == 1 => {
                        Place::Memory(self.part(pointer, swizzle.components[0].into()))
                    }
                    Place::Memory(pointer) => Place::Components(pointer, swizzle),
                    Place::Uniform(uniform) if swizzle.size == 1 => {
                        Place::Uniform(uniform.component(swizzle.components[0].into()))
                    }
                    _ => {
                        let vector = self.load_place(place, ty)?;
                        Place::Value(self.swizzle(vector, swizzle))
                    }
                })
            }
            _ => self.value(id).map(Place::Value),
        }
    }

    fn uniform(&mut self, binding: u32, offset: u32) -> Result<Place, String> {
        let buffer = self.builder.buffer(binding)?;
        Ok(Place::Uniform(Uniform {
            buffer: self.global_variable(buffer),
            offset,
            dynamic: None,
            row_major: false,
            scattered: false,
        }))
    }

    /// If `id` selects one of an array of uniform blocks: that block, which has its own buffer.
    fn block_element(&mut self, id: ExprId) -> Result<Option<Place>, String> {
        let ast = self.builder.ast;
        let ExprKind::Index { base, index } = ast.expr(id).kind else {
            return Ok(None);
        };
        let ExprKind::Global(global) = ast.expr(base).kind else {
            return Ok(None);
        };
        if ast.global(global).storage != Storage::Block {
            return Ok(None);
        }
        let Global::Uniform { binding, .. } = self.builder.global(global)? else {
            return Ok(None);
        };
        match ast.expr(index).kind {
            ExprKind::Literal(literal) => {
                let index = literal.index().ok_or("a negative index")?;
                self.uniform(binding + index, 0).map(Some)
            }
            _ => Err("the index of a uniform block must be constant".into()),
        }
    }

    fn member(&mut self, place: Place, ty: Type, field: u32) -> Result<Place, String> {
        let types = &self.builder.ast.types;
        let Type::Struct(index) = ty else {
            return Err("a field of no struct".into());
        };
        let field = types
            .structure(index)
            .fields
            .get(field as usize)
            .ok_or("an unknown field")?;
        let member = field.member.ok_or("a sampler is no value")?;
        Ok(match place {
            Place::Memory(pointer) => Place::Memory(self.part(pointer, member)),
            Place::Value(value) => Place::Value(self.part(value, member)),
            Place::Uniform(uniform) => Place::Uniform(Uniform {
                row_major: uniform.row_major || field.row_major,
                ..uniform.at(types.field_offset(field, uniform.row_major))
            }),
            Place::Components(..) => return Err("a field of a vector".into()),
        })
    }

    /// Selects a column or an element. Components of vectors are swizzles instead.
    fn element(&mut self, place: Place, ty: Type, index: u32) -> Result<Place, String> {
        Ok(match place {
            Place::Memory(pointer) => Place::Memory(self.part(pointer, index)),
            Place::Value(value) => Place::Value(self.part(value, index)),
            Place::Uniform(uniform) => {
                let layout = self.builder.ast.types.layout(ty, uniform.row_major);
                Place::Uniform(if !ty.is_matrix() {
                    uniform.at(index * layout.array_stride)
                } else if uniform.row_major {
                    Uniform {
                        scattered: true,
                        ..uniform.at(index * 4)
                    }
                } else {
                    uniform.at(index * layout.matrix_stride)
                })
            }
            Place::Components(..) => return Err("an index into a swizzle".into()),
        })
    }

    fn dynamic_element(&mut self, place: Place, ty: Type, index: Value) -> Result<Place, String> {
        let pointer = match place {
            Place::Memory(pointer) => pointer,
            Place::Components(pointer, swizzle) => {
                let map = swizzle
                    .components()
                    .iter()
                    .map(|&component| component.into());
                let map = map.map(|component| self.uint(component)).collect();
                let map = self.compose(Type::Vector(Scalar::Uint, swizzle.size), map)?;
                let index = self.add(Expression::Access { base: map, index });
                return Ok(Place::Memory(self.add(Expression::Access {
                    base: pointer,
                    index,
                })));
            }
            Place::Uniform(uniform)
                if !ty.is_vector() && !(ty.is_matrix() && uniform.row_major) =>
            {
                let layout = self.builder.ast.types.layout(ty, uniform.row_major);
                let stride = if ty.is_matrix() {
                    layout.matrix_stride
                } else {
                    layout.array_stride
                };
                let index = self.multiply_index(index, stride / 16);
                let dynamic = match uniform.dynamic {
                    Some(dynamic) => self.binary(naga::BinaryOperator::Add, dynamic, index),
                    None => index,
                };
                return Ok(Place::Uniform(Uniform {
                    dynamic: Some(dynamic),
                    ..uniform
                }));
            }
            Place::Value(_) | Place::Uniform(_) => {
                let value = self.load_place(place, ty)?;
                if ty.is_vector() {
                    return Ok(Place::Value(
                        self.add(Expression::Access { base: value, index }),
                    ));
                }
                self.spill(value, ty)?
            }
        };
        Ok(Place::Memory(self.add(Expression::Access {
            base: pointer,
            index,
        })))
    }

    pub(super) fn multiply_index(&mut self, index: Value, factor: u32) -> Value {
        if factor == 1 {
            return index;
        }
        let factor = self.uint(factor);
        self.binary(naga::BinaryOperator::Multiply, index, factor)
    }

    /// Evaluates an index as `uint`.
    pub(super) fn index(&mut self, id: ExprId) -> Result<Value, String> {
        let ast = self.builder.ast;
        let value = self.value(id)?;
        Ok(match ast.expr(id).ty {
            Type::UINT => value,
            _ => self.convert(value, Type::INT, Scalar::Uint),
        })
    }

    pub(super) fn load_place(&mut self, place: Place, ty: Type) -> Result<Value, String> {
        match place {
            Place::Memory(pointer) => Ok(self.load(pointer)),
            Place::Components(pointer, swizzle) => {
                let vector = self.load(pointer);
                Ok(self.swizzle(vector, swizzle))
            }
            Place::Uniform(uniform) => self.load_uniform(uniform, ty),
            Place::Value(value) => Ok(value),
        }
    }

    pub(super) fn store(&mut self, place: Place, value: Value) -> Result<(), String> {
        match place {
            Place::Memory(pointer) => self.push(Statement::Store { pointer, value }),
            Place::Components(pointer, swizzle) => {
                for (index, &component) in (0..).zip(swizzle.components()) {
                    let pointer = self.part(pointer, component.into());
                    let value = self.part(value, index);
                    self.push(Statement::Store { pointer, value });
                }
            }
            Place::Uniform(_) | Place::Value(_) => {
                return Err("something that is not in memory is written to".into());
            }
        }
        Ok(())
    }

    fn load_uniform(&mut self, uniform: Uniform, ty: Type) -> Result<Value, String> {
        let ast = self.builder.ast;
        match ty {
            Type::Scalar(scalar) => {
                let row = self.uniform_row(uniform);
                let pointer = self.part(row, uniform.offset / 4 % 4);
                let word = self.load(pointer);
                Ok(self.decode_words(word, Type::Scalar(scalar)))
            }
            Type::Vector(scalar, size) if uniform.scattered => {
                let mut parts = Vec::with_capacity(size.into());
                for index in 0..size.into() {
                    let part = uniform.component(index);
                    parts.push(self.load_uniform(part, Type::Scalar(scalar))?);
                }
                self.compose(ty, parts)
            }
            Type::Vector(_, size) => {
                let row = self.uniform_row(uniform);
                let mut words = self.load(row);
                if size < 4 {
                    // Only a vector of two can begin elsewhere than at the start.
                    let first = (uniform.offset / 4 % 4) as u8;
                    let components = [first, (first + 1) % 4, 2, 3];
                    words = self.swizzle(words, Swizzle { size, components });
                }
                Ok(self.decode_words(words, ty))
            }
            Type::Matrix { columns, rows } => {
                let (count, size) = if uniform.row_major {
                    (rows, columns)
                } else {
                    (columns, rows)
                };
                let mut parts = Vec::with_capacity(count.into());
                for index in 0..count.into() {
                    let part = uniform.at(16 * index);
                    parts.push(self.load_uniform(part, Type::Vector(Scalar::Float, size))?);
                }
                let matrix = self.compose(
                    Type::Matrix {
                        columns: count,
                        rows: size,
                    },
                    parts,
                )?;
                Ok(if uniform.row_major {
                    self.math(naga::MathFunction::Transpose, &[matrix])
                } else {
                    matrix
                })
            }
            Type::Array(index) => {
                let (element, length) = ast.types.array(index);
                let mut parts = Vec::with_capacity(length as usize);
                for index in 0..length {
                    let Place::Uniform(part) = self.element(Place::Uniform(uniform), ty, index)?
                    else {
                        continue;
                    };
                    parts.push(self.load_uniform(part, element)?);
                }
                self.compose(ty, parts)
            }
            Type::Struct(index) => {
                let mut parts = Vec::new();
                for (index, field) in (0..).zip(&ast.types.structure(index).fields) {
                    if field.member.is_some()
                        && let Place::Uniform(part) =
                            self.member(Place::Uniform(uniform), ty, index)?
                    {
                        parts.push(self.load_uniform(part, field.ty)?);
                    }
                }
                self.compose(ty, parts)
            }
            Type::Void | Type::Sampler(_) => Err("a sampler is no value".into()),
        }
    }

    /// A pointer to the `vec4<u32>` in which a part of a uniform buffer begins.
    fn uniform_row(&mut self, uniform: Uniform) -> Value {
        let row = uniform.offset / 16;
        match uniform.dynamic {
            None => self.part(uniform.buffer, row),
            Some(mut index) => {
                if row > 0 {
                    let row = self.uint(row);
                    index = self.binary(naga::BinaryOperator::Add, index, row);
                }
                self.add(Expression::Access {
                    base: uniform.buffer,
                    index,
                })
            }
        }
    }

    /// Makes a scalar or vector of any kind from its words in a uniform buffer.
    fn decode_words(&mut self, words: Value, ty: Type) -> Value {
        match ty.scalar() {
            Some(Scalar::Uint) => words,
            Some(Scalar::Bool) => {
                let zero = self.uint(0);
                let zero = self.splat(zero, ty);
                self.binary(naga::BinaryOperator::NotEqual, words, zero)
            }
            _ => self.bitcast(words, ty),
        }
    }
}
