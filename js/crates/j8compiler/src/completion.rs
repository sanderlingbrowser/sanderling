//! The completion value of a script or eval: which expression statements assign it and which statements reset it.

use rustc_hash::FxHashSet as HashSet;

use oxc_ast::ast::Statement;
use oxc_span::GetSpan;

#[derive(Default)]
pub(crate) struct Rewriter {
    is_set: bool,
    breakable: bool,
    pub(crate) assign: HashSet<u32>,
    pub(crate) reset: HashSet<u32>,
}

impl Rewriter {
    pub(crate) fn process<'a>(&mut self, stmts: impl DoubleEndedIterator<Item = &'a Statement<'a>>) {
        for s in stmts.rev() {
            if !self.breakable && self.is_set {
                break;
            }
            self.visit(s);
        }
    }

    fn breakable(&mut self, f: impl FnOnce(&mut Self)) {
        let saved = core::mem::replace(&mut self.breakable, true);
        f(self);
        self.breakable = saved;
    }

    fn visit(&mut self, s: &Statement<'_>) {
        let start = s.span().start;
        match s {
            Statement::ExpressionStatement(_) => {
                if !self.is_set {
                    self.assign.insert(start);
                    self.is_set = true;
                }
            }
            Statement::BlockStatement(b) => self.process(b.body.iter()),
            Statement::IfStatement(i) => {
                let after = self.is_set;
                self.visit(&i.consequent);
                let in_then = self.is_set;
                self.is_set = after;
                if let Some(a) = &i.alternate {
                    self.visit(a);
                }
                if !(in_then && self.is_set) {
                    self.reset.insert(start);
                }
                self.is_set = true;
            }
            Statement::WhileStatement(_) | Statement::DoWhileStatement(_) | Statement::ForStatement(_) | Statement::ForInStatement(_) | Statement::ForOfStatement(_) => {
                let body = match s {
                    Statement::WhileStatement(w) => &w.body,
                    Statement::DoWhileStatement(w) => &w.body,
                    Statement::ForStatement(f) => &f.body,
                    Statement::ForInStatement(f) => &f.body,
                    Statement::ForOfStatement(f) => &f.body,
                    _ => unreachable!("a loop"),
                };
                self.breakable(|r| r.visit(body));
                self.reset.insert(start);
                self.is_set = true;
            }
            Statement::SwitchStatement(sw) => {
                self.breakable(|r| {
                    for c in sw.cases.iter().rev() {
                        r.process(c.consequent.iter());
                    }
                });
                self.reset.insert(start);
                self.is_set = true;
            }
            Statement::TryStatement(t) => {
                let after = self.is_set;
                self.process(t.block.body.iter());
                let in_try = self.is_set;
                if let Some(h) = &t.handler {
                    self.is_set = after;
                    self.process(h.body.body.iter());
                }
                if !(in_try && self.is_set) {
                    self.reset.insert(start);
                }
                self.is_set = true;
            }
            Statement::WithStatement(w) => {
                self.visit(&w.body);
                if !self.is_set {
                    self.reset.insert(start);
                }
                self.is_set = true;
            }
            Statement::LabeledStatement(l) => self.breakable(|r| r.visit(&l.body)),
            Statement::BreakStatement(_) | Statement::ContinueStatement(_) => self.is_set = false,
            _ => {}
        }
    }
}
