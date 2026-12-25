//! The functions of the language.

use naga::{
    BinaryOperator, DerivativeAxis, DerivativeControl, Expression, Handle, MathFunction,
    RelationalFunction, UnaryOperator,
};

use super::body::Body;
use crate::ast::*;
use crate::builtins::Builtin;
use crate::types::{Scalar, Type};

type Value = Handle<Expression>;

const EXPONENT_BITS: u32 = 0x7F80_0000;

impl Body<'_, '_> {
    pub(super) fn math(&mut self, fun: MathFunction, arguments: &[Value]) -> Value {
        let argument = |index| arguments.get(index).copied();
        self.add(Expression::Math {
            fun,
            arg: arguments[0],
            arg1: argument(1),
            arg2: argument(2),
            arg3: argument(3),
        })
    }

    fn derivative(&mut self, axis: DerivativeAxis, expr: Value) -> Value {
        self.add(Expression::Derivative {
            axis,
            ctrl: DerivativeControl::None,
            expr,
        })
    }

    pub(super) fn builtin(
        &mut self,
        builtin: Builtin,
        arguments: &[ExprId],
        result: Type,
    ) -> Result<Value, String> {
        use naga::MathFunction as Math;
        match builtin {
            Builtin::Texture(lookup) => return self.lookup(lookup, arguments, result),
            Builtin::TextureSize => return self.texture_size(arguments),
            Builtin::Modf => return self.modf(arguments),
            _ => {}
        }
        let ast = self.builder.ast;
        // One scalar may stand for a vector of it in many of these functions.
        let widens = matches!(
            builtin,
            Builtin::Mod
                | Builtin::Min
                | Builtin::Max
                | Builtin::Clamp
                | Builtin::Mix
                | Builtin::Step
                | Builtin::SmoothStep
        );
        let mut values = Vec::with_capacity(arguments.len());
        let mut types = Vec::with_capacity(arguments.len());
        for &argument in arguments {
            let mut value = self.value(argument)?;
            let ty = ast.expr(argument).ty;
            if widens && !ty.is_vector() {
                value = self.splat(value, result);
            }
            values.push(value);
            types.push(ty);
        }
        let &[a, ..] = &values[..] else {
            return Err("a function without arguments".into());
        };
        let ty = types[0];
        let at = |index: usize| values.get(index).copied().ok_or("an argument is missing");
        let simple = match builtin {
            Builtin::Radians => Math::Radians,
            Builtin::Degrees => Math::Degrees,
            Builtin::Sin => Math::Sin,
            Builtin::Cos => Math::Cos,
            Builtin::Tan => Math::Tan,
            Builtin::Asin => Math::Asin,
            Builtin::Acos => Math::Acos,
            Builtin::Atan if values.len() == 2 => Math::Atan2,
            Builtin::Atan => Math::Atan,
            Builtin::Sinh => Math::Sinh,
            Builtin::Cosh => Math::Cosh,
            Builtin::Tanh => Math::Tanh,
            Builtin::Asinh => Math::Asinh,
            Builtin::Acosh => Math::Acosh,
            Builtin::Atanh => Math::Atanh,
            Builtin::Pow => Math::Pow,
            Builtin::Exp => Math::Exp,
            Builtin::Log => Math::Log,
            Builtin::Exp2 => Math::Exp2,
            Builtin::Log2 => Math::Log2,
            Builtin::Sqrt => Math::Sqrt,
            Builtin::InverseSqrt => Math::InverseSqrt,
            Builtin::Abs => Math::Abs,
            Builtin::Sign => Math::Sign,
            Builtin::Floor => Math::Floor,
            Builtin::Trunc => Math::Trunc,
            Builtin::Round => Math::Round,
            Builtin::Ceil => Math::Ceil,
            Builtin::Fract => Math::Fract,
            Builtin::Min => Math::Min,
            Builtin::Max => Math::Max,
            Builtin::Clamp => Math::Clamp,
            Builtin::Mix if types.last().and_then(|ty| ty.scalar()) == Some(Scalar::Bool) => {
                let (reject, accept, condition) = (a, at(1)?, at(2)?);
                return Ok(self.add(Expression::Select {
                    condition,
                    accept,
                    reject,
                }));
            }
            Builtin::Mix => Math::Mix,
            Builtin::Step => Math::Step,
            Builtin::SmoothStep => Math::SmoothStep,
            Builtin::PackSnorm2x16 => Math::Pack2x16snorm,
            Builtin::UnpackSnorm2x16 => Math::Unpack2x16snorm,
            Builtin::PackUnorm2x16 => Math::Pack2x16unorm,
            Builtin::UnpackUnorm2x16 => Math::Unpack2x16unorm,
            Builtin::PackHalf2x16 => Math::Pack2x16float,
            Builtin::UnpackHalf2x16 => Math::Unpack2x16float,
            Builtin::Length => Math::Length,
            Builtin::Distance => Math::Distance,
            Builtin::Dot if !ty.is_vector() => {
                return Ok(self.binary(BinaryOperator::Multiply, a, at(1)?));
            }
            Builtin::Dot => Math::Dot,
            Builtin::Cross => Math::Cross,
            Builtin::Normalize if !ty.is_vector() => Math::Sign,
            Builtin::Normalize => Math::Normalize,
            Builtin::FaceForward | Builtin::Reflect | Builtin::Refract if !ty.is_vector() => {
                return self.bend_scalar(builtin, a, at(1)?, at(2).ok());
            }
            Builtin::FaceForward => Math::FaceForward,
            Builtin::Reflect => Math::Reflect,
            Builtin::Refract => Math::Refract,
            Builtin::Transpose => Math::Transpose,
            Builtin::Determinant => Math::Determinant,
            Builtin::Inverse => return self.inverse(a, ty),
            Builtin::Mod => return Ok(self.modulo(a, at(1)?)),
            Builtin::IsNan | Builtin::IsInf => return Ok(self.classify(builtin, a, ty)),
            Builtin::FloatBitsToInt | Builtin::FloatBitsToUint | Builtin::IntBitsToFloat => {
                return Ok(self.bitcast(a, result));
            }
            Builtin::MatrixCompMult => return self.multiply_components(a, at(1)?, ty),
            Builtin::OuterProduct => return self.outer_product(a, at(1)?, result),
            Builtin::LessThan => return Ok(self.binary(BinaryOperator::Less, a, at(1)?)),
            Builtin::LessThanEqual => return Ok(self.binary(BinaryOperator::LessEqual, a, at(1)?)),
            Builtin::GreaterThan => return Ok(self.binary(BinaryOperator::Greater, a, at(1)?)),
            Builtin::GreaterThanEqual => {
                return Ok(self.binary(BinaryOperator::GreaterEqual, a, at(1)?));
            }
            Builtin::Equal => return Ok(self.binary(BinaryOperator::Equal, a, at(1)?)),
            Builtin::NotEqual => return Ok(self.binary(BinaryOperator::NotEqual, a, at(1)?)),
            Builtin::Any | Builtin::All => {
                let fun = match builtin {
                    Builtin::Any => RelationalFunction::Any,
                    _ => RelationalFunction::All,
                };
                return Ok(self.add(Expression::Relational { fun, argument: a }));
            }
            Builtin::Not => {
                return Ok(self.add(Expression::Unary {
                    op: UnaryOperator::LogicalNot,
                    expr: a,
                }));
            }
            Builtin::Dfdx => return Ok(self.derivative(DerivativeAxis::X, a)),
            Builtin::Dfdy => return Ok(self.derivative(DerivativeAxis::Y, a)),
            Builtin::Fwidth => return Ok(self.derivative(DerivativeAxis::Width, a)),
            Builtin::Texture(_) | Builtin::TextureSize | Builtin::Modf => {
                return Err("a texture function went astray".into());
            }
        };
        Ok(self.math(simple, &values))
    }

    /// `a - b * floor(a / b)`, where naga's own remainder takes the sign of `a`.
    fn modulo(&mut self, a: Value, b: Value) -> Value {
        let ratio = self.binary(BinaryOperator::Divide, a, b);
        let whole = self.math(MathFunction::Floor, &[ratio]);
        let product = self.binary(BinaryOperator::Multiply, b, whole);
        self.binary(BinaryOperator::Subtract, a, product)
    }

    fn modf(&mut self, arguments: &[ExprId]) -> Result<Value, String> {
        let &[value, whole] = arguments else {
            return Err("an argument is missing".into());
        };
        let value = self.value(value)?;
        let place = self.place(whole)?;
        let whole = self.math(MathFunction::Trunc, &[value]);
        self.store(place, whole)?;
        Ok(self.binary(BinaryOperator::Subtract, value, whole))
    }

    /// `isnan` and `isinf` by looking at the bits, since compilers like to assume that neither
    /// exists.
    fn classify(&mut self, builtin: Builtin, value: Value, ty: Type) -> Value {
        let words = ty.with_scalar(Scalar::Uint);
        let bits = self.bitcast(value, words);
        let mask = self.uint(!(1 << 31));
        let mask = self.splat(mask, words);
        let bits = self.binary(BinaryOperator::And, bits, mask);
        let infinity = self.uint(EXPONENT_BITS);
        let infinity = self.splat(infinity, words);
        let op = match builtin {
            Builtin::IsNan => BinaryOperator::Greater,
            _ => BinaryOperator::Equal,
        };
        self.binary(op, bits, infinity)
    }

    /// `faceforward`, `reflect` and `refract` of scalars, which naga knows for vectors alone.
    fn bend_scalar(
        &mut self,
        builtin: Builtin,
        a: Value,
        b: Value,
        c: Option<Value>,
    ) -> Result<Value, String> {
        // As vectors whose second component is zero, all three give the same.
        let vec2 = Type::Vector(Scalar::Float, 2);
        let zero = self.float(0.0);
        let a = self.compose(vec2, vec![a, zero])?;
        let b = self.compose(vec2, vec![b, zero])?;
        let missing = "an argument is missing";
        let vector = match builtin {
            Builtin::Reflect => self.math(MathFunction::Reflect, &[a, b]),
            Builtin::Refract => self.math(MathFunction::Refract, &[a, b, c.ok_or(missing)?]),
            _ => {
                let c = self.compose(vec2, vec![c.ok_or(missing)?, zero])?;
                self.math(MathFunction::FaceForward, &[a, b, c])
            }
        };
        Ok(self.part(vector, 0))
    }

    fn multiply_components(&mut self, a: Value, b: Value, ty: Type) -> Result<Value, String> {
        let Type::Matrix { columns, .. } = ty else {
            return Err("no matrix".into());
        };
        let mut parts = Vec::with_capacity(columns.into());
        for index in 0..columns.into() {
            let (a, b) = (self.part(a, index), self.part(b, index));
            parts.push(self.binary(BinaryOperator::Multiply, a, b));
        }
        self.compose(ty, parts)
    }

    fn outer_product(&mut self, column: Value, row: Value, ty: Type) -> Result<Value, String> {
        let Type::Matrix { columns, .. } = ty else {
            return Err("no matrix".into());
        };
        let mut parts = Vec::with_capacity(columns.into());
        for index in 0..columns.into() {
            let factor = self.part(row, index);
            parts.push(self.binary(BinaryOperator::Multiply, column, factor));
        }
        self.compose(ty, parts)
    }

    /// The inverse of a matrix, which naga cannot write for Metal.
    fn inverse(&mut self, matrix: Value, ty: Type) -> Result<Value, String> {
        use BinaryOperator::{Add, Multiply, Subtract};
        let Type::Matrix { columns, .. } = ty else {
            return Err("no matrix".into());
        };
        let one = self.float(1.0);
        let columns: Vec<_> = (0..columns.into())
            .map(|index| self.part(matrix, index))
            .collect();
        let dot = |body: &mut Self, a, b| body.math(MathFunction::Dot, &[a, b]);
        let cross = |body: &mut Self, a, b| body.math(MathFunction::Cross, &[a, b]);
        let (rows, determinant) = match columns[..] {
            [a, b] => {
                let [ax, ay] = [0, 1].map(|index| self.part(a, index));
                let [bx, by] = [0, 1].map(|index| self.part(b, index));
                let row = Type::Vector(Scalar::Float, 2);
                let [minus_ay, minus_bx] = [ay, bx].map(|value| self.negative(value));
                let rows = vec![
                    self.compose(row, vec![by, minus_bx])?,
                    self.compose(row, vec![minus_ay, ax])?,
                ];
                (rows, self.math(MathFunction::Determinant, &[matrix]))
            }
            [a, b, c] => {
                let rows = vec![cross(self, b, c), cross(self, c, a), cross(self, a, b)];
                let determinant = dot(self, a, rows[0]);
                (rows, determinant)
            }
            [a, b, c, d] => {
                // From the upper three rows and the last one, see Lengyel, "Foundations of Game
                // Engine Development", volume 1, section 1.7.
                let [aw, bw, cw, dw] = [a, b, c, d].map(|column| self.part(column, 3));
                let [a, b, c, d] = [a, b, c, d].map(|column| self.first(column, 3));
                let difference = |body: &mut Self, a, by_a, b, by_b| {
                    let (a, b) = (
                        body.binary(Multiply, a, by_a),
                        body.binary(Multiply, b, by_b),
                    );
                    body.binary(Subtract, a, b)
                };
                let (s, t) = (cross(self, a, b), cross(self, c, d));
                let u = difference(self, a, bw, b, aw);
                let v = difference(self, c, dw, d, cw);
                let (sv, tu) = (dot(self, s, v), dot(self, t, u));
                let determinant = self.binary(Add, sv, tu);
                let mut rows = Vec::with_capacity(4);
                for (left, right, normal, factor, column, adds) in [
                    (b, v, t, bw, b, true),
                    (v, a, t, aw, a, false),
                    (d, u, s, dw, d, true),
                    (u, c, s, cw, c, false),
                ] {
                    let product = cross(self, left, right);
                    let normal_part = self.binary(Multiply, normal, factor);
                    let last = dot(self, column, normal);
                    let (op, last) = if adds {
                        (Add, self.negative(last))
                    } else {
                        (Subtract, last)
                    };
                    let first = self.binary(op, product, normal_part);
                    rows.push(self.compose(Type::Vector(Scalar::Float, 4), vec![first, last])?);
                }
                (rows, determinant)
            }
            _ => return Err("a matrix of impossible size".into()),
        };
        let factor = self.binary(BinaryOperator::Divide, one, determinant);
        let transposed = self.compose(ty, rows)?;
        let adjugate = self.math(MathFunction::Transpose, &[transposed]);
        Ok(self.binary(Multiply, adjugate, factor))
    }

    fn negative(&mut self, expr: Value) -> Value {
        self.add(Expression::Unary {
            op: UnaryOperator::Negate,
            expr,
        })
    }
}
