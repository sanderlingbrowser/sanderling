//! Expressions and their types.

use super::lexer::Token;
use super::{DEEPEST, Parser, Symbol};
use crate::ast::*;
use crate::builtins::Builtin;
use crate::types::{Scalar, Type};

/// The operators with two sides, and how strongly each binds.
fn binary_operator(sign: &str) -> Option<(BinaryOp, u8)> {
    Some(match sign {
        "||" => (BinaryOp::LogicalOr, 1),
        "^^" => (BinaryOp::LogicalXor, 2),
        "&&" => (BinaryOp::LogicalAnd, 3),
        "|" => (BinaryOp::Or, 4),
        "^" => (BinaryOp::ExclusiveOr, 5),
        "&" => (BinaryOp::And, 6),
        "==" => (BinaryOp::Equal, 7),
        "!=" => (BinaryOp::NotEqual, 7),
        "<" => (BinaryOp::Less, 8),
        ">" => (BinaryOp::Greater, 8),
        "<=" => (BinaryOp::LessEqual, 8),
        ">=" => (BinaryOp::GreaterEqual, 8),
        "<<" => (BinaryOp::ShiftLeft, 9),
        ">>" => (BinaryOp::ShiftRight, 9),
        "+" => (BinaryOp::Add, 10),
        "-" => (BinaryOp::Subtract, 10),
        "*" => (BinaryOp::Multiply, 11),
        "/" => (BinaryOp::Divide, 11),
        "%" => (BinaryOp::Remainder, 11),
        _ => return None,
    })
}

fn binary_type(op: BinaryOp, left: Type, right: Type) -> Option<Type> {
    use BinaryOp::*;
    match op {
        Equal | NotEqual => (left == right).then_some(Type::BOOL),
        Less | LessEqual | Greater | GreaterEqual => (left == right
            && matches!(
                left,
                Type::Scalar(Scalar::Float | Scalar::Int | Scalar::Uint)
            ))
        .then_some(Type::BOOL),
        LogicalAnd | LogicalOr | LogicalXor => {
            (left == Type::BOOL && right == Type::BOOL).then_some(Type::BOOL)
        }
        ShiftLeft | ShiftRight => {
            let integers = !left.is_matrix()
                && matches!(left.scalar()?, Scalar::Int | Scalar::Uint)
                && matches!(right, Type::Scalar(_) | Type::Vector(..))
                && matches!(right.scalar()?, Scalar::Int | Scalar::Uint);
            (integers && (left.components() == right.components() || !right.is_vector()))
                .then_some(left)
        }
        Multiply if left.is_matrix() || right.is_matrix() => match (left, right) {
            (
                Type::Matrix { columns, rows },
                Type::Matrix {
                    columns: columns2,
                    rows: rows2,
                },
            ) => (columns == rows2).then_some(Type::Matrix {
                columns: columns2,
                rows,
            }),
            (Type::Matrix { columns, rows }, Type::Vector(Scalar::Float, size)) => {
                (columns == size).then_some(Type::Vector(Scalar::Float, rows))
            }
            (Type::Vector(Scalar::Float, size), Type::Matrix { columns, rows }) => {
                (rows == size).then_some(Type::Vector(Scalar::Float, columns))
            }
            _ => mixed_type(left, right),
        },
        Add | Subtract | Multiply | Divide => mixed_type(left, right),
        Remainder | And | Or | ExclusiveOr => {
            mixed_type(left, right).filter(|ty| ty.scalar() != Some(Scalar::Float))
        }
    }
}

/// The type of an operation on each component, where one side may be a single scalar.
fn mixed_type(left: Type, right: Type) -> Option<Type> {
    let scalar = left.scalar()?;
    if scalar == Scalar::Bool || right.scalar()? != scalar {
        None
    } else if left == right || right.components() == 1 {
        Some(left)
    } else {
        (left.components() == 1).then_some(right)
    }
}

impl<'a> Parser<'a> {
    /// Adds an expression and works out what it costs.
    pub(super) fn add(&mut self, kind: ExprKind, ty: Type) -> Result<ExprId, String> {
        use ExprKind::*;
        let (parts, own_cost): (&[ExprId], u8) = match &kind {
            Literal(_) | Global(_) | Local(_) => (&[], 0),
            Member { base, .. } | Swizzle { base, .. } => (&[*base], 0),
            Index { base, index } => (&[*base, *index], 1),
            Unary { operand, .. } => (&[*operand], 1),
            Binary { left, right, .. } => (&[*left, *right], 1),
            Step { target, .. } => (&[*target], COSTLY),
            Assign { target, value, .. } => (&[*target, *value], COSTLY),
            Select {
                condition,
                accept,
                reject,
            } => (&[*condition, *accept, *reject], 1),
            Comma { first, second } => (&[*first, *second], 0),
            Construct(arguments) => (arguments, 1),
            Call { arguments, .. } => (arguments, COSTLY),
            Builtin { builtin, arguments } => match builtin {
                crate::builtins::Builtin::Texture(_) | crate::builtins::Builtin::Modf => {
                    (arguments, COSTLY)
                }
                _ => (arguments, 2),
            },
        };
        let mut cost = own_cost;
        let mut depth = 0;
        for &part in parts {
            let part = self.ast.expr(part);
            cost = cost.saturating_add(part.cost);
            depth = depth.max(part.depth);
        }
        if depth == DEEPEST {
            return Err("an expression nests too deeply".into());
        }
        self.deepest = self.deepest.max(self.depth + depth + 1);
        self.ast.exprs.push(Expr {
            kind,
            ty,
            cost,
            depth: depth + 1,
        });
        Ok(self.ast.exprs.len() as ExprId - 1)
    }

    fn ty(&self, id: ExprId) -> Type {
        self.ast.expr(id).ty
    }

    /// Reads an expression, with commas.
    pub(super) fn expression(&mut self) -> Result<ExprId, String> {
        let mut result = self.assignment()?;
        while self.eat(",") {
            let second = self.assignment()?;
            let ty = self.ty(second);
            result = self.add(
                ExprKind::Comma {
                    first: result,
                    second,
                },
                ty,
            )?;
        }
        Ok(result)
    }

    pub(super) fn assignment(&mut self) -> Result<ExprId, String> {
        let target = self.conditional()?;
        let op = match *self.peek() {
            Token::Sign("=") => None,
            Token::Sign(sign) if sign.len() > 1 && sign.ends_with('=') => {
                match binary_operator(&sign[..sign.len() - 1]) {
                    Some((op, _)) => Some(op),
                    None => return Ok(target),
                }
            }
            _ => return Ok(target),
        };
        self.position += 1;
        let value = self.nested(Self::assignment)?;
        self.assign(op, target, value)
    }

    pub(super) fn assign(
        &mut self,
        op: Option<BinaryOp>,
        target: ExprId,
        value: ExprId,
    ) -> Result<ExprId, String> {
        let (ty, value_ty) = (self.ty(target), self.ty(value));
        let result = match op {
            Some(op) => binary_type(op, ty, value_ty),
            None => Some(value_ty),
        };
        if result != Some(ty) || ty == Type::Void {
            return Err(self.unexpected("an assignment of the right type"));
        }
        self.mark_written(target)?;
        self.add(ExprKind::Assign { op, target, value }, ty)
    }

    /// Notes that a variable changes, wherever in it the expression points.
    fn mark_written(&mut self, target: ExprId) -> Result<(), String> {
        match self.ast.expr(target).kind {
            ExprKind::Local(local) => {
                self.locals[local as usize].written = true;
                Ok(())
            }
            ExprKind::Global(global) => match self.ast.global(global).storage {
                Storage::Uniform | Storage::Block | Storage::Const | Storage::Attribute => {
                    Err("a constant is written to".into())
                }
                _ => Ok(()),
            },
            ExprKind::Member { base, .. }
            | ExprKind::Index { base, .. }
            | ExprKind::Swizzle { base, .. } => self.mark_written(base),
            _ => Err("something other than a variable is written to".into()),
        }
    }

    pub(super) fn conditional(&mut self) -> Result<ExprId, String> {
        let condition = self.binary(1)?;
        if !self.eat("?") {
            return Ok(condition);
        }
        let accept = self.nested(Self::expression)?;
        self.expect(":")?;
        let reject = self.nested(Self::assignment)?;
        let ty = self.ty(accept);
        if self.ty(condition) != Type::BOOL || ty != self.ty(reject) {
            return Err(self.unexpected("a choice between equal types"));
        }
        self.add(
            ExprKind::Select {
                condition,
                accept,
                reject,
            },
            ty,
        )
    }

    /// Reads operators that bind at least as strongly as `weakest`.
    fn binary(&mut self, weakest: u8) -> Result<ExprId, String> {
        let mut left = self.unary()?;
        while let Token::Sign(sign) = *self.peek()
            && let Some((op, strength)) = binary_operator(sign)
            && strength >= weakest
        {
            self.position += 1;
            let right = self.binary(strength + 1)?;
            let ty = binary_type(op, self.ty(left), self.ty(right))
                .ok_or_else(|| self.unexpected("operands that go together"))?;
            left = self.add(ExprKind::Binary { op, left, right }, ty)?;
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<ExprId, String> {
        let Token::Sign(sign) = *self.peek() else {
            return self.postfix();
        };
        let op = match sign {
            "-" => UnaryOp::Negate,
            "!" => UnaryOp::Not,
            "~" => UnaryOp::BitNot,
            "+" => {
                self.position += 1;
                return self.nested(Self::unary);
            }
            "++" | "--" => {
                self.position += 1;
                let target = self.nested(Self::unary)?;
                return self.step(target, sign == "--", false);
            }
            _ => return self.postfix(),
        };
        self.position += 1;
        let operand = self.nested(Self::unary)?;
        let ty = self.ty(operand);
        if let ExprKind::Literal(literal) = &mut self.ast.exprs[operand as usize].kind
            && op == UnaryOp::Negate
        {
            match literal {
                Literal::Float(value) => *value = -*value,
                Literal::Int(value) => *value = value.wrapping_neg(),
                Literal::Uint(value) => *value = value.wrapping_neg(),
                Literal::Bool(_) => return Err(self.unexpected("a number")),
            }
            return Ok(operand);
        }
        let fits = match op {
            UnaryOp::Negate => ty.scalar().is_some_and(|scalar| scalar != Scalar::Bool),
            UnaryOp::Not => ty == Type::BOOL,
            UnaryOp::BitNot => matches!(ty.scalar(), Some(Scalar::Int | Scalar::Uint)),
        };
        if !fits {
            return Err(self.unexpected("an operand that fits"));
        }
        self.add(ExprKind::Unary { op, operand }, ty)
    }

    fn step(&mut self, target: ExprId, down: bool, postfix: bool) -> Result<ExprId, String> {
        let ty = self.ty(target);
        if ty.scalar().is_none_or(|scalar| scalar == Scalar::Bool) {
            return Err(self.unexpected("a number"));
        }
        self.mark_written(target)?;
        self.add(
            ExprKind::Step {
                target,
                down,
                postfix,
            },
            ty,
        )
    }

    fn postfix(&mut self) -> Result<ExprId, String> {
        let mut result = self.primary()?;
        loop {
            let Token::Sign(sign) = *self.peek() else {
                return Ok(result);
            };
            match sign {
                "." => {
                    self.position += 1;
                    let name = self.word()?;
                    result = if name == "length" && self.sees("(") {
                        self.array_size(result)?
                    } else {
                        self.member(result, name)?
                    };
                }
                "[" => {
                    self.position += 1;
                    let index = self.nested(Self::expression)?;
                    self.expect("]")?;
                    result = self.index(result, index)?;
                }
                "++" | "--" => {
                    self.position += 1;
                    result = self.step(result, sign == "--", true)?;
                }
                _ => return Ok(result),
            }
        }
    }

    /// Reads the brackets of `array.length()`.
    fn array_size(&mut self, array: ExprId) -> Result<ExprId, String> {
        self.expect("(")?;
        self.expect(")")?;
        let Type::Array(index) = self.ty(array) else {
            return Err(self.unexpected("an array"));
        };
        let length = self.ast.types.array(index).1;
        self.add(ExprKind::Literal(Literal::Int(length as i32)), Type::INT)
    }

    fn member(&mut self, base: ExprId, name: &str) -> Result<ExprId, String> {
        match self.ty(base) {
            Type::Struct(index) => {
                let fields = &self.ast.types.structure(index).fields;
                let field = fields.iter().position(|field| field.name == name);
                let field = field.ok_or_else(|| format!("there is no field {name}"))?;
                let ty = fields[field].ty;
                self.add(
                    ExprKind::Member {
                        base,
                        field: field as u32,
                    },
                    ty,
                )
            }
            Type::Vector(scalar, size) => {
                let swizzle = read_swizzle(name, size)
                    .ok_or_else(|| format!("{name} selects no components"))?;
                self.swizzle(base, scalar, swizzle)
            }
            _ => Err(self.unexpected("a struct or vector")),
        }
    }

    fn swizzle(
        &mut self,
        mut base: ExprId,
        scalar: Scalar,
        mut swizzle: Swizzle,
    ) -> Result<ExprId, String> {
        // One of another becomes a single one.
        if let ExprKind::Swizzle {
            base: inner_base,
            swizzle: inner,
        } = self.ast.expr(base).kind
        {
            base = inner_base;
            swizzle.components = swizzle
                .components
                .map(|component| inner.components[usize::from(component)]);
        }
        self.add(
            ExprKind::Swizzle { base, swizzle },
            Type::sized(scalar, swizzle.size),
        )
    }

    fn index(&mut self, base: ExprId, index: ExprId) -> Result<ExprId, String> {
        let (ty, length) = match self.ty(base) {
            Type::Array(array) => self.ast.types.array(array),
            Type::Matrix { columns, rows } => {
                (Type::Vector(Scalar::Float, rows), u32::from(columns))
            }
            Type::Vector(scalar, size) => (Type::Scalar(scalar), u32::from(size)),
            _ => return Err(self.unexpected("something that has an index")),
        };
        match self.ast.expr(index).kind {
            ExprKind::Literal(literal) => {
                let known = literal.index().filter(|index| *index < length);
                let known = known.ok_or("an index is out of range")?;
                if let Type::Vector(scalar, _) = self.ty(base) {
                    let components = [known as u8, 0, 0, 0];
                    return self.swizzle(
                        base,
                        scalar,
                        Swizzle {
                            size: 1,
                            components,
                        },
                    );
                }
            }
            _ if !matches!(self.ty(index), Type::INT | Type::UINT) => {
                return Err(self.unexpected("an integer"));
            }
            _ if !self.ty(base).is_vector() => self.mark_indexed(base),
            _ => {}
        }
        self.add(ExprKind::Index { base, index }, ty)
    }

    fn mark_indexed(&mut self, mut base: ExprId) {
        while let ExprKind::Member { base: inner, .. } | ExprKind::Index { base: inner, .. } =
            self.ast.expr(base).kind
        {
            base = inner;
        }
        if let ExprKind::Local(local) = self.ast.expr(base).kind {
            self.locals[local as usize].indexed = true;
        }
    }

    fn primary(&mut self) -> Result<ExprId, String> {
        let literal = match self.next() {
            Token::Sign("(") => {
                let inner = self.nested(Self::expression)?;
                self.expect(")")?;
                return Ok(inner);
            }
            Token::Word("true") => Literal::Bool(true),
            Token::Word("false") => Literal::Bool(false),
            Token::Word(word) => return self.named(word),
            Token::Float(value) => Literal::Float(value),
            Token::Int(value) => Literal::Int(value),
            Token::Uint(value) => Literal::Uint(value),
            _ => {
                self.position -= 1;
                return Err(self.unexpected("a value"));
            }
        };
        self.add(ExprKind::Literal(literal), Type::Scalar(literal.scalar()))
    }

    /// Reads what begins with a name, which has been read already.
    fn named(&mut self, name: &'a str) -> Result<ExprId, String> {
        let symbol = self.lookup(name);
        if self.sees("(") || self.sees("[") {
            let ty = match symbol {
                Some(Symbol::Struct(ty)) => Some(ty),
                Some(_) => None,
                None => Type::from_name(name),
            };
            if let Some(ty) = ty {
                return self.constructor(ty);
            }
        }
        if self.sees("(") {
            return self.call(name);
        }
        match symbol {
            Some(Symbol::Local(local)) => {
                self.add(ExprKind::Local(local), self.locals[local as usize].ty)
            }
            Some(Symbol::Constant(literal)) => {
                self.add(ExprKind::Literal(literal), Type::Scalar(literal.scalar()))
            }
            Some(Symbol::Global(global)) => self.global(global),
            Some(Symbol::Member(global, field)) => {
                let base = self.global(global)?;
                let Type::Struct(index) = self.ty(base) else {
                    return Err(self.unexpected("a block"));
                };
                let ty = self.ast.types.structure(index).fields[field as usize].ty;
                self.add(ExprKind::Member { base, field }, ty)
            }
            Some(Symbol::Struct(_)) => Err(self.unexpected("a value")),
            None => match self.special(name)? {
                Some(global) => self.global(global),
                None => Err(format!("the name {name} is unknown")),
            },
        }
    }

    fn global(&mut self, global: GlobalId) -> Result<ExprId, String> {
        self.mentions.push(global);
        self.add(ExprKind::Global(global), self.ast.global(global).ty)
    }

    fn arguments(&mut self) -> Result<Vec<ExprId>, String> {
        self.expect("(")?;
        let mut arguments = Vec::new();
        if self.eat_word("void") || self.sees(")") {
            self.expect(")")?;
            return Ok(arguments);
        }
        self.nested(|parser| {
            loop {
                arguments.push(parser.assignment()?);
                if !parser.eat(",") {
                    return parser.expect(")");
                }
            }
        })?;
        Ok(arguments)
    }

    /// Reads a constructor from the brackets on.
    fn constructor(&mut self, mut ty: Type) -> Result<ExprId, String> {
        let mut array = None;
        if self.eat("[") {
            let length = if self.sees("]") {
                None
            } else {
                Some(self.expression()?)
            };
            self.expect("]")?;
            array = Some(length);
        }
        let arguments = self.arguments()?;
        if array.is_some() {
            ty = self.ast.types.add_array(ty, arguments.len() as u32)?;
        }
        let fits = match ty {
            Type::Struct(index) => {
                let fields = &self.ast.types.structure(index).fields;
                fields.len() == arguments.len()
                    && fields
                        .iter()
                        .zip(&arguments)
                        .all(|(field, &value)| field.ty == self.ty(value) && field.member.is_some())
            }
            Type::Array(index) => {
                let element = self.ast.types.array(index).0;
                arguments.iter().all(|&value| self.ty(value) == element)
            }
            Type::Scalar(_) | Type::Vector(..) | Type::Matrix { .. } => {
                self.has_enough_components(ty, &arguments)
            }
            Type::Void | Type::Sampler(_) => false,
        };
        if !fits {
            return Err(self.unexpected("the right arguments for a constructor"));
        }
        // Whatever is a plain number stays one, so that it can be an index or a constant.
        if let (Type::Scalar(scalar), &[value]) = (ty, &arguments[..])
            && let ExprKind::Literal(literal) = self.ast.expr(value).kind
        {
            return self.add(ExprKind::Literal(literal.convert(scalar)), ty);
        }
        self.add(ExprKind::Construct(arguments), ty)
    }

    fn has_enough_components(&self, ty: Type, arguments: &[ExprId]) -> bool {
        let mut components = 0u32;
        for &argument in arguments {
            let ty = self.ty(argument);
            if ty.scalar().is_none() {
                return false;
            }
            components += u32::from(ty.components());
        }
        match arguments {
            [] => false,
            [single] if self.ty(*single).is_matrix() && ty.is_matrix() => true,
            [single] if self.ty(*single).components() == 1 => true,
            _ => components >= u32::from(ty.components()),
        }
    }

    /// Reads a call of a function from the brackets on.
    fn call(&mut self, name: &'a str) -> Result<ExprId, String> {
        let arguments = self.arguments()?;
        let types: Vec<Type> = arguments
            .iter()
            .map(|&argument| self.ty(argument))
            .collect();
        let overloads = self.function_names.get(name);
        let known = overloads.and_then(|overloads| {
            overloads
                .iter()
                .find(|(parameters, _)| *parameters == types)
        });
        if let Some(&(_, function)) = known {
            self.calls.push(function);
            let directions = self.ast.function(function).parameters.clone();
            for (&argument, direction) in arguments.iter().zip(directions) {
                if direction != Direction::In {
                    self.mark_written(argument)?;
                }
            }
            let ty = self.ast.function(function).result;
            return self.add(
                ExprKind::Call {
                    function,
                    arguments,
                },
                ty,
            );
        }
        let unknown = || format!("the function {name} is unknown");
        let builtin = Builtin::from_name(name).ok_or_else(unknown)?;
        if builtin == Builtin::Modf {
            self.mark_written(*arguments.get(1).ok_or_else(unknown)?)?;
        }
        let ty = builtin.result(&types).ok_or_else(unknown)?;
        self.add(ExprKind::Builtin { builtin, arguments }, ty)
    }
}

fn read_swizzle(name: &str, size: u8) -> Option<Swizzle> {
    let mut components = [0; 4];
    if name.is_empty() || name.len() > 4 {
        return None;
    }
    let set = ["xyzw", "rgba", "stpq"]
        .into_iter()
        .find(|set| set.contains(&name[..1]))?;
    for (component, letter) in components.iter_mut().zip(name.chars()) {
        *component = set.find(letter)? as u8;
        if *component >= size {
            return None;
        }
    }
    Some(Swizzle {
        size: name.len() as u8,
        components,
    })
}
