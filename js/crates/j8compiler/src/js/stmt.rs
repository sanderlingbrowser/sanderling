//! Statements, control flow and the top level of scripts and modules.

use alloc::sync::Arc;

use j8bytecode::{CatchPrediction, Constant, Context, ContextVariable, EvalDeclaration, GlobalDeclaration, Op, Runtime, ScopeInfo, ScopeType, Table, VariableMode, VariableRole};
use j8framework::Error;
use oxc_ast::ast::{BindingPattern, BlockStatement, CatchClause, ForStatementInit, Program, Statement, SwitchStatement, TryStatement, VariableDeclaration, VariableDeclarationKind};
use oxc_span::{GetSpan, Span};

use super::{Binding, Bound, COMPLETION_NORMAL, COMPLETION_RETURN, COMPLETION_ROUTE, COMPLETION_THROW, Compiler, Control, DebugInfo, Exit, Finally, Frame, Jump, Level, Route};
use crate::completion::Rewriter;
use crate::emit::{Label, LoopHeader, Reg};
use crate::eval::EvalCaller;
use crate::flavor::Flavor;
use crate::layout::DEFAULT_BINDING;
use crate::names::Names;
use crate::scope::{Decl, DeclKind, Decls, Hidden, Suspect, THIS, Using};

impl<'a> Compiler<'a, '_> {
    #[expect(clippy::too_many_lines, reason = "follows V8's GenerateBytecodeBody for a script / eval scope step by step")]
    pub(super) fn script(&mut self, program: &'a Program<'a>, local: Option<&Decls<'a>>, strict: bool, direct_parameters: Option<&[ContextVariable]>, caller: EvalCaller) -> Result<(), Error> {
        let index = self.open_function();
        let eval = local.is_some();
        let direct = direct_parameters.is_some();
        let mut f = Frame::new(index, "", Flavor { strict, ..Flavor::default() }, 0, strict, self.long);
        f.home = caller.has_home().then_some(Hidden::EVAL_HOME);
        f.eval_caller = caller;
        f.eval = eval && direct;
        self.frames.push(f);
        if let Some(parameters) = direct_parameters.filter(|parameters| !parameters.is_empty() && !strict) {
            // Nested sloppy direct eval uses the same variable environment as its caller.
            let scope = ScopeInfo { scope_type: Some(ScopeType::BlockScope), variables: parameters.to_vec().into(), has_extension: false };
            let index = self.constant(Constant::Scope(scope.into()));
            self.frame().eval_parameter_scope = Some(index);
        }
        let completion = self.temp();
        self.frame().completion = Some(completion);
        let mut rw = Rewriter::default();
        rw.process(program.body.iter());
        self.completion_assign = rw.assign;
        self.completion_reset = rw.reset;
        if !(eval && direct) {
            if !eval {
                self.tables.captured.remove(Decls::PROGRAM_THIS);
            }
            self.enter(&Decls(Names::from([Decl { name: THIS, key: Decls::PROGRAM_THIS, kind: DeclKind::This, ready: None }]), Suspect::default()), ScopeType::ScriptScope)?;
        }
        let mut globals = Decls::default();
        if !(eval && strict) {
            globals.vars(&program.body);
            globals.lexical(&program.body);
            if let Some(parameters) = direct_parameters
                && let Some(conflict) = globals.0.iter().find(|d| matches!(d.kind, DeclKind::Var | DeclKind::Function(_)) && parameters.iter().any(|parameter| *parameter.name == *d.name))
            {
                return Err(Error::Syntax(format!("Identifier '{}' has already been declared", conflict.name), None));
            }
        }
        if !strict {
            let mut hoisted = Decls::annexb_functions(&program.body, None);
            if let Some(parameters) = direct_parameters {
                hoisted.retain(|f| f.id.as_ref().is_some_and(|id| !parameters.iter().any(|parameter| *parameter.name == *id.name.as_str())));
            }
            self.frame().annexb = hoisted.iter().map(|f| f.span.start).collect();
            globals.annexb_globals(&hoisted);
        }
        if eval {
            if let Some(d) = local {
                self.enter(d, ScopeType::EvalScope)?;
            }
            if !strict {
                for d in &globals.0 {
                    let check = match d.kind {
                        DeclKind::Var => EvalDeclaration::Var,
                        DeclKind::Function(_) => EvalDeclaration::Function,
                        _ => continue,
                    };
                    let args = self.temps(3);
                    self.string(args, d.name);
                    self.int(args.offset(1), check.into());
                    let ctx = self.context();
                    self.mov(args.offset(2), ctx);
                    self.runtime(Runtime::DeclareEvalVar, args, 3);
                    self.release(args);
                }
                for d in &globals.0 {
                    match d.kind {
                        DeclKind::Var => {
                            let args = self.temps(3);
                            self.string(args, d.name);
                            self.undefined(args.offset(1));
                            let ctx = self.context();
                            self.mov(args.offset(2), ctx);
                            self.runtime(Runtime::DeclareEvalVar, args, 3);
                            self.release(args);
                        }
                        DeclKind::Function(f) => {
                            let n = self.function_declaration(f)?;
                            let args = self.temps(3);
                            self.string(args, d.name);
                            self.closure(args.offset(1), n);
                            let ctx = self.context();
                            self.mov(args.offset(2), ctx);
                            self.runtime(Runtime::DeclareEvalFunction, args, 3);
                            self.release(args);
                        }
                        _ => {}
                    }
                }
            }
        } else {
            let mut declarations = Vec::new();
            let mut variables = Vec::new();
            let mut lexical = Names::default();
            for d in &globals.0 {
                match d.kind {
                    DeclKind::Var => declarations.push(GlobalDeclaration { name: d.name.into(), function: None }),
                    DeclKind::Function(f) => {
                        let n = self.function_declaration(f)?;
                        declarations.retain(|g: &GlobalDeclaration| *g.name != *d.name);
                        declarations.push(GlobalDeclaration { name: d.name.into(), function: Some(n) });
                    }
                    DeclKind::Let | DeclKind::Const => {
                        let slot = Context::MIN_SLOTS + u32::try_from(variables.len()).unwrap_or(u32::MAX);
                        let mode = if matches!(d.kind, DeclKind::Const) { VariableMode::Const } else { VariableMode::Let };
                        variables.push(ContextVariable { name: d.name.into(), mode, role: VariableRole::Local });
                        lexical.push(Bound {
                            name: self.lasting(d.name),
                            binding: Binding::Context(slot),
                            constant: matches!(d.kind, DeclKind::Const),
                            ready: d.ready.or(Some(u32::MAX)),
                            self_name: false,
                        });
                    }
                    _ => {}
                }
            }
            if !variables.is_empty() {
                self.frame().scope = Some(ScopeInfo { scope_type: Some(ScopeType::ScriptScope), variables: variables.into(), has_extension: false }.into());
            }
            let mark = self.mark();
            self.levels.push(Level { func: 0, names: Arc::new(lexical.finished()), context: None, scope: None, dynamic: false, mark, switch: false, locals: usize::MAX });
            if !declarations.is_empty() {
                let k = self.constant(Constant::Declarations(declarations));
                let args = self.temps(2);
                self.load_const(args, k);
                self.mov(args.offset(1), Reg::CALLEE);
                self.runtime(Runtime::DeclareGlobals, args, 2);
                self.release(args);
            }
        }
        for d in &program.directives {
            let k = self.string_const(d.expression.value);
            self.load_const(completion, k);
        }
        self.statements(&program.body)?;
        self.op(Op::Return, Reg(0), completion, Reg(0));
        self.levels.clear();
        self.close_function(None)?;
        Ok(())
    }

    pub(super) fn module_body(&mut self, program: &'a Program<'a>, suspends: u32, scope: ScopeInfo) -> Result<(), Error> {
        let asynchronous = suspends > 0;
        let index = self.open_function();
        let mut f = Frame::new(index, "", Flavor { strict: true, asynchronous, ..Flavor::default() }, 0, true, self.long);
        f.scope = Some(scope.into());
        self.frames.push(f);
        if asynchronous {
            let g = self.temp();
            self.e().wide(Op::LoadNewTarget, g, 0);
            self.frame().generator = Some(g);
            let (table, k) = self.e().jump_table(suspends, 0);
            self.op_n(Op::GeneratorSwitch, Reg(0), g, k);
            self.frame().resume_table = Some(table);
            self.runtime_with(Runtime::InlineAsyncFunctionEnter, &[Reg::CALLEE, Reg::THIS], g);
            self.try_catch(
                CatchPrediction::AsyncAwait,
                |c| {
                    c.module_statements(program)?;
                    let v = c.temp();
                    c.undefined(v);
                    c.ret(v);
                    c.release(v);
                    Ok(())
                },
                |c, ex| {
                    c.reject_async_function(ex);
                    Ok(())
                },
            )?;
        } else {
            self.module_statements(program)?;
            let v = self.temp();
            self.undefined(v);
            self.op(Op::Return, Reg(0), v, Reg(0));
        }
        self.levels.clear();
        self.close_function(None)?;
        Ok(())
    }

    fn module_statements(&mut self, program: &'a Program<'a>) -> Result<(), Error> {
        use oxc_ast::ast::{Declaration, ExportDefaultDeclarationKind};
        let v = self.temp();
        for s in &program.body {
            let (f, name, inferred) = match s {
                Statement::FunctionDeclaration(f) => (f, f.id.as_ref().map(|i| i.name.as_str()), ""),
                Statement::ExportDeclaration(e) => match &e.declaration {
                    Declaration::FunctionDeclaration(f) => (f, f.id.as_ref().map(|i| i.name.as_str()), ""),
                    _ => continue,
                },
                Statement::ExportDefaultDeclaration(e) => match &e.declaration {
                    ExportDefaultDeclarationKind::FunctionDeclaration(f) => (f, Some(f.id.as_ref().map_or(DEFAULT_BINDING, |i| i.name.as_str())), "default"),
                    _ => continue,
                },
                _ => continue,
            };
            let Some(name) = name else { continue };
            let n = self.plain_function(f, false, inferred)?;
            self.closure(v, n);
            self.store(name, true, v);
        }
        self.disposing(Using::in_list(&program.body), |c| c.module_items(program, v))?;
        self.release(v);
        Ok(())
    }

    /// What a module does, once its functions are there. `v` is for its use.
    fn module_items(&mut self, program: &'a Program<'a>, v: Reg) -> Result<(), Error> {
        use oxc_ast::ast::{Declaration, ExportDefaultDeclarationKind};
        for s in &program.body {
            match s {
                Statement::ImportDeclaration(_)
                | Statement::ExportAllDeclaration(_)
                | Statement::FunctionDeclaration(_)
                | Statement::ExportNamedDeclaration(_)
                | Statement::ExportFromDeclaration(_) => {}
                Statement::ExportDeclaration(e) => match &e.declaration {
                    Declaration::VariableDeclaration(d) => self.declaration(d)?,
                    Declaration::ClassDeclaration(c) => {
                        self.class(c, "", v)?;
                        if let Some(id) = &c.id {
                            self.store(id.name.as_str(), true, v);
                        }
                    }
                    Declaration::FunctionDeclaration(_) => {}
                    _ => return Err(self.unsupported(e.span, "declaration")),
                },
                Statement::ExportDefaultDeclaration(e) => match &e.declaration {
                    ExportDefaultDeclarationKind::FunctionDeclaration(_) => {}
                    ExportDefaultDeclarationKind::ClassDeclaration(c) => {
                        self.class(c, "default", v)?;
                        self.store(c.id.as_ref().map_or(DEFAULT_BINDING, |i| i.name.as_str()), true, v);
                    }
                    other => {
                        let e = other.as_expression().ok_or_else(|| self.unsupported(e.span, "default export"))?;
                        self.expr_named(e, "default", v)?;
                        self.store(DEFAULT_BINDING, true, v);
                    }
                },
                s => self.statement(s)?,
            }
        }
        Ok(())
    }

    pub(super) fn at_statement(&mut self, pos: u32) {
        let step = self.debug == DebugInfo::Record;
        self.e().at_statement(pos, step);
    }

    #[expect(clippy::too_many_lines, reason = "one arm per statement kind; splitting it would hurt readability")]
    pub(super) fn statement(&mut self, s: &'a Statement<'a>) -> Result<(), Error> {
        self.check_stack()?;
        self.at_statement(s.span().start);
        if let Some(c) = self.frame().completion
            && self.completion_reset.contains(&s.span().start)
        {
            self.undefined(c);
        }
        match s {
            Statement::ExpressionStatement(e) => match self.frame().completion.filter(|_| self.completion_assign.contains(&e.span.start)) {
                Some(c) => self.expr(&e.expression, c)?,
                None => self.effect(&e.expression)?,
            },
            Statement::VariableDeclaration(d) => self.declaration(d)?,
            Statement::FunctionDeclaration(f) => self.annexb_copy(f),
            Statement::EmptyStatement(_) => {}
            Statement::DebuggerStatement(_) => self.op(Op::Debugger, Reg(0), Reg(0), Reg(0)),
            Statement::ClassDeclaration(c) => {
                let v = self.temp();
                self.class(c, "", v)?;
                if let Some(id) = &c.id {
                    self.store(id.name.as_str(), true, v);
                }
                self.release(v);
            }
            Statement::BlockStatement(b) => self.block(b)?,
            Statement::ReturnStatement(r) if let Some(reg) = r.argument.as_ref().and_then(|e| self.in_register(e)).filter(|_| !self.frame().async_generator) => self.ret(reg),
            Statement::ReturnStatement(r) => {
                let v = self.temp();
                match &r.argument {
                    Some(e) => {
                        self.expr(e, v)?;
                        if self.frame().async_generator {
                            self.await_value(v, v);
                        }
                    }
                    None => self.undefined(v),
                }
                self.ret(v);
                self.release(v);
            }
            Statement::TryStatement(t) => self.try_statement(t)?,
            Statement::ThrowStatement(t) => {
                let v = self.temp();
                self.expr(&t.argument, v)?;
                self.at(t.span.start);
                self.op(Op::Throw, Reg(0), v, Reg(0));
                self.release(v);
            }
            Statement::IfStatement(i) => {
                let mut skip = Label::default();
                self.test(&i.test, false, &mut skip)?;
                self.clause(&i.consequent)?;
                if let Some(a) = &i.alternate {
                    let mut end = Label::default();
                    self.jump(&mut end);
                    self.bind(&mut skip);
                    self.clause(a)?;
                    self.bind(&mut end);
                } else {
                    self.bind(&mut skip);
                }
            }
            Statement::WhileStatement(w) => {
                let label = self.take_label();
                let header = self.e().loop_header();
                self.push_jump(label, true, true);
                let mut exit = Label::default();
                self.test(&w.test, false, &mut exit)?;
                self.statement(&w.body)?;
                self.loop_back(header);
                self.bind(&mut exit);
                self.pop_jump();
            }
            Statement::DoWhileStatement(w) => {
                let label = self.take_label();
                let header = self.e().loop_header();
                self.push_jump(label, true, true);
                self.statement(&w.body)?;
                self.bind_continues();
                let mut exit = Label::default();
                self.test(&w.test, false, &mut exit)?;
                self.e().branch_back(Op::JumpLoop, 0, 0, header);
                self.bind(&mut exit);
                self.pop_jump();
            }
            Statement::ForStatement(f) => {
                let label = self.take_label();
                let init_text = match &f.init {
                    Some(ForStatementInit::VariableDeclaration(d)) => {
                        let inits: Vec<&str> = d.declarations.iter().filter_map(|v| v.init.as_ref()).map(|e| &self.src.text[e.span().start as usize..e.span().end as usize]).collect();
                        Some(self.alloc.alloc_str(&inits.join(" ")))
                    }
                    _ => None,
                };
                self.for_init_text = init_text.map(|t| t as &str);
                let decls = Decls::for_init(f.init.as_ref());
                self.enter(&decls, ScopeType::BlockScope)?;
                self.for_init_text = None;
                self.disposing(Using::in_init(f.init.as_ref()), |c| c.for_loop(f, label))?;
                self.leave();
            }
            Statement::WithStatement(w) => {
                let object = self.temp();
                self.expr(&w.object, object)?;
                self.op(Op::ToObject, object, object, Reg(0));
                let k = self.constant(Constant::Scope(ScopeInfo { scope_type: Some(ScopeType::WithScope), variables: Table::default(), has_extension: false }.into()));
                let mark = self.mark();
                let ctx = self.temp();
                let parent = self.context();
                self.mov(ctx, parent);
                self.op_n(Op::NewWithContext, ctx, object, k);
                let func = self.frames.len() - 1;
                self.levels.push(Level { func, names: Arc::default(), context: Some(ctx), scope: None, dynamic: true, mark, switch: false, locals: usize::MAX });
                self.statement(&w.body)?;
                self.leave();
                self.release(object);
            }
            Statement::LabeledStatement(l) => {
                let name = l.label.name.as_str();
                if matches!(
                    l.body,
                    Statement::WhileStatement(_)
                        | Statement::DoWhileStatement(_)
                        | Statement::ForStatement(_)
                        | Statement::ForOfStatement(_)
                        | Statement::ForInStatement(_)
                        | Statement::SwitchStatement(_)
                ) {
                    self.frame().label = Some(name);
                    self.statement(&l.body)?;
                } else {
                    self.push_jump(Some(name), false, false);
                    self.statement(&l.body)?;
                    self.pop_jump();
                }
            }
            Statement::BreakStatement(b) => self.exit(b.span, b.label.as_ref().map(|l| l.name.as_str()), false)?,
            Statement::ContinueStatement(c) => self.exit(c.span, c.label.as_ref().map(|l| l.name.as_str()), true)?,
            Statement::SwitchStatement(sw) => self.switch(sw)?,
            Statement::ForOfStatement(f) => self.for_of(f)?,
            Statement::ForInStatement(f) => self.for_in(f)?,
            s => return Err(self.unsupported(s.span(), "statement")),
        }
        Ok(())
    }

    pub(super) fn declaration(&mut self, d: &'a VariableDeclaration<'a>) -> Result<(), Error> {
        let v = self.temp();
        for decl in &d.declarations {
            let BindingPattern::BindingIdentifier(id) = &decl.id else {
                let init = decl.init.as_ref().ok_or_else(|| self.unsupported(decl.span, "a destructuring declaration without an initializer"))?;
                if let Some(values) = Self::array_parts(init)
                    && let Some(names) = self.plain_names(&decl.id)
                    && values.len() >= names.len()
                {
                    self.bind_parts(&decl.id, &names, &values)?;
                    continue;
                }
                self.expr(init, v)?;
                self.bind_pattern(&decl.id, v, true)?;
                continue;
            };
            match (&decl.init, d.kind) {
                (Some(e), _) => self.expr_named(e, id.name.as_str(), v)?,
                (None, VariableDeclarationKind::Let) => self.undefined(v),
                (None, _) => continue,
            }
            self.dispose_later(d.kind, v);
            self.store_dead(id.name.as_str(), true, 0, v);
        }
        self.release(v);
        Ok(())
    }

    /// `for (init; test; update) body`, inside the scope of `init`.
    fn for_loop(&mut self, f: &'a oxc_ast::ast::ForStatement<'a>, label: Option<&'a str>) -> Result<(), Error> {
        match &f.init {
            Some(ForStatementInit::VariableDeclaration(d)) => self.declaration(d)?,
            Some(init) => self.effect(init.as_expression().expect("a for-init is a declaration or an expression"))?,
            None => {}
        }
        if let Some((i, limit)) = self.counter(f) {
            return self.counted_loop(f, label, i, limit);
        }
        let header = self.e().loop_header();
        self.push_jump(label, true, true);
        let mut exit = Label::default();
        if let Some(t) = &f.test {
            self.test(t, false, &mut exit)?;
        }
        self.statement(&f.body)?;
        self.bind_continues();
        self.renew_context();
        if let Some(u) = &f.update {
            self.effect(u)?;
        }
        self.e().branch_back(Op::JumpLoop, 0, 0, header);
        self.bind(&mut exit);
        self.pop_jump();
        Ok(())
    }

    fn switch(&mut self, sw: &'a SwitchStatement<'a>) -> Result<(), Error> {
        let label = self.take_label();
        let d = self.temp();
        self.expr(&sw.discriminant, d)?;
        self.scoped(&Decls::block(sw.cases.iter().map(|c| c.consequent.as_slice())), |c| {
            c.levels.last_mut().expect("the switch scope").switch = true;
            let mut entries: Vec<Option<Label>> = Vec::with_capacity(sw.cases.len());
            for case in &sw.cases {
                if let Some(t) = &case.test {
                    let v = c.temp();
                    c.expr(t, v)?;
                    let mut l = Label::default();
                    c.e().branch(Op::JumpIfEq, v.0, d.0, &mut l);
                    c.release(v);
                    entries.push(Some(l));
                } else {
                    entries.push(None);
                }
            }
            let mut fallback = Label::default();
            c.jump(&mut fallback);
            c.push_jump(label, true, false);
            let mut has_default = false;
            for (case, entry) in sw.cases.iter().zip(entries) {
                match entry {
                    Some(mut l) => c.bind(&mut l),
                    None => {
                        has_default = true;
                        c.bind(&mut fallback);
                    }
                }
                c.statements(&case.consequent)?;
            }
            if !has_default {
                c.bind(&mut fallback);
            }
            c.pop_jump();
            Ok(())
        })?;
        self.release(d);
        Ok(())
    }

    fn clause(&mut self, s: &'a Statement<'a>) -> Result<(), Error> {
        if matches!(s, Statement::FunctionDeclaration(_)) {
            let one = core::slice::from_ref(s);
            self.scoped(&Decls::block([one]), |c| c.statements(one))
        } else {
            self.statement(s)
        }
    }

    pub(super) fn block(&mut self, b: &'a BlockStatement<'a>) -> Result<(), Error> {
        self.scoped(&Decls::block([b.body.as_slice()]), |c| c.statements(&b.body))
    }

    // ---- jumps ----

    pub(super) fn push_jump(&mut self, label: Option<&'a str>, breakable: bool, continuable: bool) {
        self.frame().controls.push(Control::Jump(Jump { label, breakable, continuable, breaks: Label::default(), continues: Label::default() }));
    }

    /// `for (let i = <number>; i < n; i++)` where nothing else assigns `i` and `i` lives in a register: `i` is always a
    /// number, so `i++; i < n` is `loopinc`. `n` is a number literal or a register variable (read after the body,
    /// as the test would).
    fn counter(&self, f: &'a oxc_ast::ast::ForStatement<'a>) -> Option<(Reg, Option<Reg>)> {
        use oxc_ast::ast::{BinaryOperator, Expression, SimpleAssignmentTarget, UpdateOperator};
        let Some(ForStatementInit::VariableDeclaration(d)) = &f.init else { return None };
        let [decl] = d.declarations.as_slice() else { return None };
        let BindingPattern::BindingIdentifier(id) = &decl.id else { return None };
        if d.kind != VariableDeclarationKind::Let || !matches!(decl.init, Some(Expression::NumericLiteral(_))) || !self.tables.written_once.contains(&id.span.start) {
            return None;
        }
        let Some(Expression::UpdateExpression(u)) = &f.update else { return None };
        let SimpleAssignmentTarget::AssignmentTargetIdentifier(target) = &u.argument else { return None };
        let Some(Expression::BinaryExpression(b)) = &f.test else { return None };
        let Expression::Identifier(left) = &b.left else { return None };
        if u.operator != UpdateOperator::Increment || b.operator != BinaryOperator::LessThan || target.name != id.name || left.name != id.name {
            return None;
        }
        let i = self.register_of(id.name.as_str(), b.span.start)?;
        let limit = match &b.right {
            Expression::NumericLiteral(_) => None,
            Expression::Identifier(n) if n.name != id.name => Some(self.register_of(n.name.as_str(), b.span.start)?),
            _ => return None,
        };
        Some((i, limit))
    }

    /// The body of a `for` loop `counter` matched: `jnlt i, n, exit; body: …; loopinc i, n, body`.
    fn counted_loop(&mut self, f: &'a oxc_ast::ast::ForStatement<'a>, label: Option<&'a str>, i: Reg, limit: Option<Reg>) -> Result<(), Error> {
        use oxc_ast::ast::Expression;
        let (Some(Expression::BinaryExpression(b)), Some(u)) = (&f.test, &f.update) else { unreachable!("a counter loop has a test and an update") };
        self.push_jump(label, true, true);
        let n = match limit {
            Some(n) => n,
            None => {
                let t = self.temp();
                self.expr(&b.right, t)?;
                t
            }
        };
        let mut exit = Label::default();
        self.at(b.span.start);
        self.e().branch(Op::JumpIfNotLt, i.0, n.0, &mut exit);
        let header = self.e().loop_header();
        self.statement(&f.body)?;
        self.bind_continues();
        self.at(u.span().start);
        self.e().branch_back(Op::LoopInc, i.0, n.0, header);
        self.bind(&mut exit);
        if limit.is_none() {
            self.release(n);
        }
        self.pop_jump();
        Ok(())
    }

    pub(super) fn bind_continues(&mut self) {
        let f = self.frame();
        let Some(Control::Jump(j)) = f.controls.iter_mut().rev().find(|c| matches!(c, Control::Jump(_))) else { unreachable!("a loop is the innermost jump target") };
        let mut l = core::mem::take(&mut j.continues);
        f.e.bind(&mut l);
    }

    pub(super) fn pop_jump(&mut self) {
        let Some(Control::Jump(mut j)) = self.frame().controls.pop() else { unreachable!("the innermost control is this jump target") };
        self.bind(&mut j.breaks);
    }

    pub(super) fn take_label(&mut self) -> Option<&'a str> {
        self.frame().label.take()
    }

    /// The `continue` point and the back edge of a loop.
    pub(super) fn loop_back(&mut self, header: LoopHeader) {
        self.bind_continues();
        self.e().branch_back(Op::JumpLoop, 0, 0, header);
    }

    /// Closes the iterators of the controls from `from` on, innermost first.
    pub(super) fn leave_controls(&mut self, from: usize) {
        let iters: Vec<Reg> = self.frame().controls[from..]
            .iter()
            .rev()
            .filter_map(|c| match c {
                Control::Iterator(i) => Some(*i),
                _ => None,
            })
            .collect();
        for iter in iters {
            self.iterator_close(iter);
        }
    }

    pub(super) fn enter_finally(&mut self, i: usize, token: i32) {
        let Control::Finally(fin) = &self.frame().controls[i] else { unreachable!("a finally") };
        let token_reg = fin.token;
        self.leave_controls(i + 1);
        self.int(token_reg, token);
        let f = self.frame();
        let Control::Finally(fin) = &mut f.controls[i] else { unreachable!("a finally") };
        let mut l = core::mem::take(&mut fin.entry);
        f.e.jump(&mut l);
        let Control::Finally(fin) = &mut f.controls[i] else { unreachable!("a finally") };
        fin.entry = l;
    }

    fn exit(&mut self, span: Span, label: Option<&'a str>, cont: bool) -> Result<(), Error> {
        match self.exit_plan(Some((label, cont))) {
            Exit::Jump(i) => {
                self.leave_controls(i + 1);
                let f = self.frame();
                let Control::Jump(j) = &mut f.controls[i] else { unreachable!("a jump target") };
                let mut l = core::mem::take(if cont { &mut j.continues } else { &mut j.breaks });
                f.e.jump(&mut l);
                let Control::Jump(j) = &mut f.controls[i] else { unreachable!("a jump target") };
                if cont {
                    j.continues = l;
                } else {
                    j.breaks = l;
                }
                Ok(())
            }
            Exit::Finally(i) => {
                let Control::Finally(fin) = &mut self.frame().controls[i] else { unreachable!("a finally") };
                let n = fin.routes.len();
                fin.routes.push(Route { span, label, cont });
                self.enter_finally(i, COMPLETION_ROUTE + i32::try_from(n).expect("fewer than 2^31 routes"));
                Ok(())
            }
            Exit::Function => Err(self.unsupported(span, "a jump with no target")),
        }
    }

    /// Runs `then` when the completion token in `reg` is `token`.
    fn on_completion(&mut self, reg: Reg, token: i32, then: impl FnOnce(&mut Self) -> Result<(), Error>) -> Result<(), Error> {
        let mut skip = Label::default();
        self.e().branch(Op::JumpIfNeImm, reg.0, Self::imm(token), &mut skip);
        then(self)?;
        self.bind(&mut skip);
        Ok(())
    }

    /// The register of the context enclosing the innermost scope.
    fn context_below_top(&self) -> Reg {
        let cur = self.frames.len() - 1;
        let f = self.frames.last().expect("inside a function");
        self.levels.iter().rev().skip(1).take_while(|l| l.func == cur).find_map(|l| l.context).unwrap_or(f.outer)
    }

    /// A fresh copy of the loop scope's context for the next iteration (`for (let …)`).
    fn renew_context(&mut self) {
        let Some(level) = self.levels.last() else { return };
        let (Some(ctx), Some(scope)) = (level.context, level.scope) else { return };
        let slots: Vec<u16> = level
            .names
            .iter()
            .filter_map(|n| match n.binding {
                Binding::Context(s) => Some(u16::try_from(s).expect("fewer than 65536 context slots")),
                _ => None,
            })
            .collect();
        let parent = self.context_below_top();
        let fresh = self.temp();
        let v = self.temp();
        self.op_n(Op::NewBlockContext, fresh, parent, scope);
        for s in slots {
            self.op_n(Op::LoadContext, v, ctx, s);
            self.op_n(Op::StoreContext, v, fresh, s);
        }
        self.mov(ctx, fresh);
        self.release(fresh);
    }

    // ---- exceptions ----

    fn try_statement(&mut self, t: &'a TryStatement<'a>) -> Result<(), Error> {
        let body = |s: &mut Self| match &t.handler {
            Some(c) => s.try_catch(CatchPrediction::Caught, |s| s.block(&t.block), |s, ex| s.catch_clause(c, ex)),
            None => s.block(&t.block),
        };
        match &t.finalizer {
            Some(f) => self.try_finally(CatchPrediction::Uncaught, body, |s, _| s.block(f)),
            None => body(self),
        }
    }

    /// `try body catch (ex) catch`: the handler writes the exception into the register `catch` receives.
    pub(super) fn try_catch(&mut self, prediction: CatchPrediction, body: impl FnOnce(&mut Self) -> Result<(), Error>, catch: impl FnOnce(&mut Self, Reg) -> Result<(), Error>) -> Result<(), Error> {
        let ex = self.temp();
        let h = self.e().new_handler(ex, prediction);
        self.e().try_start(h);
        self.frame().controls.push(Control::Handler);
        body(self)?;
        self.frame().controls.pop();
        self.e().try_end(h);
        let mut done = Label::default();
        self.jump(&mut done);
        self.e().handler_target(h);
        catch(self, ex)?;
        self.bind(&mut done);
        self.release(ex);
        Ok(())
    }

    /// `try body finally finalizer`: every way out of `body` goes through `finalizer` and then continues. `finalizer`
    /// receives the register of the completion's kind; its value is in the one after.
    pub(super) fn try_finally(
        &mut self,
        prediction: CatchPrediction,
        body: impl FnOnce(&mut Self) -> Result<(), Error>,
        finalizer: impl FnOnce(&mut Self, Reg) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let token = self.temps(2);
        let value = token.offset(1);
        self.frame().controls.push(Control::Finally(Finally { token, value, entry: Label::default(), routes: Vec::new() }));
        let h = self.e().new_handler(value, prediction);
        self.e().try_start(h);
        self.frame().controls.push(Control::Handler);
        body(self)?;
        self.frame().controls.pop();
        self.e().try_end(h);
        let mut fall = Label::default();
        self.int(token, COMPLETION_NORMAL);
        self.jump(&mut fall);
        self.e().handler_target(h);
        self.int(token, COMPLETION_THROW);
        self.bind(&mut fall);
        let Some(Control::Finally(mut f)) = self.frame().controls.pop() else { unreachable!("the innermost control is this finally") };
        self.bind(&mut f.entry);
        finalizer(self, token)?;
        self.on_completion(token, COMPLETION_THROW, |s| {
            s.op(Op::ReThrow, Reg(0), value, Reg(0));
            Ok(())
        })?;
        self.on_completion(token, COMPLETION_RETURN, |s| {
            s.ret(value);
            Ok(())
        })?;
        for (n, r) in (0i32..).zip(f.routes) {
            self.on_completion(token, COMPLETION_ROUTE + n, |s| s.exit(r.span, r.label, r.cont))?;
        }
        self.release(token);
        Ok(())
    }

    /// `body`, which has `using` declarations, and then disposes of their resources.
    pub(super) fn disposing(&mut self, using: Using, body: impl FnOnce(&mut Self) -> Result<(), Error>) -> Result<(), Error> {
        if using == Using::No {
            return body(self);
        }
        let stack = self.temp();
        self.runtime_with(Runtime::InitializeDisposableStack, &[], stack);
        let outer = self.frame().disposables.replace(stack);
        self.try_finally(
            CatchPrediction::Uncaught,
            |c| {
                body(c)?;
                c.frame().disposables = outer;
                Ok(())
            },
            |c, token| {
                c.on_completion(token, COMPLETION_THROW, |c| {
                    let t = c.temp();
                    c.runtime_with(Runtime::SuppressInDisposableStack, &[stack, token.offset(1)], t);
                    c.release(t);
                    Ok(())
                })?;
                c.dispose(stack, using == Using::Await)
            },
        )?;
        self.release(stack);
        Ok(())
    }

    fn dispose(&mut self, stack: Reg, waits: bool) -> Result<(), Error> {
        let t = self.temp();
        if waits {
            let header = self.e().loop_header();
            let mut done = Label::default();
            self.runtime_with(Runtime::DisposeDisposableStack, &[stack], t);
            self.branch_if(Op::JumpIfUndefined, t, &mut done);
            self.try_catch(
                CatchPrediction::Caught,
                |c| {
                    c.await_value(t, t);
                    Ok(())
                },
                |c, ex| {
                    c.clear_pending_message();
                    c.runtime_with(Runtime::SuppressInDisposableStack, &[stack, ex], t);
                    Ok(())
                },
            )?;
            self.e().branch_back(Op::JumpLoop, 0, 0, header);
            self.bind(&mut done);
        } else {
            self.runtime_with(Runtime::DisposeDisposableStack, &[stack], t);
        }
        self.runtime_with(Runtime::FinishDisposableStack, &[stack], t);
        self.release(t);
        Ok(())
    }

    /// The value in `v` is to be disposed of at the end of the block, if a declaration of this kind says so.
    pub(super) fn dispose_later(&mut self, kind: VariableDeclarationKind, v: Reg) {
        let add = match kind {
            VariableDeclarationKind::Using => Runtime::AddDisposableValue,
            VariableDeclarationKind::AwaitUsing => Runtime::AddAsyncDisposableValue,
            _ => return,
        };
        let stack = self.frame().disposables.expect("a block that disposes");
        self.runtime_with(add, &[stack, v], v);
    }

    fn catch_clause(&mut self, c: &'a CatchClause<'a>, ex: Reg) -> Result<(), Error> {
        let Some(p) = &c.param else {
            self.clear_pending_message();
            return self.block(&c.body);
        };
        let name = match &p.pattern {
            BindingPattern::BindingIdentifier(id) => id.name.as_str(),
            _ => Hidden::CATCH,
        };
        let func = self.frames.len() - 1;
        let mark = self.mark();
        let info =
            ScopeInfo { scope_type: Some(ScopeType::CatchScope), variables: vec![ContextVariable { name: name.into(), mode: VariableMode::Var, role: VariableRole::Local }].into(), has_extension: false };
        let k = self.constant(Constant::Scope(info.into()));
        let ctx = self.temp();
        let parent = self.context();
        self.mov(ctx, parent);
        self.op_n(Op::NewCatchContext, ctx, ex, k);
        self.clear_pending_message();
        let names = Names::from([Bound { name: self.lasting(name), binding: Binding::Context(Context::MIN_SLOTS), constant: false, ready: None, self_name: false }]);
        self.levels.push(Level { func, names: Arc::new(names), context: Some(ctx), scope: Some(k), dynamic: false, mark, switch: false, locals: usize::MAX });
        if matches!(p.pattern, BindingPattern::BindingIdentifier(_)) {
            self.block(&c.body)?;
        } else {
            self.scoped(&Decls::catch_param(c), |s| {
                let v = s.temp();
                s.load_at(Hidden::CATCH, c.span.start, v);
                s.bind_pattern(&p.pattern, v, true)?;
                s.release(v);
                s.block(&c.body)
            })?;
        }
        self.leave();
        Ok(())
    }
}
