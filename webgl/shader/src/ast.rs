//! A shader after parsing. Every expression knows its type.

use crate::Stage;
use crate::builtins::Builtin;
use crate::types::{Precision, Scalar, Type, Types};

pub type ExprId = u32;
pub type GlobalId = u32;
pub type LocalId = u32;
pub type FunctionId = u32;

/// The cost of an expression that must not be evaluated unless its value is wanted.
pub const COSTLY: u8 = u8::MAX;

#[derive(Debug)]
pub struct Ast {
    pub stage: Stage,
    /// Whether `gl_FragColor` goes to all attachments, which an extension brings.
    pub broadcasts: bool,
    pub types: Types,
    pub globals: Vec<Global>,
    pub functions: Vec<Function>,
    pub exprs: Vec<Expr>,
    pub main: FunctionId,
    /// The functions that `main` needs, and it itself, each after those that it calls.
    pub reachable: Vec<FunctionId>,
}

impl Ast {
    pub fn expr(&self, id: ExprId) -> &Expr {
        &self.exprs[id as usize]
    }

    pub fn global(&self, id: GlobalId) -> &Global {
        &self.globals[id as usize]
    }

    pub fn function(&self, id: FunctionId) -> &Function {
        &self.functions[id as usize]
    }

    /// The globals that the program can touch, with their numbers.
    pub fn used_globals(&self) -> impl Iterator<Item = (GlobalId, &Global)> {
        (0..).zip(&self.globals).filter(|(_, global)| global.used)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Special {
    Position,
    PointSize,
    VertexId,
    InstanceId,
    FragCoord,
    FrontFacing,
    PointCoord,
    FragDepth,
    /// `gl_FragColor`.
    FragColor,
    /// `gl_FragData`.
    FragData,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Storage {
    /// An ordinary variable of the shader.
    Private,
    Const,
    Attribute,
    /// Goes from the vertex to the fragment shader.
    Varying,
    Output,
    Uniform,
    /// A uniform block. Its type is a struct, or an array of it.
    Block,
    Special(Special),
}

#[derive(Debug)]
pub struct Global {
    /// For a uniform block, the name of the block.
    pub name: String,
    pub ty: Type,
    pub storage: Storage,
    pub precision: Precision,
    pub location: Option<u32>,
    pub flat: bool,
    pub centroid: bool,
    pub invariant: bool,
    /// Whether the name of a block's instance stands before the names of its fields.
    pub instanced: bool,
    pub init: Option<ExprId>,
    /// Whether anything that can run mentions it.
    pub used: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    In,
    Out,
    InOut,
}

#[derive(Debug)]
pub struct Local {
    pub ty: Type,
    /// Whether anything but its declaration gives it a value.
    pub written: bool,
    /// Whether an index that is only known at run time selects a part of it.
    pub indexed: bool,
    /// Whether the cases of a `switch` share it.
    pub in_switch: bool,
}

#[derive(Debug)]
pub struct Function {
    pub name: String,
    pub result: Type,
    /// The parameters are the first of the locals.
    pub parameters: Vec<Direction>,
    pub locals: Vec<Local>,
    pub body: Option<Vec<Stmt>>,
    /// How deeply statements and expressions nest in the body.
    pub depth: u16,
    pub calls: Vec<FunctionId>,
    pub globals: Vec<GlobalId>,
}

#[derive(Debug)]
pub enum Stmt {
    Expr(ExprId),
    Declare {
        local: LocalId,
        init: Option<ExprId>,
    },
    Block(Vec<Stmt>),
    If {
        condition: ExprId,
        accept: Vec<Stmt>,
        reject: Vec<Stmt>,
    },
    Switch {
        selector: ExprId,
        cases: Vec<Case>,
    },
    /// `for`, `while` and, if the condition comes last, `do`.
    Loop {
        condition: Option<ExprId>,
        condition_last: bool,
        step: Option<ExprId>,
        body: Vec<Stmt>,
    },
    Break,
    Continue,
    Return(Option<ExprId>),
    Discard,
}

#[derive(Debug)]
pub struct Case {
    /// None for `default`.
    pub label: Option<Literal>,
    pub body: Vec<Stmt>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Literal {
    Float(f32),
    Int(i32),
    Uint(u32),
    Bool(bool),
}

impl Literal {
    pub fn scalar(self) -> Scalar {
        match self {
            Literal::Float(_) => Scalar::Float,
            Literal::Int(_) => Scalar::Int,
            Literal::Uint(_) => Scalar::Uint,
            Literal::Bool(_) => Scalar::Bool,
        }
    }

    pub fn one(scalar: Scalar) -> Literal {
        Literal::Bool(true).convert(scalar)
    }

    /// What the constructor of another scalar makes of it.
    pub fn convert(self, to: Scalar) -> Literal {
        match (to, self) {
            (Scalar::Float, Literal::Float(value)) => Literal::Float(value),
            (Scalar::Float, Literal::Int(value)) => Literal::Float(value as f32),
            (Scalar::Float, Literal::Uint(value)) => Literal::Float(value as f32),
            (Scalar::Float, Literal::Bool(value)) => Literal::Float(value.into()),
            (Scalar::Int, Literal::Float(value)) => Literal::Int(value as i32),
            (Scalar::Int, Literal::Int(value)) => Literal::Int(value),
            (Scalar::Int, Literal::Uint(value)) => Literal::Int(value as i32),
            (Scalar::Int, Literal::Bool(value)) => Literal::Int(value.into()),
            (Scalar::Uint, Literal::Float(value)) => Literal::Uint(value as u32),
            (Scalar::Uint, Literal::Int(value)) => Literal::Uint(value as u32),
            (Scalar::Uint, Literal::Uint(value)) => Literal::Uint(value),
            (Scalar::Uint, Literal::Bool(value)) => Literal::Uint(value.into()),
            (Scalar::Bool, Literal::Float(value)) => Literal::Bool(value != 0.0),
            (Scalar::Bool, Literal::Int(value)) => Literal::Bool(value != 0),
            (Scalar::Bool, Literal::Uint(value)) => Literal::Bool(value != 0),
            (Scalar::Bool, Literal::Bool(value)) => Literal::Bool(value),
        }
    }

    /// Its value as an index, if it can be one.
    pub fn index(self) -> Option<u32> {
        match self {
            Literal::Int(value) => u32::try_from(value).ok(),
            Literal::Uint(value) => Some(value),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    Negate,
    Not,
    BitNot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    And,
    Or,
    ExclusiveOr,
    ShiftLeft,
    ShiftRight,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    LogicalAnd,
    LogicalOr,
    LogicalXor,
}

/// The components that a swizzle selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Swizzle {
    pub size: u8,
    pub components: [u8; 4],
}

impl Swizzle {
    pub fn components(&self) -> &[u8] {
        &self.components[..usize::from(self.size)]
    }
}

#[derive(Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub ty: Type,
    /// Roughly how much work it is, or [`COSTLY`].
    pub cost: u8,
    /// How deeply other expressions nest in it.
    pub depth: u16,
}

#[derive(Debug)]
pub enum ExprKind {
    Literal(Literal),
    Global(GlobalId),
    Local(LocalId),
    Member {
        base: ExprId,
        field: u32,
    },
    Index {
        base: ExprId,
        index: ExprId,
    },
    Swizzle {
        base: ExprId,
        swizzle: Swizzle,
    },
    Unary {
        op: UnaryOp,
        operand: ExprId,
    },
    Binary {
        op: BinaryOp,
        left: ExprId,
        right: ExprId,
    },
    /// `++` and `--`.
    Step {
        target: ExprId,
        down: bool,
        /// Whether its value is that from before.
        postfix: bool,
    },
    Assign {
        op: Option<BinaryOp>,
        target: ExprId,
        value: ExprId,
    },
    Select {
        condition: ExprId,
        accept: ExprId,
        reject: ExprId,
    },
    Comma {
        first: ExprId,
        second: ExprId,
    },
    Construct(Vec<ExprId>),
    Call {
        function: FunctionId,
        arguments: Vec<ExprId>,
    },
    Builtin {
        builtin: Builtin,
        arguments: Vec<ExprId>,
    },
}
