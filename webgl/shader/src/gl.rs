//! The few numbers of OpenGL that describe a type.

use crate::types::{Dimension, SamplerType, Scalar, Type};

/// The number by which WebGL knows a type, such as `gl.FLOAT_VEC3`. Zero for structs and arrays.
pub fn type_number(ty: Type) -> u32 {
    match ty {
        Type::Scalar(scalar) => match scalar {
            Scalar::Float => 0x1406,
            Scalar::Int => 0x1404,
            Scalar::Uint => 0x1405,
            Scalar::Bool => 0x8B56,
        },
        Type::Vector(scalar, size) => {
            let first = match scalar {
                Scalar::Float => 0x8B50,
                Scalar::Int => 0x8B53,
                Scalar::Uint => 0x8DC6,
                Scalar::Bool => 0x8B57,
            };
            first + u32::from(size) - 2
        }
        Type::Matrix { columns, rows } => match (columns, rows) {
            (2, 2) => 0x8B5A,
            (3, 3) => 0x8B5B,
            (4, 4) => 0x8B5C,
            (2, 3) => 0x8B65,
            (2, 4) => 0x8B66,
            (3, 2) => 0x8B67,
            (3, 4) => 0x8B68,
            (4, 2) => 0x8B69,
            _ => 0x8B6A,
        },
        Type::Sampler(sampler) => sampler_number(sampler),
        Type::Void | Type::Struct(_) | Type::Array(_) => 0,
    }
}

fn sampler_number(sampler: SamplerType) -> u32 {
    use Dimension::*;
    match (sampler.shadow, sampler.scalar, sampler.dimension) {
        (true, _, D2 | D3) => 0x8B62,
        (true, _, Cube) => 0x8DC5,
        (true, _, D2Array) => 0x8DC4,
        (_, Scalar::Int, D2) => 0x8DCA,
        (_, Scalar::Int, D3) => 0x8DCB,
        (_, Scalar::Int, Cube) => 0x8DCC,
        (_, Scalar::Int, D2Array) => 0x8DCF,
        (_, Scalar::Uint, D2) => 0x8DD2,
        (_, Scalar::Uint, D3) => 0x8DD3,
        (_, Scalar::Uint, Cube) => 0x8DD4,
        (_, Scalar::Uint, D2Array) => 0x8DD7,
        (_, _, D2) => 0x8B5E,
        (_, _, D3) => 0x8B5F,
        (_, _, Cube) => 0x8B60,
        (_, _, D2Array) => 0x8DC1,
    }
}
