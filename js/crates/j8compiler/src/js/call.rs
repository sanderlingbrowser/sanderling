//! Calls, `new`, `super(...)` and tagged templates.
//!
//! A call evaluates straight into its window: the callee in `w`, the receiver (or new.target) in `w + 1`, the arguments
//! from `w + 2`. The window is allocated last, so it is the topmost live registers when the call runs.

use j8bytecode::{Constant, NativeContextIndex, Op, Runtime, TemplateObject};
use j8framework::Error;
use oxc_ast::ast::{Argument, CallExpression, Expression, MemberExpression, NewExpression, TaggedTemplateExpression};
use oxc_span::{GetSpan, Span};

use super::expr::Element;
use super::{Compiler, Place};
use crate::emit::{Label, Reg};
use crate::scope::{Hidden, THIS};

/// How the arguments were laid out.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Spread {
    None,
    /// The last argument is spread.
    Last,
    /// A spread elsewhere: one array of all the arguments in `w + 2`.
    Array,
}

/// The fused form a call can take.
enum Fused<'a> {
    None,
    /// `call.named`: the receiver is in `w + 1`, the method is looked up by the call.
    Named(&'a str),
    /// `call.global`.
    Global(&'a str),
}

impl<'a> Compiler<'a, '_> {
    /// The number of argument registers: the arguments, or one array when a spread is not last.
    fn argument_count(&self, args: &'a [Argument<'a>], span: Span) -> Result<(u16, bool), Error> {
        let spread_at = args.iter().position(|a| matches!(a, Argument::SpreadElement(_)));
        if spread_at.is_some_and(|i| i + 1 != args.len()) {
            return Ok((1, true));
        }
        let n = u16::try_from(args.len()).map_err(|_| self.unsupported(span, "more than 65533 arguments"))?;
        Ok((n, spread_at.is_some()))
    }

    /// Evaluates the arguments into the window from `w + 2`.
    fn arguments(&mut self, args: &'a [Argument<'a>], w: Reg) -> Result<Spread, Error> {
        let spread_at = args.iter().position(|a| matches!(a, Argument::SpreadElement(_)));
        if spread_at.is_some_and(|i| i + 1 != args.len()) {
            self.spread_array(args.iter().map(Element::from), w.offset(2))?;
            return Ok(Spread::Array);
        }
        for (i, a) in (2u16..).zip(args) {
            let e = match a {
                Argument::SpreadElement(s) => &s.argument,
                a => a.as_expression().expect("the rest are expressions"),
            };
            self.expr(e, w.offset(i))?;
        }
        Ok(if spread_at.is_some() { Spread::Last } else { Spread::None })
    }

    /// Whether evaluating the arguments can have no observable effect: a fused call reads its callee only after
    /// them, which is right only then.
    fn inert_arguments(&self, args: &[Argument<'a>]) -> bool {
        args.iter().all(|a| match a {
            Argument::NumericLiteral(_) | Argument::StringLiteral(_) | Argument::BooleanLiteral(_) | Argument::NullLiteral(_) | Argument::BigIntLiteral(_) => true,
            Argument::Identifier(id) => self.register_of(id.name.as_str(), id.span.start).is_some(),
            _ => false,
        })
    }

    /// `d = c`.
    pub(super) fn call(&mut self, c: &'a CallExpression<'a>, d: Reg) -> Result<(), Error> {
        if let Expression::Super(_) = &c.callee {
            return self.super_call(c, d);
        }
        let (n, spread) = self.argument_count(&c.arguments, c.span)?;
        let w = self.temps(n + 2);
        let receiver = w.offset(1);
        let mut fused = Fused::None;
        let callee = c.callee.without_parentheses();
        let fusible = !c.optional && !spread && self.inert_arguments(&c.arguments);
        match callee {
            Expression::StaticMemberExpression(m) if fusible && !matches!(m.object, Expression::Super(_)) => {
                self.expr(&m.object, receiver)?;
                self.optional(m.optional, m.span, receiver)?;
                fused = Fused::Named(m.property.name.as_str());
            }
            Expression::Identifier(id)
                // The first instruction of a statement is placed at the statement, which is where only a bare name is called
                if fusible
                    && matches!(c.callee, Expression::Identifier(_))
                    && id.name != "eval"
                    && let Place::Global(g) = self.resolve_place(id.name.as_str())
                    && !matches!(g, "undefined" | "NaN" | "Infinity") =>
            {
                fused = Fused::Global(g);
            }
            callee => {
                self.at_once = matches!(callee, Expression::FunctionExpression(_) | Expression::ArrowFunctionExpression(_));
                self.callee(callee, w)?;
            }
        }
        if matches!(fused, Fused::None) {
            self.optional(c.optional, c.span, w)?;
        }
        let laid = self.arguments(&c.arguments, w)?;
        if !c.optional && laid == Spread::None && callee.is_specific_id("eval") {
            self.resolve_possibly_direct_eval(w, n, c.span);
        }
        let at = self.call_position(&c.callee);
        self.at_name(at);
        match (fused, laid) {
            (Fused::Named(name), _) => {
                let k = self.name(name);
                self.e().op3(Op::CallNamed, k, n, w.0);
                self.mov(d, w);
            }
            (Fused::Global(name), _) => {
                let k = self.name(name);
                self.e().op3(Op::CallGlobal, k, n, w.0);
                self.mov(d, w);
            }
            (Fused::None, Spread::Array) => self.reflect(NativeContextIndex::ReflectApply, &[w, receiver, w.offset(2)], d),
            (Fused::None, Spread::Last) => _ = self.e().op3(Op::CallSpread, d.0, n, w.0),
            (Fused::None, Spread::None) => self.call_window(d, w, n),
        }
        self.release(w);
        Ok(())
    }

    /// Evaluates a callee or tag into `w` and the `this` value of its reference into `w + 1` (undefined when it is a value).
    /// Parentheses keep the reference, so `(o.m)()` and `(o?.m)()` call with `o` as this; a comma, logical or
    /// assignment expression is a value.
    fn callee(&mut self, callee: &'a Expression<'a>, w: Reg) -> Result<(), Error> {
        let callee = callee.without_parentheses();
        let receiver = w.offset(1);
        if let Some(m) = callee.as_member_expression() {
            return self.member_callee(m, w);
        }
        match callee {
            Expression::ChainExpression(c) if let Some(m) = c.expression.as_member_expression() => {
                self.chains.push(Label::default());
                self.member_callee(m, w)?;
                let mut nullish = self.chains.pop().expect("this chain");
                let mut end = Label::default();
                self.jump(&mut end);
                self.bind(&mut nullish);
                self.undefined(w);
                self.undefined(receiver);
                self.bind(&mut end);
            }
            Expression::Identifier(id) if id.name != "eval" && matches!(self.resolve_place(id.name.as_str()), Place::Lookup(_)) => {
                // The name and the context to look it up from; the result is the callee and the receiver (the
                // `with` object or undefined).
                self.string(w, id.name.as_str());
                let ctx = self.context();
                self.mov(receiver, ctx);
                self.runtime(Runtime::LoadLookupSlotForCall, w, 2);
            }
            e => {
                self.expr(e, w)?;
                self.undefined(receiver);
            }
        }
        Ok(())
    }

    /// `callee` for a property reference.
    fn member_callee(&mut self, m: &'a MemberExpression<'a>, w: Reg) -> Result<(), Error> {
        let receiver = w.offset(1);
        match m {
            MemberExpression::StaticMemberExpression(m) if matches!(m.object, Expression::Super(_)) => {
                self.load(THIS, receiver);
                self.super_named_get(receiver, m.property.name.as_str(), w);
            }
            MemberExpression::ComputedMemberExpression(m) if matches!(m.object, Expression::Super(_)) => {
                self.load(THIS, receiver);
                let key = self.temp();
                self.expr(&m.expression, key)?;
                self.super_keyed_get(receiver, key, w);
                self.release(key);
            }
            MemberExpression::StaticMemberExpression(m) => {
                self.expr(&m.object, receiver)?;
                self.optional(m.optional, m.span, receiver)?;
                self.at(m.property.span.start);
                self.get_named(w, receiver, m.property.name.as_str());
            }
            MemberExpression::ComputedMemberExpression(m) => {
                self.expr(&m.object, receiver)?;
                self.optional(m.optional, m.span, receiver)?;
                let mark = self.mark();
                let key = self.value(&m.expression)?;
                self.at(m.expression.span().start);
                self.op(Op::GetKeyed, w, receiver, key);
                self.release_to(mark);
            }
            MemberExpression::PrivateFieldExpression(p) => {
                self.expr(&p.object, receiver)?;
                self.optional(p.optional, p.span, receiver)?;
                self.private_get(receiver, Hidden::private(self.alloc, &p.field), w);
            }
        }
        Ok(())
    }

    fn resolve_place(&self, name: &'a str) -> Place<'a> {
        self.lookup(name).0
    }

    /// The source position a call reports.
    fn call_position(&self, callee: &Expression<'_>) -> u32 {
        match callee {
            Expression::Identifier(id) => id.span.start,
            Expression::StaticMemberExpression(m) => m.property.span.start,
            Expression::PrivateFieldExpression(p) => p.field.span.start,
            e => self.arguments_start(e.span().end),
        }
    }

    /// `d = ` the native-context function `f` applied to the operands.
    fn reflect(&mut self, f: NativeContextIndex, operands: &[Reg], d: Reg) {
        let n = u16::try_from(operands.len()).expect("a handful of operands");
        let list = self.temps(n);
        for (i, &r) in (0u16..).zip(operands) {
            self.mov(list.offset(i), r);
        }
        self.e().op3(Op::CallJsRuntime, f as u16, n, list.0);
        self.mov(d, list);
        self.release(list);
    }

    /// `eval(...)` may be a direct eval: replaces the callee with what to call.
    fn resolve_possibly_direct_eval(&mut self, w: Reg, argc: u16, span: Span) {
        let list = self.temps(7);
        self.mov(list, w);
        if argc > 0 {
            self.mov(list.offset(1), w.offset(2));
        } else {
            self.undefined(list.offset(1));
        }
        self.mov(list.offset(2), Reg::CALLEE);
        let strict = self.strict_here();
        let caller = self.eval_caller();
        self.int(list.offset(3), caller.encode(strict));
        let parameter_scope = self.eval_parameter_scope().map_or(0, |index| i32::from(index) + 1);
        self.int(list.offset(4), parameter_scope);
        self.int(list.offset(5), i32::try_from(span.start).unwrap_or(i32::MAX));
        let ctx = self.context();
        self.mov(list.offset(6), ctx);
        self.runtime(Runtime::ResolvePossiblyDirectEval, list, 7);
        self.mov(w, list);
        self.release(list);
    }

    /// `d = new callee(args…)`.
    pub(super) fn new_expression(&mut self, e: &'a NewExpression<'a>, d: Reg) -> Result<(), Error> {
        let (n, _) = self.argument_count(&e.arguments, e.span)?;
        let w = self.temps(n + 2);
        self.expr(&e.callee, w)?;
        self.mov(w.offset(1), w);
        let laid = self.arguments(&e.arguments, w)?;
        self.at_name(e.span.start);
        match laid {
            Spread::Array => self.reflect(NativeContextIndex::ReflectConstruct, &[w, w.offset(2)], d),
            Spread::Last => _ = self.e().op3(Op::ConstructSpread, d.0, n, w.0),
            Spread::None => _ = self.e().op3(Op::Construct, d.0, n, w.0),
        }
        self.release(w);
        Ok(())
    }

    /// `d = super(args…)`.
    fn super_call(&mut self, c: &'a CallExpression<'a>, d: Reg) -> Result<(), Error> {
        if !self.in_derived_constructor() {
            return Err(self.unsupported(c.span, "super() outside a derived class constructor"));
        }
        let mark = self.mark();
        let (pair, new_target) = self.super_constructor();
        let instance = pair.offset(1);
        let mut done = Label::default();
        self.branch_if(Op::JumpIfTrue, pair, &mut done);
        let (n, _) = self.argument_count(&c.arguments, c.span)?;
        let w = self.temps(n + 2);
        let laid = self.arguments(&c.arguments, w)?;
        self.e().wide(Op::CheckSuperConstructor, instance, 0);
        match laid {
            Spread::Array => self.reflect(NativeContextIndex::ReflectConstruct, &[instance, w.offset(2), new_target], instance),
            Spread::Last | Spread::None => {
                self.mov(w, instance);
                self.mov(w.offset(1), new_target);
                let op = if laid == Spread::Last { Op::ConstructSpread } else { Op::Construct };
                self.e().op3(op, instance.0, n, w.0);
            }
        }
        self.bind(&mut done);
        self.bind_this(instance);
        self.mov(d, instance);
        self.release_to(mark);
        Ok(())
    }

    /// `d = tag\`…\``.
    pub(super) fn tagged_template(&mut self, t: &'a TaggedTemplateExpression<'a>, d: Reg) -> Result<(), Error> {
        let subs = &t.quasi.expressions;
        let argc = u16::try_from(subs.len() + 1).map_err(|_| self.unsupported(t.span, "too many substitutions"))?;
        let w = self.temps(argc + 2);
        self.callee(&t.tag, w)?;
        let mut cooked = Vec::new();
        let mut raw = Vec::new();
        for q in &t.quasi.quasis {
            cooked.push(q.value.cooked.and_then(|c| c.as_str().map(Into::into)));
            raw.push((&*q.value.raw).into());
        }
        let k = self.constant(Constant::Template(TemplateObject { cooked, raw }.into()));
        self.op_k(Op::GetTemplateObject, w.offset(2), k);
        for (i, e) in (3u16..).zip(subs) {
            self.expr(e, w.offset(i))?;
        }
        self.at(t.quasi.span.start);
        self.call_window(d, w, argc);
        self.release(w);
        Ok(())
    }
}
