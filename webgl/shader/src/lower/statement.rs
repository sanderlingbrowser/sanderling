//! Statements.

use naga::{Block, Expression, Statement, SwitchCase, SwitchValue};

use super::body::{Body, Local};
use crate::ast::*;
use crate::types::Type;

impl Body<'_, '_> {
    pub(super) fn statements(&mut self, statements: &[Stmt]) -> Result<(), String> {
        for statement in statements {
            // What follows a jump never runs.
            if self.ended {
                break;
            }
            self.statement(statement)?;
            self.builder.check_size(self.function.expressions.len())?;
        }
        Ok(())
    }

    fn statement(&mut self, statement: &Stmt) -> Result<(), String> {
        match statement {
            Stmt::Expr(id) => {
                if self.builder.ast.expr(*id).cost == COSTLY {
                    self.evaluate(*id)?;
                }
            }
            Stmt::Declare { local, init } => self.declare(*local, *init)?,
            // The parser has sorted out which name means which variable.
            Stmt::Block(body) => self.statements(body)?,
            Stmt::If {
                condition,
                accept,
                reject,
            } => {
                let condition = self.value(*condition)?;
                let (accept, accept_ends) = self.branch(accept)?;
                let (reject, reject_ends) = self.branch(reject)?;
                self.push(Statement::If {
                    condition,
                    accept,
                    reject,
                });
                self.ended = accept_ends && reject_ends;
            }
            Stmt::Switch { selector, cases } => self.switch(*selector, cases)?,
            Stmt::Loop {
                condition,
                condition_last,
                step,
                body,
            } => {
                let outer = std::mem::replace(&mut self.repeats, true);
                self.repeat(*condition, *condition_last, *step, body)?;
                self.repeats = outer;
            }
            Stmt::Break => self.jump(Statement::Break),
            Stmt::Continue => self.jump(Statement::Continue),
            Stmt::Discard => self.jump(Statement::Kill),
            Stmt::Return(value) => {
                let value = value.map(|value| self.value(value)).transpose()?;
                self.jump(Statement::Return { value });
            }
        }
        Ok(())
    }

    fn jump(&mut self, statement: Statement) {
        self.push(statement);
        self.ended = true;
    }

    /// Builds statements in a block of their own, and tells whether nothing can follow them.
    fn branch(&mut self, statements: &[Stmt]) -> Result<(Block, bool), String> {
        self.collect(|body| {
            body.statements(statements)?;
            Ok(body.ended)
        })
    }

    fn declare(&mut self, local: LocalId, init: Option<ExprId>) -> Result<(), String> {
        let index = local as usize;
        let source = &self.source[index];
        if let Some(init) = init
            && !source.written
            && !source.in_switch
        {
            self.values[index] = Some(init);
            let table = match source.ty {
                Type::Array(_) | Type::Struct(_) => self.builder.table(init, &self.values)?,
                _ => None,
            };
            if let Some(table) = table {
                self.locals[index] = Local::Pointer(self.global_variable(table));
                return Ok(());
            }
            if !source.indexed {
                self.locals[index] = Local::Value(self.value(init)?);
                return Ok(());
            }
        }
        let value = match init {
            Some(init) => Some(self.value(init)?),
            // Memory begins as zero, but may hold what an earlier round left.
            None if self.repeats || source.in_switch => Some(self.zero(source.ty)?),
            None => None,
        };
        let pointer = self.variable(source.ty)?;
        self.locals[index] = Local::Pointer(pointer);
        if let Some(value) = value {
            self.push(Statement::Store { pointer, value });
        }
        Ok(())
    }

    fn switch(&mut self, selector: ExprId, cases: &[Case]) -> Result<(), String> {
        let selector = self.value(selector)?;
        let mut built = Vec::with_capacity(cases.len() + 1);
        for case in cases {
            let value = match case.label {
                None => SwitchValue::Default,
                Some(Literal::Int(value)) => SwitchValue::I32(value),
                Some(Literal::Uint(value)) => SwitchValue::U32(value),
                Some(_) => return Err("a case that is not an integer".into()),
            };
            let (body, ended) = self.branch(&case.body)?;
            built.push(SwitchCase {
                value,
                body,
                fall_through: !ended,
            });
        }
        if cases.iter().all(|case| case.label.is_some()) {
            let value = SwitchValue::Default;
            built.push(SwitchCase {
                value,
                body: Block::new(),
                fall_through: false,
            });
        }
        if let Some(last) = built.last_mut() {
            last.fall_through = false;
        }
        self.push(Statement::Switch {
            selector,
            cases: built,
        });
        Ok(())
    }

    fn repeat(
        &mut self,
        condition: Option<ExprId>,
        condition_last: bool,
        step: Option<ExprId>,
        statements: &[Stmt],
    ) -> Result<(), String> {
        let (first, last) = if condition_last {
            (None, condition)
        } else {
            (condition, None)
        };
        let (body, (continuing, break_if)) = self.collect(|body| {
            if let Some(first) = first {
                let condition = body.value(first)?;
                let mut reject = Block::new();
                reject.push(Statement::Break, naga::Span::UNDEFINED);
                body.push(Statement::If {
                    condition,
                    accept: Block::new(),
                    reject,
                });
            }
            body.statements(statements)?;
            // This may use what the body has computed, but only if the body gets there.
            body.collect(|body| {
                if let Some(step) = step {
                    body.evaluate(step)?;
                }
                let Some(last) = last else { return Ok(None) };
                let expr = body.value(last)?;
                let op = naga::UnaryOperator::LogicalNot;
                Ok(Some(body.add(Expression::Unary { op, expr })))
            })
        })?;
        self.push(Statement::Loop {
            body,
            continuing,
            break_if,
        });
        Ok(())
    }
}
