//! Statements.

use super::Parser;
use super::lexer::Token;
use crate::ast::*;
use crate::types::Type;

impl Parser<'_> {
    /// Reads statements in braces.
    pub(super) fn block(&mut self) -> Result<Vec<Stmt>, String> {
        self.expect("{")?;
        let mut statements = Vec::new();
        while !self.eat("}") {
            self.statement(false, &mut statements)?;
        }
        Ok(statements)
    }

    /// Reads a statement that has a scope of its own, such as the body of a loop.
    fn body(&mut self) -> Result<Vec<Stmt>, String> {
        self.nested(|parser| {
            parser.scoped(|parser| {
                if parser.sees("{") {
                    return parser.block();
                }
                let mut statements = Vec::new();
                parser.statement(false, &mut statements)?;
                Ok(statements)
            })
        })
    }

    fn statement(&mut self, in_switch: bool, statements: &mut Vec<Stmt>) -> Result<(), String> {
        if self.sees("{") {
            let body = self.body()?;
            statements.push(Stmt::Block(body));
            return Ok(());
        }
        if self.eat(";") {
            return Ok(());
        }
        let Token::Word(word) = *self.peek() else {
            return self.simple(in_switch, statements);
        };
        let statement = match word {
            "if" => {
                self.position += 1;
                self.expect("(")?;
                let condition = self.condition()?;
                self.expect(")")?;
                let accept = self.body()?;
                let reject = if self.eat_word("else") {
                    self.body()?
                } else {
                    Vec::new()
                };
                Stmt::If {
                    condition,
                    accept,
                    reject,
                }
            }
            "switch" => {
                self.position += 1;
                self.nested(Self::switch)?
            }
            "for" => {
                self.position += 1;
                self.scoped(Self::for_loop)?
            }
            "while" => {
                self.position += 1;
                self.scoped(|parser| {
                    let mut statements = Vec::new();
                    parser.expect("(")?;
                    let condition = parser.loop_condition(&mut statements)?;
                    parser.expect(")")?;
                    let body = parser.body()?;
                    statements.push(Stmt::Loop {
                        condition: Some(condition),
                        condition_last: false,
                        step: None,
                        body,
                    });
                    Ok(Stmt::Block(statements))
                })?
            }
            "do" => {
                self.position += 1;
                let body = self.body()?;
                if !self.eat_word("while") {
                    return Err(self.unexpected("while"));
                }
                self.expect("(")?;
                let condition = self.condition()?;
                self.expect(")")?;
                self.expect(";")?;
                Stmt::Loop {
                    condition: Some(condition),
                    condition_last: true,
                    step: None,
                    body,
                }
            }
            "break" | "continue" | "discard" => {
                self.position += 1;
                self.expect(";")?;
                match word {
                    "break" => Stmt::Break,
                    "continue" => Stmt::Continue,
                    _ => Stmt::Discard,
                }
            }
            "return" => {
                self.position += 1;
                let value = if self.sees(";") {
                    None
                } else {
                    Some(self.expression()?)
                };
                self.expect(";")?;
                Stmt::Return(value)
            }
            _ => return self.simple(in_switch, statements),
        };
        statements.push(statement);
        Ok(())
    }

    /// Reads a declaration or expression with its semicolon.
    fn simple(&mut self, in_switch: bool, statements: &mut Vec<Stmt>) -> Result<(), String> {
        if self.sees_declaration() {
            self.local_declaration(in_switch, statements)?;
        } else {
            let expression = self.expression()?;
            statements.push(Stmt::Expr(expression));
        }
        self.expect(";")
    }

    fn condition(&mut self) -> Result<ExprId, String> {
        let condition = self.expression()?;
        if self.ast.expr(condition).ty != Type::BOOL {
            return Err(self.unexpected("a condition"));
        }
        Ok(condition)
    }

    /// Reads a condition that may declare a variable, which then goes before the loop.
    fn loop_condition(&mut self, statements: &mut Vec<Stmt>) -> Result<ExprId, String> {
        if !self.sees_declaration() {
            return self.condition();
        }
        self.local_declaration(false, statements)?;
        let Some(Stmt::Declare { local, init }) = statements.last_mut() else {
            return Err(self.unexpected("a variable"));
        };
        let (local, Some(value)) = (*local, init.take()) else {
            return Err(self.unexpected("a condition"));
        };
        let target = self.add(ExprKind::Local(local), Type::BOOL)?;
        self.assign(None, target, value)
    }

    fn for_loop(&mut self) -> Result<Stmt, String> {
        let mut statements = Vec::new();
        self.expect("(")?;
        if !self.eat(";") {
            self.simple(false, &mut statements)?;
        }
        let condition = if self.sees(";") {
            None
        } else {
            Some(self.loop_condition(&mut statements)?)
        };
        self.expect(";")?;
        let step = if self.sees(")") {
            None
        } else {
            Some(self.expression()?)
        };
        self.expect(")")?;
        let body = self.body()?;
        statements.push(Stmt::Loop {
            condition,
            condition_last: false,
            step,
            body,
        });
        Ok(Stmt::Block(statements))
    }

    fn switch(&mut self) -> Result<Stmt, String> {
        self.expect("(")?;
        let selector = self.expression()?;
        self.expect(")")?;
        self.expect("{")?;
        let cases = self.scoped(|parser| {
            let mut cases: Vec<Case> = Vec::new();
            while !parser.eat("}") {
                if parser.eat_word("default") {
                    parser.expect(":")?;
                    cases.push(Case {
                        label: None,
                        body: Vec::new(),
                    });
                } else if parser.eat_word("case") {
                    let label = parser.expression()?;
                    parser.expect(":")?;
                    let ExprKind::Literal(label) = parser.ast.expr(label).kind else {
                        return Err(parser.unexpected("a constant"));
                    };
                    cases.push(Case {
                        label: Some(label),
                        body: Vec::new(),
                    });
                } else {
                    let case = cases.last_mut().ok_or("a switch must begin with a case")?;
                    parser.statement(true, &mut case.body)?;
                }
            }
            Ok(cases)
        })?;
        Ok(Stmt::Switch { selector, cases })
    }
}
