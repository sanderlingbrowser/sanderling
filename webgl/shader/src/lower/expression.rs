//! Expressions.

use naga::{BinaryOperator, Expression, Handle, Statement, UnaryOperator};

use super::body::Body;
use super::naga_scalar;
use super::texture::SamplerRef;
use crate::ast::*;
use crate::types::{Scalar, Type};

type Value = Handle<Expression>;

/// The cost up to which both sides of a choice are computed, instead of a jump.
const CHEAP: u8 = 10;
/// The most numbers that `==` may compare, since each takes several instructions.
const MOST_COMPARED: u32 = 4096;

fn naga_operator(op: BinaryOp) -> BinaryOperator {
    match op {
        BinaryOp::Add => BinaryOperator::Add,
        BinaryOp::Subtract => BinaryOperator::Subtract,
        BinaryOp::Multiply => BinaryOperator::Multiply,
        BinaryOp::Divide => BinaryOperator::Divide,
        BinaryOp::Remainder => BinaryOperator::Modulo,
        BinaryOp::And => BinaryOperator::And,
        BinaryOp::Or => BinaryOperator::InclusiveOr,
        BinaryOp::ExclusiveOr => BinaryOperator::ExclusiveOr,
        BinaryOp::ShiftLeft => BinaryOperator::ShiftLeft,
        BinaryOp::ShiftRight => BinaryOperator::ShiftRight,
        BinaryOp::Equal => BinaryOperator::Equal,
        BinaryOp::NotEqual | BinaryOp::LogicalXor => BinaryOperator::NotEqual,
        BinaryOp::Less => BinaryOperator::Less,
        BinaryOp::LessEqual => BinaryOperator::LessEqual,
        BinaryOp::Greater => BinaryOperator::Greater,
        BinaryOp::GreaterEqual => BinaryOperator::GreaterEqual,
        BinaryOp::LogicalAnd => BinaryOperator::LogicalAnd,
        BinaryOp::LogicalOr => BinaryOperator::LogicalOr,
    }
}

impl Body<'_, '_> {
    /// Evaluates an expression that has a value.
    pub(super) fn value(&mut self, id: ExprId) -> Result<Value, String> {
        self.evaluate(id)?.ok_or("a value is missing".into())
    }

    /// Evaluates an expression, which has no value if it is a call of a `void` function.
    pub(super) fn evaluate(&mut self, id: ExprId) -> Result<Option<Value>, String> {
        self.builder.check_size(self.function.expressions.len())?;
        let ast = self.builder.ast;
        let expr = ast.expr(id);
        let value = match &expr.kind {
            ExprKind::Literal(literal) => self.literal(*literal),
            ExprKind::Global(_)
            | ExprKind::Local(_)
            | ExprKind::Member { .. }
            | ExprKind::Index { .. }
            | ExprKind::Swizzle { .. } => {
                let place = self.place(id)?;
                self.load_place(place, expr.ty)?
            }
            ExprKind::Unary { op, operand } => {
                let value = self.value(*operand)?;
                self.unary(*op, value, expr.ty)
            }
            ExprKind::Binary {
                op: op @ (BinaryOp::LogicalAnd | BinaryOp::LogicalOr),
                left,
                right,
            } if ast.expr(*right).cost > CHEAP => {
                let left = self.value(*left)?;
                let known = Literal::Bool(*op == BinaryOp::LogicalOr);
                self.choose(
                    left,
                    Type::BOOL,
                    |body| match op {
                        BinaryOp::LogicalAnd => body.value(*right),
                        _ => Ok(body.literal(known)),
                    },
                    |body| match op {
                        BinaryOp::LogicalAnd => Ok(body.literal(known)),
                        _ => body.value(*right),
                    },
                )?
            }
            ExprKind::Binary { op, left, right } => {
                let left_value = self.value(*left)?;
                let right_value = self.right_operand(*op, *right)?;
                let types = (ast.expr(*left).ty, ast.expr(*right).ty);
                self.operation(*op, (left_value, types.0), (right_value, types.1))?
            }
            ExprKind::Step {
                target,
                down,
                postfix,
            } => {
                let place = self.place(*target)?;
                let before = self.load_place(place, expr.ty)?;
                let one = self.literal(Literal::one(expr.ty.scalar().unwrap_or(Scalar::Int)));
                let op = if *down {
                    BinaryOp::Subtract
                } else {
                    BinaryOp::Add
                };
                let one_type = Type::Scalar(expr.ty.scalar().unwrap_or(Scalar::Int));
                let after = self.operation(op, (before, expr.ty), (one, one_type))?;
                self.store(place, after)?;
                if *postfix { before } else { after }
            }
            ExprKind::Assign { op, target, value } => {
                let place = self.place(*target)?;
                let value = match op {
                    None => self.value(*value)?,
                    Some(op) => {
                        let right = self.right_operand(*op, *value)?;
                        let right_type = ast.expr(*value).ty;
                        let before = self.load_place(place, expr.ty)?;
                        self.operation(*op, (before, expr.ty), (right, right_type))?
                    }
                };
                self.store(place, value)?;
                value
            }
            ExprKind::Select {
                condition,
                accept,
                reject,
            } => {
                let condition = self.value(*condition)?;
                let cost = ast.expr(*accept).cost.max(ast.expr(*reject).cost);
                if cost <= CHEAP && matches!(expr.ty, Type::Scalar(_) | Type::Vector(..)) {
                    let accept = self.value(*accept)?;
                    let reject = self.value(*reject)?;
                    self.add(Expression::Select {
                        condition,
                        accept,
                        reject,
                    })
                } else if expr.ty == Type::Void {
                    return Err("a choice between nothing".into());
                } else {
                    self.choose(
                        condition,
                        expr.ty,
                        |body| body.value(*accept),
                        |body| body.value(*reject),
                    )?
                }
            }
            ExprKind::Comma { first, second } => {
                self.evaluate(*first)?;
                return self.evaluate(*second);
            }
            ExprKind::Construct(arguments) => self.construct(expr.ty, arguments)?,
            ExprKind::Call {
                function,
                arguments,
            } => return self.call(*function, arguments),
            ExprKind::Builtin { builtin, arguments } => {
                self.builtin(*builtin, arguments, expr.ty)?
            }
        };
        Ok(Some(value))
    }

    /// Evaluates only one of two values.
    fn choose(
        &mut self,
        condition: Value,
        ty: Type,
        accept: impl FnOnce(&mut Self) -> Result<Value, String>,
        reject: impl FnOnce(&mut Self) -> Result<Value, String>,
    ) -> Result<Value, String> {
        let pointer = self.variable(ty)?;
        let (accept, ()) = self.collect(|body| {
            let value = accept(body)?;
            body.push(Statement::Store { pointer, value });
            Ok(())
        })?;
        let (reject, ()) = self.collect(|body| {
            let value = reject(body)?;
            body.push(Statement::Store { pointer, value });
            Ok(())
        })?;
        self.push(Statement::If {
            condition,
            accept,
            reject,
        });
        Ok(self.load(pointer))
    }

    pub(super) fn binary(&mut self, op: BinaryOperator, left: Value, right: Value) -> Value {
        self.add(Expression::Binary { op, left, right })
    }

    fn unary(&mut self, op: UnaryOp, expr: Value, ty: Type) -> Value {
        let op = match op {
            // naga negates only scalars and vectors.
            UnaryOp::Negate if ty.is_matrix() => {
                let factor = self.float(-1.0);
                return self.binary(BinaryOperator::Multiply, expr, factor);
            }
            UnaryOp::Negate if ty.scalar() == Some(Scalar::Uint) => {
                let zero = self.uint(0);
                let zero = self.splat(zero, ty);
                return self.binary(BinaryOperator::Subtract, zero, expr);
            }
            UnaryOp::Negate => UnaryOperator::Negate,
            UnaryOp::Not => UnaryOperator::LogicalNot,
            UnaryOp::BitNot => UnaryOperator::BitwiseNot,
        };
        self.add(Expression::Unary { op, expr })
    }

    /// Evaluates what stands to the right of an operator. naga refuses constants there that
    /// divide by zero or shift too far. GLSL does not, so those have to look like variables.
    fn right_operand(&mut self, op: BinaryOp, id: ExprId) -> Result<Value, String> {
        let ast = self.builder.ast;
        let ty = ast.expr(id).ty;
        let value = self.value(id)?;
        let refused = |literal: &Literal| match op {
            BinaryOp::Divide | BinaryOp::Remainder => literal.index() == Some(0),
            BinaryOp::ShiftLeft | BinaryOp::ShiftRight => {
                literal.index().is_none_or(|distance| distance > 31)
            }
            _ => false,
        };
        let integers = matches!(ty, Type::Scalar(_) | Type::Vector(..))
            && matches!(ty.scalar(), Some(Scalar::Int | Scalar::Uint));
        if integers
            && let Some(literals) = self.builder.evaluate(id, &self.values)
            && literals.iter().any(refused)
        {
            let pointer = self.spill(value, ty)?;
            return Ok(self.load(pointer));
        }
        Ok(value)
    }

    /// Applies an operator with two sides.
    fn operation(
        &mut self,
        op: BinaryOp,
        (left, left_type): (Value, Type),
        (right, right_type): (Value, Type),
    ) -> Result<Value, String> {
        match op {
            BinaryOp::Equal | BinaryOp::NotEqual => {
                if self.builder.ast.types.layout(left_type, false).size > 4 * MOST_COMPARED {
                    return Err("a comparison of too large values".into());
                }
                let equal = self.equal(left, right, left_type)?;
                return Ok(match op {
                    BinaryOp::Equal => equal,
                    _ => self.unary(UnaryOp::Not, equal, Type::BOOL),
                });
            }
            BinaryOp::ShiftLeft | BinaryOp::ShiftRight => {
                let right = self.convert(right, right_type, Scalar::Uint);
                let right = if right_type.is_vector() {
                    right
                } else {
                    self.splat(right, left_type)
                };
                return Ok(self.binary(naga_operator(op), left, right));
            }
            _ => {}
        }
        let (columns, rows) = match (left_type, right_type) {
            (Type::Matrix { columns, rows }, _) | (_, Type::Matrix { columns, rows }) => {
                (columns, rows)
            }
            _ => {
                let left = if right_type.is_vector() && !left_type.is_vector() {
                    self.splat(left, right_type)
                } else {
                    left
                };
                let right = if left_type.is_vector() && !right_type.is_vector() {
                    self.splat(right, left_type)
                } else {
                    right
                };
                return Ok(self.binary(naga_operator(op), left, right));
            }
        };
        // naga knows products, and sums of two matrices. All else goes by column.
        let both = left_type.is_matrix() && right_type.is_matrix();
        if op == BinaryOp::Multiply || both && matches!(op, BinaryOp::Add | BinaryOp::Subtract) {
            return Ok(self.binary(naga_operator(op), left, right));
        }
        let column = Type::Vector(Scalar::Float, rows);
        let mut sides = [(left, left_type), (right, right_type)];
        for side in &mut sides {
            if !side.1.is_matrix() {
                side.0 = self.splat(side.0, column);
            }
        }
        let mut parts = Vec::with_capacity(columns.into());
        for index in 0..columns.into() {
            let [left, right] = sides.map(|(value, ty)| {
                if ty.is_matrix() {
                    self.part(value, index)
                } else {
                    value
                }
            });
            parts.push(self.binary(naga_operator(op), left, right));
        }
        self.compose(Type::Matrix { columns, rows }, parts)
    }

    /// Whether two values of any type are the same as a whole.
    fn equal(&mut self, left: Value, right: Value, ty: Type) -> Result<Value, String> {
        let ast = self.builder.ast;
        let parts: Vec<Type> = match ty {
            Type::Scalar(_) => return Ok(self.binary(BinaryOperator::Equal, left, right)),
            Type::Vector(..) => {
                let argument = self.binary(BinaryOperator::Equal, left, right);
                let fun = naga::RelationalFunction::All;
                return Ok(self.add(Expression::Relational { fun, argument }));
            }
            Type::Matrix { columns, rows } => {
                vec![Type::Vector(Scalar::Float, rows); columns.into()]
            }
            Type::Array(index) => {
                let (element, length) = ast.types.array(index);
                vec![element; length as usize]
            }
            Type::Struct(index) => ast
                .types
                .structure(index)
                .fields
                .iter()
                .map(|field| field.ty)
                .collect(),
            Type::Void | Type::Sampler(_) => return Err("a comparison of samplers".into()),
        };
        let mut result = None;
        for (index, ty) in (0..).zip(parts) {
            let left = self.part(left, index);
            let right = self.part(right, index);
            let equal = self.equal(left, right, ty)?;
            result = Some(match result {
                Some(before) => self.binary(BinaryOperator::LogicalAnd, before, equal),
                None => equal,
            });
        }
        result.ok_or("a comparison of nothing".into())
    }

    /// Changes the kind of the numbers in a scalar or vector.
    pub(super) fn convert(&mut self, value: Value, from: Type, to: Scalar) -> Value {
        if from.scalar() == Some(to) {
            return value;
        }
        if let Expression::Literal(literal) = self.function.expressions[value] {
            let literal = match literal {
                naga::Literal::F32(value) => Literal::Float(value),
                naga::Literal::I32(value) => Literal::Int(value),
                naga::Literal::U32(value) => Literal::Uint(value),
                naga::Literal::Bool(value) => Literal::Bool(value),
                _ => return value,
            };
            return self.literal(literal.convert(to));
        }
        self.add(Expression::As {
            expr: value,
            target: naga_scalar(to),
        })
    }

    fn construct(&mut self, ty: Type, arguments: &[ExprId]) -> Result<Value, String> {
        let ast = self.builder.ast;
        let mut values = Vec::with_capacity(arguments.len());
        for &argument in arguments {
            values.push((self.value(argument)?, ast.expr(argument).ty));
        }
        let Some(scalar) = ty.scalar() else {
            return self.compose(ty, values.into_iter().map(|(value, _)| value).collect());
        };
        match (ty, &values[..]) {
            (Type::Matrix { columns, rows }, &[(value, from)]) if from.is_matrix() => {
                return self.resize_matrix(value, from, columns, rows);
            }
            (Type::Matrix { columns, rows }, &[(value, from)]) if from.components() == 1 => {
                let value = self.convert(value, from, scalar);
                return self.diagonal(value, columns, rows);
            }
            (_, &[(value, from)]) if from.components() == 1 => {
                let value = self.convert(value, from, scalar);
                return Ok(self.splat(value, ty));
            }
            _ => {}
        }
        // Take matrices apart, and leave out what is too much.
        let mut parts: Vec<(Value, u8)> = Vec::new();
        let mut missing = ty.components();
        for (value, from) in values {
            let pieces = match from {
                Type::Matrix { columns, rows } => {
                    let column = Type::Vector(Scalar::Float, rows);
                    (0..columns.into())
                        .map(|index| (self.part(value, index), column))
                        .collect()
                }
                _ => vec![(value, from)],
            };
            for (mut value, from) in pieces {
                let size = from.components().min(missing);
                if size == 0 {
                    break;
                }
                if size < from.components() {
                    value = self.first(value, size);
                }
                parts.push((self.convert(value, from, scalar), size));
                missing -= size;
            }
        }
        if let Type::Matrix { columns, rows } = ty {
            return self.compose_matrix(parts, columns, rows);
        }
        match parts[..] {
            [(value, _)] => Ok(value),
            _ => self.compose(ty, parts.into_iter().map(|(value, _)| value).collect()),
        }
    }

    /// Builds a matrix from scalars and vectors that may begin and end anywhere in its columns.
    fn compose_matrix(
        &mut self,
        parts: Vec<(Value, u8)>,
        columns: u8,
        rows: u8,
    ) -> Result<Value, String> {
        let result = Type::Matrix { columns, rows };
        if parts.iter().all(|(_, size)| *size == rows) {
            return self.compose(result, parts.into_iter().map(|(value, _)| value).collect());
        }
        let mut scalars = Vec::new();
        for (value, size) in parts {
            match size {
                1 => scalars.push(value),
                _ => scalars.extend((0..size.into()).map(|index| self.part(value, index))),
            }
        }
        let mut built = Vec::with_capacity(columns.into());
        for column in scalars.chunks(rows.into()) {
            built.push(self.compose(Type::Vector(Scalar::Float, rows), column.to_vec())?);
        }
        self.compose(result, built)
    }

    /// Makes a matrix with one value on its diagonal and zero elsewhere.
    fn diagonal(&mut self, value: Value, columns: u8, rows: u8) -> Result<Value, String> {
        let zero = self.float(0.0);
        let mut built = Vec::with_capacity(columns.into());
        for column in 0..columns {
            let cells = (0..rows)
                .map(|row| if row == column { value } else { zero })
                .collect();
            built.push(self.compose(Type::Vector(Scalar::Float, rows), cells)?);
        }
        self.compose(Type::Matrix { columns, rows }, built)
    }

    /// Cuts a matrix or fills it up with parts of the identity matrix.
    fn resize_matrix(
        &mut self,
        matrix: Value,
        from: Type,
        columns: u8,
        rows: u8,
    ) -> Result<Value, String> {
        let Type::Matrix {
            columns: old_columns,
            rows: old_rows,
        } = from
        else {
            return Err("a matrix that is none".into());
        };
        if (old_columns, old_rows) == (columns, rows) {
            return Ok(matrix);
        }
        let mut built = Vec::with_capacity(columns.into());
        for column in 0..columns {
            let mut cells = Vec::new();
            let mut row = 0;
            if column < old_columns {
                let mut part = self.part(matrix, column.into());
                if rows < old_rows {
                    part = self.first(part, rows);
                }
                cells.push(part);
                row = old_rows;
            }
            for row in row..rows {
                cells.push(self.float(if row == column { 1.0 } else { 0.0 }));
            }
            built.push(match cells[..] {
                [whole] => whole,
                _ => self.compose(Type::Vector(Scalar::Float, rows), cells)?,
            });
        }
        self.compose(Type::Matrix { columns, rows }, built)
    }

    /// Calls a function of the shader.
    fn call(&mut self, id: FunctionId, arguments: &[ExprId]) -> Result<Option<Value>, String> {
        let ast = self.builder.ast;
        let function = ast.function(id);
        let mut values = Vec::with_capacity(arguments.len());
        let mut samplers = Vec::new();
        // The parameters that the function writes to, and where their values go.
        let mut results = Vec::new();
        for (&argument, direction) in arguments.iter().zip(&function.parameters) {
            let ty = ast.expr(argument).ty;
            if ast.types.sampler_count(ty) > 0 {
                samplers.push(self.sampler(argument)?);
            }
            if !ast.types.has_data(ty) {
                continue;
            }
            if *direction == Direction::In {
                values.push(self.value(argument)?);
                continue;
            }
            let place = self.place(argument)?;
            let pointer = self.variable(ty)?;
            let value = match direction {
                Direction::InOut => self.load_place(place, ty)?,
                _ => self.zero(ty)?,
            };
            self.push(Statement::Store { pointer, value });
            values.push(pointer);
            results.push((place, pointer, ty));
        }
        let result = self.call_with(id, &values, &samplers, &mut Vec::new())?;
        for (place, pointer, ty) in results {
            let value = self.load_place(super::place::Place::Memory(pointer), ty)?;
            self.store(place, value)?;
        }
        Ok(result)
    }

    /// Calls the copy of a function for its samplers, once it is clear which ones those are.
    fn call_with(
        &mut self,
        id: FunctionId,
        arguments: &[Value],
        samplers: &[SamplerRef],
        slots: &mut Vec<u32>,
    ) -> Result<Option<Value>, String> {
        let ty = self.builder.ast.function(id).result;
        if let Some((sampler, others)) = samplers.split_first() {
            return self.with_sampler(sampler, ty, &mut |body, slot| {
                slots.push(slot);
                let result = body.call_with(id, arguments, others, slots);
                slots.pop();
                result
            });
        }
        // What this function has so far counts for the functions that this call builds.
        let pending = self.function.expressions.len();
        self.builder.expressions += pending;
        let function = self.builder.function(id, slots.clone())?;
        self.builder.expressions -= pending;
        let result = (ty != Type::Void).then(|| self.add(Expression::CallResult(function)));
        self.push(Statement::Call {
            function,
            arguments: arguments.to_vec(),
            result,
        });
        Ok(result)
    }
}
