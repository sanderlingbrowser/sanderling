//! Samplers and the functions that read textures.

use naga::{
    BinaryOperator, Expression, Handle, ImageQuery, MathFunction, SampleLevel, Statement,
    SwitchCase, SwitchValue, SwizzleComponent,
};

use super::body::Body;
use crate::Stage;
use crate::ast::*;
use crate::builtins::{Level, Lookup};
use crate::link::Place;
use crate::types::{Dimension, SamplerType, Scalar, Type};

type Value = Handle<Expression>;
/// The value of something, if it has one.
type Outcome = Result<Option<Value>, String>;

/// The sampler, or the first of an array or struct of samplers, that an expression refers to.
/// naga has no values that are samplers, so each use has to name its texture.
#[derive(Clone)]
pub(super) struct SamplerRef {
    /// All that it may be.
    slots: Vec<u32>,
    /// Which of them it is, if there are several.
    selector: Option<Value>,
}

/// The most samplers that one index may choose from, as each takes a copy of the code.
const MOST_SLOTS: usize = 1024;

/// What a lookup does, apart from which texture it reads.
#[derive(Clone, Copy)]
struct Sample {
    coordinate: Value,
    layer: Option<Value>,
    reference: Option<Value>,
    level: SampleLevel,
    offset: Option<Value>,
}

impl Body<'_, '_> {
    pub(super) fn sampler(&mut self, id: ExprId) -> Result<SamplerRef, String> {
        let ast = self.builder.ast;
        let (base, step, length, index) = match ast.expr(id).kind {
            ExprKind::Global(global) => {
                let Some(&Place::Uniform { first_sampler, .. }) = self.builder.places.get(&global)
                else {
                    return Err("a sampler that is no uniform".into());
                };
                return Ok(SamplerRef {
                    slots: vec![first_sampler],
                    selector: None,
                });
            }
            ExprKind::Local(local) => {
                let first = *self
                    .samplers
                    .get(local as usize)
                    .ok_or("a sampler in a variable")?;
                return Ok(SamplerRef {
                    slots: vec![first],
                    selector: None,
                });
            }
            ExprKind::Member { base, field } => {
                let Type::Struct(index) = ast.expr(base).ty else {
                    return Err("a field of no struct".into());
                };
                let fields = &ast.types.structure(index).fields;
                let first = fields
                    .get(field as usize)
                    .ok_or("an unknown field")?
                    .first_sampler;
                let mut sampler = self.sampler(base)?;
                sampler.slots.iter_mut().for_each(|slot| *slot += first);
                return Ok(sampler);
            }
            ExprKind::Index { base, index } => {
                let Type::Array(array) = ast.expr(base).ty else {
                    return Err("an index into no array".into());
                };
                let (element, length) = ast.types.array(array);
                (base, ast.types.sampler_count(element), length, index)
            }
            _ => return Err("a sampler that is computed".into()),
        };
        let mut sampler = self.sampler(base)?;
        if let ExprKind::Literal(literal) = ast.expr(index).kind {
            let first = literal.index().ok_or("a negative index")? * step;
            sampler.slots.iter_mut().for_each(|slot| *slot += first);
            return Ok(sampler);
        }
        if sampler.slots.len() * length as usize > MOST_SLOTS {
            return Err("an array of samplers is too large".into());
        }
        let mut index = self.index(index)?;
        if let Some(selector) = sampler.selector {
            let last = self.uint(length - 1);
            index = self.math(MathFunction::Min, &[index, last]);
            let before = self.multiply_index(selector, length);
            index = self.binary(BinaryOperator::Add, before, index);
        }
        let slots = sampler.slots.iter();
        let slots = slots.flat_map(|slot| (0..length).map(move |index| slot + index * step));
        Ok(SamplerRef {
            slots: slots.collect(),
            selector: Some(index),
        })
    }

    /// Does something with the sampler that `sampler` turns out to be at run time.
    pub(super) fn with_sampler(
        &mut self,
        sampler: &SamplerRef,
        ty: Type,
        each: &mut dyn FnMut(&mut Self, u32) -> Outcome,
    ) -> Outcome {
        let (selector, last) = match (&sampler.slots[..], sampler.selector) {
            ([slot], _) => return each(self, *slot),
            ([.., last], Some(selector)) => (selector, *last),
            _ => return Err("a sampler that is no sampler".into()),
        };
        let pointer = if ty == Type::Void {
            None
        } else {
            Some(self.variable(ty)?)
        };
        let mut cases = Vec::with_capacity(sampler.slots.len());
        for (index, &slot) in (0..).zip(&sampler.slots) {
            let (body, ()) = self.collect(|body| {
                if let (Some(value), Some(pointer)) = (each(body, slot)?, pointer) {
                    body.push(Statement::Store { pointer, value });
                }
                Ok(())
            })?;
            let value = if slot == last {
                SwitchValue::Default
            } else {
                SwitchValue::U32(index)
            };
            cases.push(SwitchCase {
                value,
                body,
                fall_through: false,
            });
        }
        self.push(Statement::Switch { selector, cases });
        Ok(pointer.map(|pointer| self.load(pointer)))
    }

    fn image(&mut self, slot: u32) -> Result<(Value, Value), String> {
        let texture = self.builder.texture(slot)?;
        Ok((
            self.global_variable(texture.image),
            self.global_variable(texture.sampler),
        ))
    }

    pub(super) fn texture_size(&mut self, arguments: &[ExprId]) -> Result<Value, String> {
        let ast = self.builder.ast;
        let &[sampler, level] = arguments else {
            return Err("a size without a level".into());
        };
        let Type::Sampler(ty) = ast.expr(sampler).ty else {
            return Err("no sampler".into());
        };
        let sampler = self.sampler(sampler)?;
        let level = self.value(level)?;
        let size_type = Type::Vector(
            Scalar::Uint,
            if ty.dimension == Dimension::D3 { 3 } else { 2 },
        );
        let arrayed = ty.dimension == Dimension::D2Array;
        let result = Type::Vector(Scalar::Int, size_type.components() + u8::from(arrayed));
        let size = self.with_sampler(&sampler, result, &mut |body, slot| {
            let (image, _) = body.image(slot)?;
            let query = ImageQuery::Size { level: Some(level) };
            let mut size = body.add(Expression::ImageQuery { image, query });
            if arrayed {
                let query = ImageQuery::NumLayers;
                let layers = body.add(Expression::ImageQuery { image, query });
                size = body.compose(Type::Vector(Scalar::Uint, 3), vec![size, layers])?;
            }
            Ok(Some(body.convert(size, size_type, Scalar::Int)))
        })?;
        size.ok_or("a texture without a size".into())
    }

    /// Reads a texture in any of the many ways there are.
    pub(super) fn lookup(
        &mut self,
        lookup: Lookup,
        arguments: &[ExprId],
        result: Type,
    ) -> Result<Value, String> {
        let ast = self.builder.ast;
        let &[sampler, coordinate, ref others @ ..] = arguments else {
            return Err("a texture lookup without coordinates".into());
        };
        let Type::Sampler(ty) = ast.expr(sampler).ty else {
            return Err("no sampler".into());
        };
        let sampler = self.sampler(sampler)?;
        let size = ast.expr(coordinate).ty.components();
        let coordinate = self.value(coordinate)?;
        let mut others = others.iter();
        let mut next = |body: &mut Self| match others.next() {
            Some(&other) => body.value(other).map(Some),
            None => Ok(None),
        };
        const MISSING: &str = "a texture lookup lacks an argument";
        if lookup.level == Level::Fetch {
            let level = next(self)?.ok_or(MISSING)?;
            let offset = if lookup.offset { next(self)? } else { None };
            return self.fetch(&sampler, ty, coordinate, level, offset, result);
        }
        let fragment = ast.stage == Stage::Fragment;
        let mut level = if fragment {
            SampleLevel::Auto
        } else {
            SampleLevel::Zero
        };
        let mut offset = None;
        match lookup.level {
            Level::Explicit => level = SampleLevel::Exact(next(self)?.ok_or(MISSING)?),
            Level::Gradient => {
                let x = next(self)?.ok_or(MISSING)?;
                let y = next(self)?.ok_or(MISSING)?;
                level = SampleLevel::Gradient { x, y };
            }
            _ => {}
        }
        if lookup.offset {
            offset = Some(next(self)?.ok_or(MISSING)?);
        }
        if lookup.level == Level::Automatic
            && let Some(bias) = next(self)?
            && fragment
        {
            level = SampleLevel::Bias(bias);
        }
        // naga compares depths only at the level that the hardware picks or at the first.
        if ty.shadow && level != SampleLevel::Auto {
            level = match level {
                SampleLevel::Bias(_) => SampleLevel::Auto,
                _ => SampleLevel::Zero,
            };
        }
        let mut sample = self.split_coordinate(ty, coordinate, size, lookup.projected)?;
        sample.level = level;
        sample.offset = offset;
        let value = self.with_sampler(&sampler, result, &mut |body, slot| {
            let (image, sampler) = body.image(slot)?;
            match ty.scalar {
                Scalar::Float => Ok(Some(body.sample(image, sampler, sample, None))),
                _ => body
                    .sample_integers(image, sampler, sample, ty, result)
                    .map(Some),
            }
        })?;
        value.ok_or("a texture without a value".into())
    }

    /// Takes apart the vector that GLSL packs position, layer and reference into.
    fn split_coordinate(
        &mut self,
        ty: SamplerType,
        vector: Value,
        size: u8,
        projected: bool,
    ) -> Result<Sample, String> {
        let dimensions = ty.coordinates();
        let arrayed = ty.dimension == Dimension::D2Array;
        if size < dimensions + u8::from(arrayed) + u8::from(ty.shadow) + u8::from(projected) {
            return Err("a texture coordinate is too short".into());
        }
        let mut coordinate = if size > dimensions {
            self.first(vector, dimensions)
        } else {
            vector
        };
        let mut next = dimensions;
        let mut layer = None;
        if arrayed {
            let rounded = self.part(vector, next.into());
            let rounded = self.math(MathFunction::Round, &[rounded]);
            // Metal takes unsigned layers, and one below zero would become the last.
            let zero = self.float(0.0);
            let rounded = self.math(MathFunction::Max, &[rounded, zero]);
            layer = Some(self.convert(rounded, Type::FLOAT, Scalar::Int));
            next += 1;
        }
        let mut reference = ty.shadow.then(|| self.part(vector, next.into()));
        if projected {
            let divisor = self.part(vector, u32::from(size) - 1);
            reference =
                reference.map(|reference| self.binary(BinaryOperator::Divide, reference, divisor));
            let divisor = self.splat(divisor, Type::Vector(Scalar::Float, dimensions));
            coordinate = self.binary(BinaryOperator::Divide, coordinate, divisor);
        }
        if ty.shadow
            && let Some(value) = reference
        {
            // OpenGL limits it to what a texture can hold, and only Vulkan leaves that open.
            let (zero, one) = (self.float(0.0), self.float(1.0));
            reference = Some(self.math(MathFunction::Clamp, &[value, zero, one]));
        }
        Ok(Sample {
            coordinate,
            layer,
            reference,
            level: SampleLevel::Zero,
            offset: None,
        })
    }

    fn sample(
        &mut self,
        image: Value,
        sampler: Value,
        sample: Sample,
        gather: Option<SwizzleComponent>,
    ) -> Value {
        self.add(Expression::ImageSample {
            image,
            sampler,
            gather,
            coordinate: sample.coordinate,
            array_index: sample.layer,
            offset: sample.offset,
            level: sample.level,
            depth_ref: sample.reference,
            clamp_to_edge: false,
        })
    }

    /// Reads a texture of integers, which naga cannot sample. It can gather four neighbours
    /// though, and that respects how the sampler treats positions outside of the texture. So this
    /// gathers around the corner that the wanted texel shares with the following ones. That works
    /// for the first level of all but 3D textures, and for those we stay within the texture.
    fn sample_integers(
        &mut self,
        image: Value,
        sampler: Value,
        sample: Sample,
        ty: SamplerType,
        result: Type,
    ) -> Result<Value, String> {
        let dimensions = ty.coordinates();
        let float = Type::Vector(Scalar::Float, dimensions);
        let cube = ty.dimension == Dimension::Cube;
        let level = match sample.level {
            SampleLevel::Exact(level) if !cube => {
                let rounded = self.math(MathFunction::Round, &[level]);
                Some(self.convert(rounded, Type::FLOAT, Scalar::Int))
            }
            _ => None,
        };
        let first_level = level.is_none_or(|level| {
            matches!(
                self.function.expressions[level],
                Expression::Literal(naga::Literal::I32(0))
            )
        });
        let gathers = first_level && ty.dimension != Dimension::D3;
        let mut sample = Sample {
            level: SampleLevel::Zero,
            ..sample
        };
        if !cube {
            let level = level.unwrap_or_else(|| self.literal(Literal::Int(0)));
            let query = ImageQuery::Size { level: Some(level) };
            let size = self.add(Expression::ImageQuery { image, query });
            let size = self.convert(size, Type::Vector(Scalar::Uint, dimensions), Scalar::Float);
            let texel = self.binary(BinaryOperator::Multiply, sample.coordinate, size);
            let texel = self.math(MathFunction::Floor, &[texel]);
            let one = self.float(1.0);
            let one = self.splat(one, float);
            if !gathers {
                let zero = self.zero(float)?;
                let last = self.binary(BinaryOperator::Subtract, size, one);
                let texel = self.math(MathFunction::Clamp, &[texel, zero, last]);
                let texel = self.convert(texel, float, Scalar::Int);
                return Ok(self.load_texel(image, texel, sample.layer, level, sample.offset));
            }
            let corner = self.binary(BinaryOperator::Add, texel, one);
            sample.coordinate = self.binary(BinaryOperator::Divide, corner, size);
        }
        use SwizzleComponent::{W, X, Y, Z};
        let parts = [X, Y, Z, W].map(|component| {
            let texels = self.sample(image, sampler, sample, Some(component));
            self.part(texels, 3)
        });
        self.compose(result, parts.into())
    }

    fn load_texel(
        &mut self,
        image: Value,
        mut coordinate: Value,
        array_index: Option<Value>,
        level: Value,
        offset: Option<Value>,
    ) -> Value {
        if let Some(offset) = offset {
            coordinate = self.binary(BinaryOperator::Add, coordinate, offset);
        }
        self.add(Expression::ImageLoad {
            image,
            coordinate,
            array_index,
            sample: None,
            level: Some(level),
        })
    }

    fn fetch(
        &mut self,
        sampler: &SamplerRef,
        ty: SamplerType,
        coordinate: Value,
        level: Value,
        offset: Option<Value>,
        result: Type,
    ) -> Result<Value, String> {
        if ty.shadow || ty.dimension == Dimension::Cube {
            return Err("this kind of texture cannot be fetched from".into());
        }
        let arrayed = ty.dimension == Dimension::D2Array;
        let layer = arrayed.then(|| self.part(coordinate, 2));
        let coordinate = if arrayed {
            self.first(coordinate, 2)
        } else {
            coordinate
        };
        let value = self.with_sampler(sampler, result, &mut |body, slot| {
            let (image, _) = body.image(slot)?;
            Ok(Some(
                body.load_texel(image, coordinate, layer, level, offset),
            ))
        })?;
        value.ok_or("a texture without a value".into())
    }
}
