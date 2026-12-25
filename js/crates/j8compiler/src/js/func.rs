//! Functions: the prologue, the body, returning, and suspending generators and async functions.

use alloc::sync::Arc;

use j8bytecode::{CatchPrediction, Constant, ContextVariable, Op, Runtime, ScopeInfo, ScopeType, VariableMode, VariableRole};
use j8framework::Error;
use oxc_ast::ast::{BindingIdentifier, BindingPattern, Expression, FormalParameters, Function as AstFunction};
use oxc_span::{GetSpan, Span};

use super::{COMPLETION_RETURN, Compiler, Control, Exit, Frame, Place, RESUME_NEXT, RESUME_RETURN, RESUME_THROW};
use crate::emit::{Label, Reg};
use crate::eval::EvalCaller;
use crate::flavor::{Body, Flavor, Kind};
use crate::scope::{Decl, DeclKind, Decls, Hidden, Key, THIS};

impl<'a> Compiler<'a, '_> {
    /// Compiles a function, or leaves it for its first call.
    pub(super) fn function(
        &mut self,
        name: &str,
        flavor: Flavor,
        this: Option<Key>,
        self_name: Option<&'a BindingIdentifier<'a>>,
        params: Option<&'a FormalParameters<'a>>,
        body: Body<'a>,
    ) -> Result<u32, Error> {
        match params.filter(|p| self.can_compile_later(flavor, p, &body)) {
            Some(p) if core::mem::take(&mut self.at_once) => {
                let again = self.stub(name, flavor, this, self_name, p, body);
                let index = self.function_now(name, flavor, this, self_name, params, body)?;
                self.unit[index as usize].deferred = Some(again);
                Ok(index)
            }
            Some(p) => self.defer(name, flavor, this, self_name, p, body),
            None => {
                self.at_once = false;
                self.function_now(name, flavor, this, self_name, params, body)
            }
        }
    }

    #[expect(clippy::too_many_lines, reason = "function prologue follows V8's GenerateBytecodeBody step by step")]
    pub(super) fn function_now(
        &mut self,
        name: &str,
        flavor: Flavor,
        this: Option<Key>,
        self_name: Option<&'a BindingIdentifier<'a>>,
        params: Option<&'a FormalParameters<'a>>,
        body: Body<'a>,
    ) -> Result<u32, Error> {
        let count = params.map_or(0, |p| p.items.len());
        let n = u16::try_from(count).map_err(|_| self.unsupported(params.map_or(Span::default(), |p| p.span), "more than 65535 parameters"))?;
        let index = self.open_function();
        let length = u16::try_from(params.map_or(0, |p| p.items.iter().take_while(|i| i.initializer.is_none()).count())).unwrap_or(u16::MAX);
        let strict = flavor.strict || self.class_depth > 0 || self.frames.last().is_some_and(|f| f.strict);
        let simple_params = params.is_some_and(|p| p.rest.is_none() && p.items.iter().all(|i| i.initializer.is_none() && matches!(i.pattern, BindingPattern::BindingIdentifier(_))));
        let next_home = self.next_home.take();
        let source = self.next_source.take();
        let home = if flavor.kind == Kind::Arrow { self.frames.last().and_then(|f| f.home) } else { next_home };
        let eval_caller = match flavor.kind {
            Kind::Arrow => self.eval_caller(),
            Kind::Constructor { derived: true } => EvalCaller::Derived,
            Kind::Initializer { .. } => EvalCaller::Initializer,
            _ if home.is_some() => EvalCaller::Method,
            _ => EvalCaller::Function,
        };
        let mut f = Frame::new(index, name, flavor, n, strict, self.long);
        f.default_constructor = matches!(body, Body::DefaultConstructor { .. });
        f.length = length;
        f.home = home;
        f.eval_caller = eval_caller;
        f.async_generator = flavor.generator && flavor.asynchronous;
        f.simple_params = simple_params;
        self.frames.push(f);
        if flavor.generator || flavor.asynchronous {
            // A resumed generator finds its generator object where new.target would be.
            let g = self.temp();
            self.e().wide(Op::LoadNewTarget, g, 0);
            self.frame().generator = Some(g);
            let count = params.and_then(|p| self.tables.suspends.get(&p.span.start)).copied().unwrap_or(0);
            if count > 0 {
                let (table, k) = self.e().jump_table(count, 0);
                self.op_n(Op::GeneratorSwitch, Reg(0), g, k);
                self.frame().resume_table = Some(table);
            }
        }
        let stmts = match body {
            Body::Statements(s) => s,
            _ => &[],
        };
        let sloppy_eval = params.is_some_and(|p| !strict && self.tables.eval_fns.get(&p.span.start) == Some(&true));
        self.frame().sloppy_eval = sloppy_eval;
        let mut decls = Decls::function(this, self_name, params, stmts, !strict, None);
        if simple_params && !strict && decls.0.iter().any(|d| matches!(d.kind, DeclKind::Arguments) && self.tables.used.contains(&d.key)) {
            for d in &decls.0 {
                if let DeclKind::Param(_) = d.kind {
                    self.tables.captured.insert(d.key);
                }
            }
        }
        let can_eval = this.is_some_and(|key| self.tables.eval_this.contains(&key));
        let derived = flavor.kind == (Kind::Constructor { derived: true });
        let super_in_arrow = derived
            && params.is_some_and(|p| {
                let text = &self.src.text[p.span.start as usize..];
                let body = stmts.last().map_or(0, |st| st.span().end as usize).saturating_sub(p.span.start as usize);
                let text = &text[..body.min(text.len())];
                text.contains("=>") && text.contains("super")
            });
        if derived {
            for d in decls.0.iter().filter(|d| matches!(d.kind, DeclKind::NewTarget | DeclKind::This)) {
                self.tables.used.insert(d.key);
                if super_in_arrow || can_eval {
                    self.tables.captured.insert(d.key);
                }
            }
        }
        let mut eval_bindings = Vec::new();
        if can_eval && let Some(home) = home {
            eval_bindings.push((Hidden::EVAL_HOME, Some(home)));
        }
        if derived && can_eval {
            let info = self.classes.last().expect("a derived constructor's class");
            eval_bindings.push((Hidden::EVAL_BRAND, info.brand.then_some(info.brands[0])));
            eval_bindings.push((Hidden::EVAL_FIELDS, info.fields.then_some(Hidden::FIELDS)));
        }
        for (index, &(name, _)) in eval_bindings.iter().enumerate() {
            self.add_eval_binding(&mut decls, this.expect("method has a this binding"), name, index);
        }
        if derived && (super_in_arrow || can_eval) {
            self.add_eval_binding(&mut decls, this.expect("constructor has a this binding"), Hidden::THIS_FUNCTION, 3);
        }
        self.enter(&decls, ScopeType::FunctionScope)?;
        let t = self.temp();
        for (name, source) in eval_bindings {
            match source {
                Some(binding) => self.load(binding, t),
                None => self.undefined(t),
            }
            self.store(name, true, t);
        }
        self.release(t);
        if derived && (super_in_arrow || can_eval) {
            self.store(Hidden::THIS_FUNCTION, true, Reg::CALLEE);
        }
        if sloppy_eval && let Some(s) = self.frame().scope.as_mut() {
            s.has_extension = true;
        }
        if !strict {
            self.frame().var_level = Some(self.levels.len() - 1);
            self.frame().annexb = Decls::annexb_functions(stmts, params).iter().map(|f| f.span.start).collect();
        }
        if derived && let Some(t) = self.levels.last_mut().and_then(|l| Arc::make_mut(&mut l.names).get_mut(THIS)) {
            t.ready = Some(u32::MAX);
        }
        if flavor.kind == (Kind::Constructor { derived: false }) {
            let this = self.temp();
            self.load(THIS, this);
            self.instance_init(this);
            self.release(this);
        }
        let async_function = flavor.asynchronous && !flavor.generator;
        if let Some(p) = params
            && !async_function
        {
            self.frame().prologue = true;
            self.prologue(p)?;
            self.frame().prologue = false;
        }
        if flavor.generator {
            self.generator_object(Runtime::InlineCreateJSGeneratorObject);
        }
        if flavor.generator && !flavor.asynchronous {
            let g = self.frame().generator.expect("a generator register");
            let input = self.temp();
            self.yield_value(g, input);
            self.release(input);
            self.function_body(body)?;
        } else if flavor.generator {
            let g = self.frame().generator.expect("a generator register");
            self.try_finally(
                CatchPrediction::AsyncAwait,
                |c| {
                    c.try_catch(
                        CatchPrediction::AsyncAwait,
                        |c| {
                            let input = c.temp();
                            c.yield_value(g, input);
                            c.release(input);
                            c.function_body(body)
                        },
                        |c, ex| {
                            c.clear_pending_message();
                            let t = c.temp();
                            c.runtime_with(Runtime::InlineAsyncGeneratorReject, &[g, ex], t);
                            c.ret(t);
                            c.release(t);
                            Ok(())
                        },
                    )
                },
                |c, _| {
                    let t = c.temp();
                    c.runtime_with(Runtime::InlineGeneratorClose, &[g], t);
                    c.release(t);
                    Ok(())
                },
            )?;
        } else if flavor.asynchronous {
            self.generator_object(Runtime::InlineAsyncFunctionEnter);
            self.try_catch(
                CatchPrediction::AsyncAwait,
                |c| {
                    if let Some(p) = params {
                        c.frame().prologue = true;
                        c.prologue(p)?;
                        c.frame().prologue = false;
                    }
                    c.function_body(body)
                },
                |c, ex| {
                    c.reject_async_function(ex);
                    Ok(())
                },
            )?;
        } else {
            self.function_body(body)?;
        }
        self.levels.pop();
        self.close_function(source)
    }

    fn add_eval_binding(&mut self, decls: &mut Decls<'a>, this: Key, name: &'static str, index: usize) {
        // Keep synthetic names distinct from source declarations and from one another.
        let key = this | ((8 + u64::try_from(index).expect("a small binding index")) << 32);
        self.tables.captured.insert(key);
        decls.0.push(Decl { name, key, kind: DeclKind::Const, ready: None });
    }

    /// The pending message becomes the hole: the exception was caught.
    pub(super) fn clear_pending_message(&mut self) {
        let t = self.temp();
        self.hole(t);
        self.op(Op::SwapPendingMessage, t, t, Reg(0));
        self.release(t);
    }

    pub(super) fn reject_async_function(&mut self, ex: Reg) {
        let g = self.frame().generator.expect("a generator register");
        self.clear_pending_message();
        let t = self.temp();
        self.runtime_with(Runtime::InlineAsyncFunctionReject, &[g, ex], t);
        self.op(Op::Return, Reg(0), t, Reg(0));
        self.release(t);
    }

    fn function_body(&mut self, body: Body<'a>) -> Result<(), Error> {
        match body {
            Body::Statements(s) => self.statements(s)?,
            Body::Expression(e) => {
                self.at_statement(e.span().start);
                let v = self.temp();
                self.expr(e, v)?;
                self.ret(v);
                self.release(v);
            }
            Body::Fields { class, statik } => self.fields(class, statik)?,
            Body::DefaultConstructor { derived } => {
                if derived {
                    self.super_call_forward();
                }
            }
        }
        let v = self.temp();
        self.undefined(v);
        self.ret(v);
        self.release(v);
        Ok(())
    }

    fn prologue(&mut self, params: &'a FormalParameters<'a>) -> Result<(), Error> {
        if !self.frame().simple_params {
            let names: Vec<(&'a str, u16)> = params
                .items
                .iter()
                .enumerate()
                .filter_map(|(i, p)| match &p.pattern {
                    BindingPattern::BindingIdentifier(id) => Some((id.name.as_str(), u16::try_from(i).unwrap_or(u16::MAX))),
                    _ => None,
                })
                .collect();
            self.frame().param_names = names;
            if !self.strict_here() && self.tables.eval_fns.contains_key(&params.span.start) {
                // Sloppy eval in a default initializer declares vars outside the parameter bindings.
                let this = (self.frame().flavor.kind != Kind::Arrow).then_some(0);
                let variables = Decls::function(this, None, Some(params), &[], false, None)
                    .0
                    .into_iter()
                    .filter(|d| matches!(d.kind, DeclKind::Param(_) | DeclKind::Var | DeclKind::Arguments))
                    .map(|d| ContextVariable { name: d.name.into(), mode: VariableMode::Let, role: VariableRole::Local })
                    .collect();
                let scope = ScopeInfo { scope_type: Some(ScopeType::BlockScope), variables, has_extension: false };
                let index = self.constant(Constant::Scope(scope.into()));
                self.frame().eval_parameter_scope = Some(index);
            }
        }
        for (i, p) in (0u16..).zip(&params.items) {
            let reg = Reg::param(i);
            self.frame().param_dead_zone = i;
            if let Some(init) = &p.initializer {
                let mut skip = Label::default();
                self.branch_if(Op::JumpIfNotUndefined, reg, &mut skip);
                match &p.pattern {
                    BindingPattern::BindingIdentifier(id) => self.expr_named(init, id.name.as_str(), reg)?,
                    _ => self.expr(init, reg)?,
                }
                self.bind(&mut skip);
            }
            match &p.pattern {
                BindingPattern::BindingIdentifier(id) => {
                    let name = id.name.as_str();
                    if p.initializer.is_some() && !matches!(self.lookup(name).0, Place::Reg(r) if r == reg) {
                        self.store(name, true, reg);
                    }
                }
                pat => self.bind_pattern(pat, reg, true)?,
            }
        }
        self.frame().param_names.clear();
        if let Some(r) = &params.rest {
            let t = self.temp();
            self.e().wide(Op::NewRestParameter, t, 0);
            self.bind_pattern(&r.rest.argument, t, true)?;
            self.release(t);
        }
        self.frame().eval_parameter_scope = None;
        Ok(())
    }

    pub(super) fn exit_plan(&self, target: Option<(Option<&'a str>, bool)>) -> Exit {
        let f = self.frames.last().expect("inside a function");
        for (i, c) in f.controls.iter().enumerate().rev() {
            match c {
                Control::Finally(_) => return Exit::Finally(i),
                Control::Jump(j) => {
                    let hit = match target {
                        Some((Some(l), false)) => j.label == Some(l),
                        Some((Some(l), true)) => j.label == Some(l) && j.continuable,
                        Some((None, false)) => j.breakable,
                        Some((None, true)) => j.continuable,
                        None => false,
                    };
                    if hit {
                        return Exit::Jump(i);
                    }
                }
                Control::Handler | Control::Iterator(_) => {}
            }
        }
        Exit::Function
    }

    /// `return v`, through the enclosing `finally` blocks.
    pub(super) fn ret(&mut self, v: Reg) {
        match self.exit_plan(None) {
            Exit::Finally(i) => {
                let Control::Finally(fin) = &self.frame().controls[i] else { unreachable!("a finally") };
                let value = fin.value;
                self.mov(value, v);
                self.enter_finally(i, COMPLETION_RETURN);
            }
            _ => {
                self.leave_controls(0);
                self.ret_now(v);
            }
        }
    }

    /// Returns `v` from the function: resolves an async function's promise, `this` for a derived constructor.
    fn ret_now(&mut self, v: Reg) {
        let flavor = self.frame().flavor;
        if flavor.asynchronous {
            let g = self.frame().generator.expect("a generator register");
            let t = self.temp();
            if flavor.generator {
                let done = self.temp();
                self.boolean(done, true);
                self.runtime_with(Runtime::InlineAsyncGeneratorResolve, &[g, v, done], t);
            } else {
                self.runtime_with(Runtime::InlineAsyncFunctionResolve, &[g, v], t);
            }
            self.op(Op::Return, Reg(0), t, Reg(0));
            self.release(t);
            return;
        }
        if flavor.kind == (Kind::Constructor { derived: true }) {
            let mut this = Label::default();
            self.branch_if(Op::JumpIfUndefined, v, &mut this);
            self.op(Op::Return, Reg(0), v, Reg(0));
            self.bind(&mut this);
            let t = self.temp();
            self.load(THIS, t);
            self.op(Op::Return, Reg(0), t, Reg(0));
            self.release(t);
            return;
        }
        self.op(Op::Return, Reg(0), v, Reg(0));
    }

    /// `g = ` a new generator object for this function and its receiver.
    fn generator_object(&mut self, create: Runtime) {
        let g = self.frame().generator.expect("a generator register");
        self.runtime_with(create, &[Reg::CALLEE, Reg::THIS], g);
    }

    /// Suspends with `v` as the value given to the caller; `input = ` the value the generator is resumed with.
    fn suspend_point(&mut self, v: Reg, input: Reg) {
        if !self.e().reachable() {
            return;
        }
        let g = self.frame().generator.expect("a generator register");
        let id = self.frame().suspends;
        self.frame().suspends += 1;
        let live = u16::try_from(self.mark()).expect("fewer than 65536 registers");
        self.e().op3(Op::SuspendGenerator, v.0, g.0, live);
        let table = self.frame().resume_table.take().expect("the resume table");
        self.e().bind_case(&table, i32::try_from(id).unwrap_or(i32::MAX));
        self.frame().resume_table = Some(table);
        self.e().op3(Op::ResumeGenerator, input.0, g.0, live);
    }

    /// `d = ` the resume mode of the generator.
    fn resume_mode(&mut self, d: Reg) {
        let g = self.frame().generator.expect("a generator register");
        self.runtime_with(Runtime::InlineGeneratorGetResumeMode, &[g], d);
    }

    /// `d = await v`.
    pub(super) fn await_value(&mut self, v: Reg, d: Reg) {
        let g = self.frame().generator.expect("a generator register");
        let intrinsic = if self.frame().async_generator { Runtime::InlineAsyncGeneratorAwait } else { Runtime::InlineAsyncFunctionAwait };
        let t = self.temp();
        self.runtime_with(intrinsic, &[g, v], t);
        let input = self.temp();
        self.suspend_point(t, input);
        let mode = self.temp();
        self.resume_mode(mode);
        let mut next = Label::default();
        self.e().branch(Op::JumpIfEqImm, mode.0, Self::imm(RESUME_NEXT), &mut next);
        self.op(Op::ReThrow, Reg(0), input, Reg(0));
        self.bind(&mut next);
        self.mov(d, input);
        self.release(t);
    }

    /// `d = yield v`.
    pub(super) fn yield_value(&mut self, v: Reg, d: Reg) {
        let g = self.frame().generator.expect("a generator register");
        let asynchronous = self.frame().async_generator;
        let out = self.temp();
        if self.frame().suspends > 0 {
            if asynchronous {
                self.runtime_with(Runtime::InlineAsyncGeneratorYieldWithAwait, &[g, v], out);
            } else {
                self.runtime_with(Runtime::InlineGeneratorYieldResult, &[v, g], out);
            }
        } else {
            self.mov(out, v);
        }
        let input = self.temp();
        self.suspend_point(out, input);
        let mode = self.temp();
        self.resume_mode(mode);
        let cases = if asynchronous { 3 } else { 2 };
        let (table, k) = self.e().jump_table(cases, RESUME_NEXT);
        self.e().op3(Op::JumpTable, Self::imm(RESUME_NEXT), mode.0, k);
        if asynchronous {
            self.op(Op::ReThrow, Reg(0), input, Reg(0));
            self.e().bind_case(&table, RESUME_THROW);
        }
        self.op(Op::Throw, Reg(0), input, Reg(0));
        self.e().bind_case(&table, RESUME_RETURN);
        self.ret(input);
        self.e().bind_case(&table, RESUME_NEXT);
        self.mov(d, input);
        self.release(out);
    }

    /// `d = yield* operand`.
    pub(super) fn yield_star(&mut self, operand: &'a Expression<'a>, d: Reg) -> Result<(), Error> {
        let asynchronous = self.frame().async_generator;
        let g = self.frame().generator.expect("a generator register");
        let output = self.temp();
        let mode = self.temp();
        let iterator = self.temp();
        let input = self.temp();
        let next = self.temp();
        self.expr(operand, iterator)?;
        if asynchronous {
            let rec = self.async_iterate(iterator);
            self.mov(iterator, rec);
            self.mov(next, rec.offset(1));
            self.release(rec);
        } else {
            self.op(Op::GetIterator, iterator, iterator, Reg(0));
            self.get_named(next, iterator, "next");
        }
        self.undefined(input);
        self.int(mode, RESUME_NEXT);
        let header = self.e().loop_header();
        let mut after_switch = Label::default();
        let (table, k) = self.e().jump_table(2, RESUME_RETURN);
        self.e().op3(Op::JumpTable, Self::imm(RESUME_RETURN), mode.0, k);
        self.call_with(output, next, Some(iterator), &[input]);
        self.jump(&mut after_switch);
        self.e().bind_case(&table, RESUME_RETURN);
        let mut no_return = Label::default();
        self.call_iterator_method(iterator, "return", Some(input), output, &mut after_switch, &mut no_return);
        self.bind(&mut no_return);
        if asynchronous {
            self.await_value(input, input);
        }
        self.ret(input);
        self.e().bind_case(&table, RESUME_THROW);
        let mut no_throw = Label::default();
        self.call_iterator_method(iterator, "throw", Some(input), output, &mut after_switch, &mut no_throw);
        self.bind(&mut no_throw);
        let mut closed = Label::default();
        let mut called = Label::default();
        self.call_iterator_method(iterator, "return", None, output, &mut called, &mut closed);
        self.bind(&mut called);
        if asynchronous {
            self.await_value(output, output);
        }
        self.branch_if(Op::JumpIfReceiver, output, &mut closed);
        self.runtime_with(Runtime::ThrowIteratorResultNotAnObject, &[output], output);
        self.bind(&mut closed);
        self.runtime0(Runtime::ThrowThrowMethodMissing);
        self.bind(&mut after_switch);
        if asynchronous {
            self.await_value(output, output);
        }
        let mut check_if_done = Label::default();
        self.branch_if(Op::JumpIfReceiver, output, &mut check_if_done);
        self.runtime_with(Runtime::ThrowIteratorResultNotAnObject, &[output], output);
        self.bind(&mut check_if_done);
        let t = self.temp();
        self.get_named(t, output, "done");
        let mut exit = Label::default();
        self.branch_if(Op::JumpIfTrue, t, &mut exit);
        if asynchronous {
            self.get_named(t, output, "value");
            let done = self.temp();
            self.boolean(done, false);
            self.runtime_with(Runtime::InlineAsyncGeneratorResolve, &[g, t, done], t);
            self.release(done);
            self.suspend_point(t, input);
        } else {
            self.suspend_point(output, input);
        }
        self.resume_mode(mode);
        self.e().branch_back(Op::JumpLoop, 0, 0, header);
        self.bind(&mut exit);
        let value = self.temp();
        self.get_named(value, output, "value");
        let mut normal = Label::default();
        self.e().branch(Op::JumpIfNeImm, mode.0, Self::imm(RESUME_RETURN), &mut normal);
        self.ret(value);
        self.bind(&mut normal);
        self.mov(d, value);
        self.release(output);
        Ok(())
    }

    /// `out = iterator[name](arg)` and jumps to `called`, or jumps to `missing` when there is no such method.
    fn call_iterator_method(&mut self, iterator: Reg, name: &str, arg: Option<Reg>, out: Reg, called: &mut Label, missing: &mut Label) {
        let m = self.temp();
        self.get_named(m, iterator, name);
        self.branch_if(Op::JumpIfNullish, m, missing);
        self.call_with(out, m, Some(iterator), arg.as_slice());
        self.release(m);
        self.jump(called);
    }

    pub(super) fn function_declaration(&mut self, f: &'a AstFunction<'a>) -> Result<u32, Error> {
        self.plain_function(f, false, "")
    }

    pub(super) fn plain_function(&mut self, f: &'a AstFunction<'a>, self_name: bool, inferred: &str) -> Result<u32, Error> {
        let flavor = Flavor::from((f, Kind::Normal));
        let body = f.body.as_ref().ok_or_else(|| self.unsupported(f.span, "a function without a body"))?;
        let name = f.id.as_ref().map_or(inferred, |id| id.name.as_str());
        self.next_source = Some(f.span);
        self.function(name, flavor, Some(Decls::this_key(f.span)), if self_name { f.id.as_ref() } else { None }, Some(&f.params), Body::Statements(&body.statements))
    }

    pub(super) fn method(&mut self, name: &str, f: &'a AstFunction<'a>, kind: Kind) -> Result<u32, Error> {
        let flavor = Flavor::from((f, kind));
        let body = f.body.as_ref().ok_or_else(|| self.unsupported(f.span, "a method without a body"))?;
        self.function(name, flavor, Some(Decls::this_key(f.span)), None, Some(&f.params), Body::Statements(&body.statements))
    }
}
