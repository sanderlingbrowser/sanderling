//! The functions that the language brings along, and the types of their results.

use crate::types::{Dimension, SamplerType, Scalar, Type};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Builtin {
    Radians,
    Degrees,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Sinh,
    Cosh,
    Tanh,
    Asinh,
    Acosh,
    Atanh,
    Pow,
    Exp,
    Log,
    Exp2,
    Log2,
    Sqrt,
    InverseSqrt,
    Abs,
    Sign,
    Floor,
    Trunc,
    Round,
    Ceil,
    Fract,
    Mod,
    Modf,
    Min,
    Max,
    Clamp,
    Mix,
    Step,
    SmoothStep,
    IsNan,
    IsInf,
    FloatBitsToInt,
    FloatBitsToUint,
    IntBitsToFloat,
    PackSnorm2x16,
    UnpackSnorm2x16,
    PackUnorm2x16,
    UnpackUnorm2x16,
    PackHalf2x16,
    UnpackHalf2x16,
    Length,
    Distance,
    Dot,
    Cross,
    Normalize,
    FaceForward,
    Reflect,
    Refract,
    MatrixCompMult,
    OuterProduct,
    Transpose,
    Determinant,
    Inverse,
    LessThan,
    LessThanEqual,
    GreaterThan,
    GreaterThanEqual,
    Equal,
    NotEqual,
    Any,
    All,
    Not,
    Dfdx,
    Dfdy,
    Fwidth,
    TextureSize,
    Texture(Lookup),
}

/// What the name of a texture function asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lookup {
    pub projected: bool,
    pub level: Level,
    pub offset: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Level {
    #[default]
    Automatic,
    Explicit,
    Gradient,
    /// `texelFetch`, which counts in texels.
    Fetch,
}

impl Builtin {
    pub fn from_name(name: &str) -> Option<Builtin> {
        use Builtin::*;
        Some(match name {
            "radians" => Radians,
            "degrees" => Degrees,
            "sin" => Sin,
            "cos" => Cos,
            "tan" => Tan,
            "asin" => Asin,
            "acos" => Acos,
            "atan" => Atan,
            "sinh" => Sinh,
            "cosh" => Cosh,
            "tanh" => Tanh,
            "asinh" => Asinh,
            "acosh" => Acosh,
            "atanh" => Atanh,
            "pow" => Pow,
            "exp" => Exp,
            "log" => Log,
            "exp2" => Exp2,
            "log2" => Log2,
            "sqrt" => Sqrt,
            "inversesqrt" => InverseSqrt,
            "abs" => Abs,
            "sign" => Sign,
            "floor" => Floor,
            "trunc" => Trunc,
            "round" | "roundEven" => Round,
            "ceil" => Ceil,
            "fract" => Fract,
            "mod" => Mod,
            "modf" => Modf,
            "min" => Min,
            "max" => Max,
            "clamp" => Clamp,
            "mix" => Mix,
            "step" => Step,
            "smoothstep" => SmoothStep,
            "isnan" => IsNan,
            "isinf" => IsInf,
            "floatBitsToInt" => FloatBitsToInt,
            "floatBitsToUint" => FloatBitsToUint,
            "intBitsToFloat" | "uintBitsToFloat" => IntBitsToFloat,
            "packSnorm2x16" => PackSnorm2x16,
            "unpackSnorm2x16" => UnpackSnorm2x16,
            "packUnorm2x16" => PackUnorm2x16,
            "unpackUnorm2x16" => UnpackUnorm2x16,
            "packHalf2x16" => PackHalf2x16,
            "unpackHalf2x16" => UnpackHalf2x16,
            "length" => Length,
            "distance" => Distance,
            "dot" => Dot,
            "cross" => Cross,
            "normalize" => Normalize,
            "faceforward" => FaceForward,
            "reflect" => Reflect,
            "refract" => Refract,
            "matrixCompMult" => MatrixCompMult,
            "outerProduct" => OuterProduct,
            "transpose" => Transpose,
            "determinant" => Determinant,
            "inverse" => Inverse,
            "lessThan" => LessThan,
            "lessThanEqual" => LessThanEqual,
            "greaterThan" => GreaterThan,
            "greaterThanEqual" => GreaterThanEqual,
            "equal" => Equal,
            "notEqual" => NotEqual,
            "any" => Any,
            "all" => All,
            "not" => Not,
            "dFdx" => Dfdx,
            "dFdy" => Dfdy,
            "fwidth" => Fwidth,
            "textureSize" => TextureSize,
            _ => Texture(Lookup::from_name(name)?),
        })
    }

    /// The type of its result.
    pub fn result(self, arguments: &[Type]) -> Option<Type> {
        use Builtin::*;
        let first = *arguments.first()?;
        let second = arguments.get(1).copied();
        Some(match self {
            Length | Distance | Dot | Determinant => Type::FLOAT,
            // Their scalar may stand before the vector.
            Step => second?,
            SmoothStep => *arguments.get(2)?,
            IsNan | IsInf => first.with_scalar(Scalar::Bool),
            LessThan | LessThanEqual | GreaterThan | GreaterThanEqual | Equal | NotEqual => {
                first.with_scalar(Scalar::Bool)
            }
            Any | All => Type::BOOL,
            FloatBitsToInt => first.with_scalar(Scalar::Int),
            FloatBitsToUint => first.with_scalar(Scalar::Uint),
            IntBitsToFloat => first.with_scalar(Scalar::Float),
            PackSnorm2x16 | PackUnorm2x16 | PackHalf2x16 => Type::UINT,
            UnpackSnorm2x16 | UnpackUnorm2x16 | UnpackHalf2x16 => Type::Vector(Scalar::Float, 2),
            OuterProduct => Type::Matrix {
                columns: second?.components(),
                rows: first.components(),
            },
            Transpose => match first {
                Type::Matrix { columns, rows } => Type::Matrix {
                    columns: rows,
                    rows: columns,
                },
                _ => return None,
            },
            TextureSize => match first {
                Type::Sampler(SamplerType {
                    dimension: Dimension::D2 | Dimension::Cube,
                    ..
                }) => Type::Vector(Scalar::Int, 2),
                Type::Sampler(_) => Type::Vector(Scalar::Int, 3),
                _ => return None,
            },
            Texture(_) => match first {
                Type::Sampler(SamplerType { shadow: true, .. }) => Type::FLOAT,
                Type::Sampler(sampler) => Type::Vector(sampler.scalar, 4),
                _ => return None,
            },
            _ => first,
        })
    }
}

impl Lookup {
    fn from_name(name: &str) -> Option<Lookup> {
        let (rest, fetch) = match name.strip_prefix("texelFetch") {
            Some(rest) => (rest, true),
            None => (name.strip_prefix("texture")?, false),
        };
        let rest = rest
            .strip_prefix("2D")
            .or_else(|| rest.strip_prefix("Cube"))
            .unwrap_or(rest);
        let rest = rest.strip_suffix("EXT").unwrap_or(rest);
        let (rest, projected) = strip(rest, "Proj");
        let (rest, explicit) = strip(rest, "Lod");
        let (rest, gradient) = strip(rest, "Grad");
        let (rest, offset) = strip(rest, "Offset");
        let level = match (fetch, explicit, gradient) {
            (false, false, false) => Level::Automatic,
            (false, true, false) => Level::Explicit,
            (false, false, true) => Level::Gradient,
            (true, false, false) => Level::Fetch,
            _ => return None,
        };
        rest.is_empty().then_some(Lookup {
            projected,
            level,
            offset,
        })
    }
}

fn strip<'a>(name: &'a str, part: &str) -> (&'a str, bool) {
    match name.strip_prefix(part) {
        Some(rest) => (rest, true),
        None => (name, false),
    }
}
