//! Expressions. `expr(e, d)` may write `d` at any point, so `d` must be a register `e` cannot read: a temporary of the
//! caller's (or the completion register), never a variable's own register.

use j8bytecode::{Amid, ArrayBoilerplate, Constant, LiteralValue, ObjectBoilerplate, Op, Runtime};
use j8framework::{BinaryOp, Error, Numbers};
use oxc_ast::ast::{
    ArrayExpressionElement, ArrowFunctionBody, ArrowFunctionExpression, AssignmentExpression, AssignmentOperator, AssignmentTarget, BinaryExpression, BinaryOperator, ChainElement,
    ComputedMemberExpression, Expression, LogicalExpression, LogicalOperator, MemberExpression, MethodDefinitionKind, ObjectExpression, ObjectPropertyKind, PropertyKind, SimpleAssignmentTarget, StaticMemberExpression, TemplateElement, TemplateLiteral,
    UnaryOperator, UpdateExpression, UpdateOperator,
};
use oxc_span::{GetSpan, Span};
use rustc_hash::FxHashSet as HashSet;

use super::pattern::Target;
use super::{Compiler, Frame};
use crate::class_info::Private;
use crate::emit::{Label, Reg};
use crate::flavor::{Flavor, Kind};
use crate::scope::{Decls, Hidden, NEW_TARGET, THIS};

const DYNAMIC_IMPORT_ARGS: u16 = 3;
const IMPORT_PHASE_SOURCE: i32 = 0;
const IMPORT_PHASE_DEFER: i32 = 1;
const IMPORT_PHASE_EVALUATION: i32 = 2;
const REGEXP_FLAGS: [(char, u16); 9] = [('g', 1), ('i', 1 << 1), ('m', 1 << 2), ('y', 1 << 3), ('u', 1 << 4), ('s', 1 << 5), ('l', 1 << 6), ('d', 1 << 7), ('v', 1 << 8)];

/// Gives the element or property of the literal in the first register that has this number the value of the expression. The second register and the one after are temporary.
type Set<'s, 'a, C> = dyn Fn(&mut C, usize, &'a Expression<'a>, Reg, Reg) -> Result<(), Error> + 's;

/// What a binary operator compiles to.
#[derive(Clone, Copy)]
enum Binary {
    /// `d = a op b`.
    Op(Op),
    /// `d = a op imm16` when the right operand is a small integer literal.
    Imm(Op, Op),
    /// `a == b`, `a != b`.
    Loose { negate: bool },
    /// A relational or strict equality comparison: the value instruction and the branch instruction.
    Compare(Op, Op),
}

/// The element of an array literal or an argument list.
pub(super) enum Element<'a> {
    Value(&'a Expression<'a>),
    Spread(&'a Expression<'a>),
    Hole,
}

impl<'a> From<&'a ArrayExpressionElement<'a>> for Element<'a> {
    fn from(e: &'a ArrayExpressionElement<'a>) -> Self {
        match e {
            ArrayExpressionElement::SpreadElement(s) => Element::Spread(&s.argument),
            ArrayExpressionElement::Elision(_) => Element::Hole,
            e => Element::Value(e.as_expression().expect("the rest are expressions")),
        }
    }
}

impl<'a> From<&'a oxc_ast::ast::Argument<'a>> for Element<'a> {
    fn from(a: &'a oxc_ast::ast::Argument<'a>) -> Self {
        match a {
            oxc_ast::ast::Argument::SpreadElement(s) => Element::Spread(&s.argument),
            a => Element::Value(a.as_expression().expect("the rest are expressions")),
        }
    }
}

impl<'a> Compiler<'a, '_> {
    fn binary_op(op: BinaryOperator) -> Option<Binary> {
        Some(match op {
            BinaryOperator::Addition => Binary::Op(Op::Add),
            BinaryOperator::Subtraction => Binary::Op(Op::Sub),
            BinaryOperator::Multiplication => Binary::Op(Op::Mul),
            BinaryOperator::Division => Binary::Op(Op::Div),
            BinaryOperator::Remainder => Binary::Op(Op::Mod),
            BinaryOperator::Exponential => Binary::Op(Op::Exp),
            BinaryOperator::BitwiseAnd => Binary::Imm(Op::And, Op::AndImm),
            BinaryOperator::BitwiseOR => Binary::Imm(Op::Or, Op::OrImm),
            BinaryOperator::BitwiseXOR => Binary::Imm(Op::Xor, Op::XorImm),
            BinaryOperator::ShiftLeft => Binary::Imm(Op::Shl, Op::ShlImm),
            BinaryOperator::ShiftRight => Binary::Imm(Op::Sar, Op::SarImm),
            BinaryOperator::ShiftRightZeroFill => Binary::Imm(Op::Shr, Op::ShrImm),
            BinaryOperator::Equality => Binary::Loose { negate: false },
            BinaryOperator::Inequality => Binary::Loose { negate: true },
            BinaryOperator::StrictEquality => Binary::Compare(Op::Seq, Op::JumpIfEq),
            BinaryOperator::StrictInequality => Binary::Compare(Op::Sne, Op::JumpIfNe),
            BinaryOperator::LessThan => Binary::Compare(Op::Slt, Op::JumpIfLt),
            BinaryOperator::GreaterThan => Binary::Compare(Op::Sgt, Op::JumpIfGt),
            BinaryOperator::LessEqualThan => Binary::Compare(Op::Sle, Op::JumpIfLe),
            BinaryOperator::GreaterEqualThan => Binary::Compare(Op::Sge, Op::JumpIfGe),
            BinaryOperator::In => Binary::Op(Op::In),
            BinaryOperator::Instanceof => Binary::Op(Op::InstanceOf),
        })
    }

    /// The compound assignment operators that are binary operators.
    fn compound(op: AssignmentOperator) -> Option<BinaryOperator> {
        Some(match op {
            AssignmentOperator::Addition => BinaryOperator::Addition,
            AssignmentOperator::Subtraction => BinaryOperator::Subtraction,
            AssignmentOperator::Multiplication => BinaryOperator::Multiplication,
            AssignmentOperator::Division => BinaryOperator::Division,
            AssignmentOperator::Remainder => BinaryOperator::Remainder,
            AssignmentOperator::Exponential => BinaryOperator::Exponential,
            AssignmentOperator::ShiftLeft => BinaryOperator::ShiftLeft,
            AssignmentOperator::ShiftRight => BinaryOperator::ShiftRight,
            AssignmentOperator::ShiftRightZeroFill => BinaryOperator::ShiftRightZeroFill,
            AssignmentOperator::BitwiseOR => BinaryOperator::BitwiseOR,
            AssignmentOperator::BitwiseXOR => BinaryOperator::BitwiseXOR,
            AssignmentOperator::BitwiseAnd => BinaryOperator::BitwiseAnd,
            AssignmentOperator::Assign | AssignmentOperator::LogicalOr | AssignmentOperator::LogicalAnd | AssignmentOperator::LogicalNullish => return None,
        })
    }

    /// The jump of the opposite comparison, when it is the exact negation (not for relational ones and NaN).
    fn negated(branch: Op) -> Option<Op> {
        match branch {
            Op::JumpIfEq => Some(Op::JumpIfNe),
            Op::JumpIfNe => Some(Op::JumpIfEq),
            Op::JumpIfEqImm => Some(Op::JumpIfNeImm),
            Op::JumpIfNeImm => Some(Op::JumpIfEqImm),
            // `!(a < b)` is not `a >= b` (NaN): its own instruction
            Op::JumpIfLt => Some(Op::JumpIfNotLt),
            Op::JumpIfLe => Some(Op::JumpIfNotLe),
            Op::JumpIfGt => Some(Op::JumpIfNotGt),
            Op::JumpIfGe => Some(Op::JumpIfNotGe),
            Op::JumpIfLtImm => Some(Op::JumpIfNotLtImm),
            Op::JumpIfLeImm => Some(Op::JumpIfNotLeImm),
            Op::JumpIfGtImm => Some(Op::JumpIfNotGtImm),
            Op::JumpIfGeImm => Some(Op::JumpIfNotGeImm),
            _ => None,
        }
    }

    /// The `.ri` form of a compare-and-branch.
    fn with_imm(branch: Op) -> Op {
        match branch {
            Op::JumpIfEq => Op::JumpIfEqImm,
            Op::JumpIfNe => Op::JumpIfNeImm,
            Op::JumpIfLt => Op::JumpIfLtImm,
            Op::JumpIfLe => Op::JumpIfLeImm,
            Op::JumpIfGt => Op::JumpIfGtImm,
            _ => Op::JumpIfGeImm,
        }
    }

    pub(super) fn string_const(&mut self, s: oxc_str::JSStr<'_>) -> u32 {
        match s.as_str() {
            Some(t) => match j8framework::HiddenSurrogates::reveal(t).filter(|_| self.hidden) {
                Some(units) => self.constant(Constant::Utf16(units.into())),
                None => self.constant(Constant::String(t.into())),
            },
            None => self.constant(Constant::Utf16(s.encode_utf16().collect())),
        }
    }

    fn quasi(&mut self, q: &TemplateElement<'a>) -> Result<u32, Error> {
        let cooked = q.value.cooked.ok_or_else(|| self.unsupported(q.span, "a template with an invalid escape"))?;
        Ok(self.string_const(cooked))
    }

    fn template(&mut self, t: &'a TemplateLiteral<'a>, d: Reg) -> Result<(), Error> {
        /// The most parts that are put together at once.
        const PARTS: u16 = 16;
        let text = |q: &TemplateElement<'a>| q.value.cooked.is_none_or(|text| !text.is_empty());
        let first = t.quasis.first().expect("a template has a first quasi");
        if t.expressions.is_empty() {
            let k = self.quasi(first)?;
            self.load_const(d, k);
            return Ok(());
        }
        let all = t.expressions.len() + t.quasis.iter().filter(|q| text(q)).count();
        let base = self.temps(u16::try_from(all).unwrap_or(PARTS).min(PARTS));
        let mut n = 0;
        for (i, q) in t.quasis.iter().enumerate() {
            if let Some(e) = i.checked_sub(1).and_then(|i| t.expressions.get(i)) {
                if n == PARTS {
                    self.runtime(Runtime::JoinTemplate, base, n);
                    n = 1;
                }
                self.expr(e, base.offset(n))?;
                // The last one is asked for its text when all are put together.
                if i < t.expressions.len() {
                    self.op(Op::ToString, base.offset(n), base.offset(n), Reg(0));
                }
                n += 1;
            }
            if text(q) {
                if n == PARTS {
                    self.runtime(Runtime::JoinTemplate, base, n);
                    n = 1;
                }
                let k = self.quasi(q)?;
                self.load_const(base.offset(n), k);
                n += 1;
            }
        }
        self.runtime(Runtime::JoinTemplate, base, n);
        self.mov(d, base);
        self.release(base);
        Ok(())
    }

    fn literal_value(e: &Expression<'_>) -> Option<LiteralValue> {
        match e {
            Expression::NumericLiteral(n) => Some(LiteralValue::Number(n.value)),
            Expression::StringLiteral(s) => s.value.as_str().map(|v| LiteralValue::String(v.into())),
            Expression::BooleanLiteral(b) => Some(LiteralValue::Bool(b.value)),
            Expression::NullLiteral(_) => Some(LiteralValue::Null),
            _ => None,
        }
    }

    /// A number the immediate operand represents exactly, including its sign at zero.
    fn small_int(&self, e: &Expression<'_>) -> Option<i16> {
        let value = match e {
            Expression::NumericLiteral(n) => n.value,
            _ if self.debug == super::DebugInfo::Omit && let Expression::BinaryExpression(b) = e.without_parentheses() => Self::arithmetic_literal(b)?,
            _ => return None,
        };
        #[expect(clippy::cast_possible_truncation, reason = "checked to round-trip exactly")]
        let i = value as i16;
        (f64::from(i).to_bits() == value.to_bits()).then_some(i)
    }

    /// Whether no script can run while `e` is evaluated.
    fn is_quiet(e: &Expression<'_>) -> bool {
        match e.without_parentheses() {
            Expression::FunctionExpression(_) | Expression::ArrowFunctionExpression(_) | Expression::ThisExpression(_) => true,
            Expression::ObjectExpression(o) => o.properties.is_empty(),
            Expression::ArrayExpression(a) => a.elements.is_empty(),
            e => e.is_literal(),
        }
    }

    /// Whether evaluating `e` cannot assign a variable that lives in a register.
    pub(super) fn cannot_assign(e: &Expression<'_>) -> bool {
        match e {
            Expression::NumericLiteral(_)
            | Expression::StringLiteral(_)
            | Expression::BooleanLiteral(_)
            | Expression::NullLiteral(_)
            | Expression::BigIntLiteral(_)
            | Expression::Identifier(_)
            | Expression::ThisExpression(_) => true,
            Expression::ParenthesizedExpression(p) => Self::cannot_assign(&p.expression),
            Expression::UnaryExpression(u) => u.operator != UnaryOperator::Delete && Self::cannot_assign(&u.argument),
            Expression::BinaryExpression(b) => Self::cannot_assign(&b.left) && Self::cannot_assign(&b.right),
            Expression::LogicalExpression(l) => Self::cannot_assign(&l.left) && Self::cannot_assign(&l.right),
            Expression::ConditionalExpression(c) => Self::cannot_assign(&c.test) && Self::cannot_assign(&c.consequent) && Self::cannot_assign(&c.alternate),
            Expression::StaticMemberExpression(m) => Self::cannot_assign(&m.object),
            _ => false,
        }
    }

    /// The register a variable or `this` lives in, when reading it is just reading that register.
    pub(super) fn in_register(&self, e: &'a Expression<'a>) -> Option<Reg> {
        match e {
            Expression::Identifier(id) => self.register_of(id.name.as_str(), id.span.start),
            Expression::ThisExpression(t) => self.register_of(THIS, t.span.start),
            Expression::ParenthesizedExpression(p) => self.in_register(&p.expression),
            _ => None,
        }
    }

    /// A register holding the value of `e`: the variable's own register, or a new temporary.
    pub(super) fn value(&mut self, e: &'a Expression<'a>) -> Result<Reg, Error> {
        if let Some(r) = self.in_register(e) {
            return Ok(r);
        }
        let t = self.temp();
        self.expr(e, t)?;
        Ok(t)
    }

    /// `value(e)`, but a copy when evaluating `later` afterwards could assign the variable.
    fn value_before(&mut self, e: &'a Expression<'a>, later: &'a Expression<'a>) -> Result<Reg, Error> {
        if Self::cannot_assign(later)
            && let Some(r) = self.in_register(e)
        {
            return Ok(r);
        }
        let t = self.temp();
        self.expr(e, t)?;
        Ok(t)
    }

    /// Evaluates `e` for its effects.
    pub(super) fn effect(&mut self, e: &'a Expression<'a>) -> Result<(), Error> {
        if let Expression::AssignmentExpression(a) = e
            && self.assign_register(a)?
        {
            return Ok(());
        }
        if let Expression::AssignmentExpression(a) = e
            && let AssignmentTarget::ArrayAssignmentTarget(to) = &a.left
            && let Some(parts) = self.plain_targets(to, true)
            && let Some(values) = Self::array_parts(&a.right)
            && values.len() >= parts.len()
        {
            return self.assign_parts(to, &parts, &values);
        }
        let t = self.temp();
        match e {
            Expression::UpdateExpression(u) => self.update(u, true, t)?,
            Expression::ParenthesizedExpression(p) => {
                self.release(t);
                return self.effect(&p.expression);
            }
            _ => self.expr(e, t)?,
        }
        self.release(t);
        Ok(())
    }

    /// Jumps to `label` when `ToBoolean(e) == when`.
    pub(super) fn test(&mut self, e: &'a Expression<'a>, when: bool, label: &mut Label) -> Result<(), Error> {
        let mark = self.mark();
        match e {
            Expression::ParenthesizedExpression(p) => return self.test(&p.expression, when, label),
            Expression::UnaryExpression(u) if u.operator == UnaryOperator::LogicalNot => return self.test(&u.argument, !when, label),
            Expression::LogicalExpression(l) if l.operator != LogicalOperator::Coalesce => {
                let and = l.operator == LogicalOperator::And;
                if and == when {
                    let mut skip = Label::default();
                    self.test(&l.left, !when, &mut skip)?;
                    self.test(&l.right, when, label)?;
                    self.bind(&mut skip);
                } else {
                    // `a && b` false / `a || b` true: either operand decides.
                    self.test(&l.left, when, label)?;
                    self.test(&l.right, when, label)?;
                }
                return Ok(());
            }
            Expression::BinaryExpression(b) if let Some((argument, kind, negate)) = self.scalar_type_test(b) => {
                let test = self.temp();
                let value = self.typeof_operand(argument, test)?;
                self.at(b.span.start);
                self.op_n(Op::TestTypeOf, test, value, kind);
                self.branch_if(if when != negate { Op::JumpIfTrue } else { Op::JumpIfFalse }, test, label);
            }
            Expression::BinaryExpression(b) if let Some(Binary::Compare(_, branch)) = Self::binary_op(b.operator) => {
                let a = self.value_before(&b.left, &b.right)?;
                let (op, rhs) = match self.small_int(&b.right) {
                    Some(i) => (Self::with_imm(branch), i.cast_unsigned()),
                    None => (branch, self.value(&b.right)?.0),
                };
                self.at(b.span.start);
                match (when, Self::negated(op)) {
                    (true, _) => self.e().branch(op, a.0, rhs, label),
                    (false, Some(neg)) => self.e().branch(neg, a.0, rhs, label),
                    (false, None) => {
                        let mut skip = Label::default();
                        self.e().branch(op, a.0, rhs, &mut skip);
                        self.jump(label);
                        self.bind(&mut skip);
                    }
                }
            }
            _ => {
                let v = self.value(e)?;
                self.branch_if(if when { Op::JumpIfTrue } else { Op::JumpIfFalse }, v, label);
            }
        }
        self.release_to(mark);
        Ok(())
    }

    #[expect(clippy::too_many_lines, reason = "one arm per expression kind; splitting it would hurt readability")]
    pub(super) fn expr(&mut self, e: &'a Expression<'a>, d: Reg) -> Result<(), Error> {
        self.check_stack()?;
        let mark = self.mark();
        match e {
            Expression::NumericLiteral(n) => self.number(d, n.value),
            Expression::StringLiteral(s) => {
                let k = self.string_const(s.value);
                self.load_const(d, k);
            }
            Expression::BooleanLiteral(b) => self.boolean(d, b.value),
            Expression::BigIntLiteral(b) => {
                let k = self.constant(Constant::BigInt((&*b.value).into()));
                self.load_const(d, k);
            }
            Expression::RegExpLiteral(r) => {
                let text = &r.regex.pattern.text;
                let pattern = match j8framework::HiddenSurrogates::reveal(text).filter(|_| self.hidden) {
                    Some(units) => self.near(Constant::Utf16(units.into())),
                    None => self.near(Constant::String(text.as_str().into())),
                };
                let text = r.regex.flags.to_string();
                let flags = REGEXP_FLAGS.iter().filter(|(c, _)| text.contains(*c)).fold(0, |a, (_, b)| a | b);
                self.e().op3(Op::NewRegExp, d.0, flags, pattern);
            }
            Expression::NullLiteral(_) => self.null(d),
            Expression::TemplateLiteral(t) => {
                self.template(t, d)?;
            }
            Expression::Identifier(id) => self.load_at(id.name.as_str(), id.span.start, d),
            Expression::ThisExpression(t) => self.load_at(THIS, t.span.start, d),
            Expression::ParenthesizedExpression(p) => self.expr(&p.expression, d)?,
            Expression::FunctionExpression(f) => {
                let n = self.plain_function(f, true, "")?;
                self.closure(d, n);
            }
            Expression::ArrowFunctionExpression(a) => self.arrow(a, "", d)?,
            Expression::ClassExpression(c) => self.class(c, "", d)?,
            Expression::NewTarget(t) => self.load_at(NEW_TARGET, t.span.start, d),
            Expression::TaggedTemplateExpression(t) => self.tagged_template(t, d)?,
            Expression::NewExpression(n) => self.new_expression(n, d)?,
            Expression::UnaryExpression(u) => match u.operator {
                UnaryOperator::Delete => self.delete(&u.argument, d)?,
                UnaryOperator::Typeof => {
                    let v = self.typeof_operand(&u.argument, d)?;
                    self.op(Op::TypeOf, d, v, Reg(0));
                }
                UnaryOperator::Void => {
                    self.effect(&u.argument)?;
                    self.undefined(d);
                }
                UnaryOperator::UnaryNegation => {
                    let v = self.value(&u.argument)?;
                    self.op(Op::Neg, d, v, Reg(0));
                }
                UnaryOperator::UnaryPlus => {
                    let v = self.value(&u.argument)?;
                    self.op(Op::ToNumber, d, v, Reg(0));
                }
                UnaryOperator::BitwiseNot => {
                    let v = self.value(&u.argument)?;
                    self.op(Op::Not, d, v, Reg(0));
                }
                UnaryOperator::LogicalNot => {
                    let v = self.value(&u.argument)?;
                    self.op(Op::LogicalNot, d, v, Reg(0));
                }
            },
            Expression::BinaryExpression(b) => self.binary(b, d)?,
            Expression::LogicalExpression(l) => {
                let mut end = Label::default();
                if let Some(short) = self.short_comparison(l) {
                    self.boolean(d, short);
                    self.test(&l.left, short, &mut end)?;
                } else {
                    self.expr(&l.left, d)?;
                    self.logical_skip(l.operator, d, &mut end);
                }
                self.expr(&l.right, d)?;
                self.bind(&mut end);
            }
            Expression::ConditionalExpression(c) => {
                let mut other = Label::default();
                self.test(&c.test, false, &mut other)?;
                self.expr(&c.consequent, d)?;
                let mut end = Label::default();
                self.jump(&mut end);
                self.bind(&mut other);
                self.expr(&c.alternate, d)?;
                self.bind(&mut end);
            }
            Expression::SequenceExpression(s) => {
                let last = s.expressions.len().saturating_sub(1);
                for (i, e) in s.expressions.iter().enumerate() {
                    if i == last { self.expr(e, d)? } else { self.effect(e)? }
                }
            }
            Expression::AssignmentExpression(a) => self.assignment(a, d)?,
            Expression::UpdateExpression(u) => self.update(u, false, d)?,
            Expression::CallExpression(c) => self.call(c, d)?,
            Expression::StaticMemberExpression(m) if matches!(m.object, Expression::Super(_)) => {
                let receiver = self.temp();
                self.load(THIS, receiver);
                self.super_named_get(receiver, m.property.name.as_str(), d);
            }
            Expression::ComputedMemberExpression(m) if matches!(m.object, Expression::Super(_)) => {
                let receiver = self.temp();
                self.load(THIS, receiver);
                let key = self.temp();
                self.expr(&m.expression, key)?;
                self.super_keyed_get(receiver, key, d);
            }
            Expression::PrivateFieldExpression(p) => {
                let obj = self.temp();
                self.expr(&p.object, obj)?;
                self.optional(p.optional, p.span, obj)?;
                self.private_get(obj, Hidden::private(self.alloc, &p.field), d);
            }
            Expression::PrivateInExpression(p) => {
                let name = Hidden::private(self.alloc, &p.left);
                let key = self.temp();
                match self.private_kind(name) {
                    Some(Private::Field) | None => self.load(name, key),
                    Some(Private::Method { statik } | Private::Accessor { statik, .. }) => {
                        let brand = self.brand_of(name, statik);
                        self.load(brand, key);
                    }
                }
                let obj = self.value(&p.right)?;
                self.e().op_private(Op::In, d, key, obj);
            }
            Expression::StaticMemberExpression(m) => self.static_member(m, d)?,
            Expression::ComputedMemberExpression(m) => self.computed_member(m, d)?,
            Expression::ChainExpression(c) => {
                self.chains.push(Label::default());
                match &c.expression {
                    ChainElement::CallExpression(call) => self.call(call, d)?,
                    ChainElement::StaticMemberExpression(m) => self.static_member(m, d)?,
                    ChainElement::ComputedMemberExpression(m) => self.computed_member(m, d)?,
                    ChainElement::PrivateFieldExpression(p) => {
                        self.expr(&p.object, d)?;
                        self.optional(p.optional, p.span, d)?;
                        self.private_get(d, Hidden::private(self.alloc, &p.field), d);
                    }
                    ChainElement::TSNonNullExpression(e) => return Err(self.unsupported(e.span, "optional chain element")),
                }
                let mut nullish = self.chains.pop().expect("this chain");
                let mut end = Label::default();
                self.jump(&mut end);
                self.bind(&mut nullish);
                self.undefined(d);
                self.bind(&mut end);
            }
            Expression::ObjectExpression(o) => self.object(o, d)?,
            Expression::ArrayExpression(a) => self.array(&a.elements, a.span, d)?,
            Expression::AwaitExpression(w) => {
                self.expr(&w.argument, d)?;
                self.await_value(d, d);
            }
            Expression::YieldExpression(y) if y.delegate => {
                let Some(v) = &y.argument else { return Err(self.unsupported(y.span, "yield* without an operand")) };
                self.yield_star(v, d)?;
            }
            Expression::YieldExpression(y) => {
                let v = self.temp();
                match &y.argument {
                    Some(a) => self.expr(a, v)?,
                    None => self.undefined(v),
                }
                self.yield_value(v, d);
            }
            Expression::ImportExpression(i) => {
                let n = if i.options.is_some() { DYNAMIC_IMPORT_ARGS + 1 } else { DYNAMIC_IMPORT_ARGS };
                let args = self.temps(n);
                self.mov(args, Reg::CALLEE);
                self.expr(&i.source, args.offset(1))?;
                let phase = match i.phase {
                    Some(oxc_ast::ast::ImportPhase::Source) => IMPORT_PHASE_SOURCE,
                    Some(oxc_ast::ast::ImportPhase::Defer) => IMPORT_PHASE_DEFER,
                    None => IMPORT_PHASE_EVALUATION,
                };
                self.int(args.offset(2), phase);
                if let Some(o) = &i.options {
                    self.expr(o, args.offset(DYNAMIC_IMPORT_ARGS))?;
                }
                self.runtime(Runtime::DynamicImportCall, args, n);
                self.mov(d, args);
            }
            Expression::ImportMeta(_) => {
                let base = self.temp();
                self.runtime(Runtime::InlineGetImportMetaObject, base, 0);
                self.mov(d, base);
            }
            e => return Err(self.unsupported(e.span(), "expression")),
        }
        self.release_to(mark);
        Ok(())
    }

    /// `expr`, naming an anonymous function or class after the binding it initializes.
    pub(super) fn expr_named(&mut self, e: &'a Expression<'a>, name: &'a str, d: Reg) -> Result<(), Error> {
        match e {
            Expression::FunctionExpression(f) if f.id.is_none() => {
                let n = self.plain_function(f, true, name)?;
                self.closure(d, n);
                Ok(())
            }
            Expression::ArrowFunctionExpression(a) => self.arrow(a, name, d),
            Expression::ClassExpression(c) if c.id.is_none() => self.class(c, name, d),
            Expression::ParenthesizedExpression(p) => self.expr_named(&p.expression, name, d),
            e => self.expr(e, d),
        }
    }

    fn arrow(&mut self, a: &'a ArrowFunctionExpression<'a>, name: &str, d: Reg) -> Result<(), Error> {
        let strict = match &a.body {
            ArrowFunctionBody::FunctionBody(b) => Flavor::use_strict(&b.directives),
            _ => false,
        };
        self.next_source = Some(a.span);
        let n = self.function(name, Flavor { kind: Kind::Arrow, generator: false, asynchronous: a.r#async, strict, statik: false }, None, None, Some(&a.params), (&a.body).into())?;
        self.closure(d, n);
        Ok(())
    }

    /// A comparison that short-circuits an AND can only yield false there. For OR it can only yield true.
    /// The immediate compare-and-branch tests the operands without materializing a second boolean.
    fn short_comparison(&self, l: &LogicalExpression<'_>) -> Option<bool> {
        if self.debug != super::DebugInfo::Omit || l.operator == LogicalOperator::Coalesce {
            return None;
        }
        let Expression::BinaryExpression(b) = l.left.without_parentheses() else { return None };
        let Binary::Compare(..) = Self::binary_op(b.operator)? else { return None };
        self.small_int(&b.right).map(|_| l.operator == LogicalOperator::Or)
    }

    /// Jumps to `end` when `v` already is the value of `v op …`.
    fn logical_skip(&mut self, op: LogicalOperator, v: Reg, end: &mut Label) {
        let jump = match op {
            LogicalOperator::Or => Op::JumpIfTrue,
            LogicalOperator::And => Op::JumpIfFalse,
            LogicalOperator::Coalesce => Op::JumpIfNotNullish,
        };
        self.branch_if(jump, v, end);
    }

    fn typeof_operand(&mut self, argument: &'a Expression<'a>, d: Reg) -> Result<Reg, Error> {
        // An unresolvable identifier is allowed here, including inside parentheses.
        if let Expression::Identifier(id) = argument.without_parentheses() {
            self.load_typeof(id.name.as_str(), d);
            Ok(d)
        } else {
            self.value(argument)
        }
    }

    /// A comparison with a literal type name needs only the value's type tag.
    fn scalar_type_test(&self, b: &'a BinaryExpression<'a>) -> Option<(&'a Expression<'a>, u16, bool)> {
        if self.debug != super::DebugInfo::Omit {
            return None;
        }
        let negate = match b.operator {
            BinaryOperator::StrictEquality | BinaryOperator::Equality => false,
            BinaryOperator::StrictInequality | BinaryOperator::Inequality => true,
            _ => return None,
        };
        let (left, right) = (b.left.without_parentheses(), b.right.without_parentheses());
        let (u, name) = match (left, right) {
            (Expression::UnaryExpression(u), Expression::StringLiteral(s)) |
            (Expression::StringLiteral(s), Expression::UnaryExpression(u)) if u.operator == UnaryOperator::Typeof => (u, s.value.as_str()?),
            _ => return None,
        };
        let kind = j8bytecode::TYPE_TEST_NAMES[..5].iter().position(|&t| t == name)?;
        Some((&u.argument, u16::try_from(kind).ok()?, negate))
    }

    /// Numeric literal operands have no conversions or user code. Keep their original steps in debug code.
    fn arithmetic_literal(b: &BinaryExpression<'_>) -> Option<f64> {
        fn number(e: &Expression<'_>) -> Option<f64> {
            match e.without_parentheses() {
                Expression::NumericLiteral(n) => Some(n.value),
                Expression::UnaryExpression(u) => {
                    let Expression::NumericLiteral(n) = u.argument.without_parentheses() else { return None };
                    match u.operator {
                        UnaryOperator::UnaryNegation => Some(-n.value),
                        UnaryOperator::UnaryPlus => Some(n.value),
                        _ => None,
                    }
                }
                _ => None,
            }
        }
        let left = number(&b.left)?;
        let right = number(&b.right)?;
        let op = match b.operator {
            BinaryOperator::Addition => BinaryOp::Add,
            BinaryOperator::Subtraction => BinaryOp::Sub,
            BinaryOperator::Multiplication => BinaryOp::Mul,
            BinaryOperator::Division => BinaryOp::Div,
            BinaryOperator::Remainder => BinaryOp::Rem,
            _ => return None,
        };
        Some(op.numbers(left, right))
    }

    fn binary(&mut self, b: &'a BinaryExpression<'a>, d: Reg) -> Result<(), Error> {
        if self.debug == super::DebugInfo::Omit && let Some(value) = Self::arithmetic_literal(b) {
            self.at(b.span.start);
            self.number(d, value);
            return Ok(());
        }
        if let Some((argument, kind, negate)) = self.scalar_type_test(b) {
            let value = self.typeof_operand(argument, d)?;
            self.at(b.span.start);
            self.op_n(Op::TestTypeOf, d, value, kind);
            if negate {
                self.op(Op::LogicalNot, d, d, Reg(0));
            }
            return Ok(());
        }
        let op = Self::binary_op(b.operator).expect("every binary operator");
        let a = self.value_before(&b.left, &b.right)?;
        if let (Binary::Imm(_, imm), Some(i)) = (op, self.small_int(&b.right)) {
            self.at(b.span.start);
            self.op_n(imm, d, a, i.cast_unsigned());
            return Ok(());
        }
        let r = self.value(&b.right)?;
        self.at(b.span.start);
        self.binary_into(op, d, a, r);
        Ok(())
    }

    fn binary_into(&mut self, op: Binary, d: Reg, a: Reg, b: Reg) {
        match op {
            Binary::Op(op) | Binary::Imm(op, _) | Binary::Compare(op, _) => self.op(op, d, a, b),
            Binary::Loose { negate } => {
                self.op(Op::LooseEq, d, a, b);
                if negate {
                    self.op(Op::LogicalNot, d, d, Reg(0));
                }
            }
        }
    }

    fn assignment(&mut self, a: &'a AssignmentExpression<'a>, d: Reg) -> Result<(), Error> {
        let Some(t) = a.left.as_simple_assignment_target() else {
            self.expr(&a.right, d)?;
            return self.assign_target(&a.left, d);
        };
        if a.operator == AssignmentOperator::Assign
            && Self::cannot_assign(&a.right)
            && let Some(m) = t.as_member_expression()
        {
            match m {
                MemberExpression::StaticMemberExpression(m) if let Some(obj) = self.in_register(&m.object) => {
                    self.expr(&a.right, d)?;
                    self.set_named(d, obj, m.property.name.as_str());
                    return Ok(());
                }
                MemberExpression::ComputedMemberExpression(m)
                    if Self::cannot_assign(&m.expression)
                        && let Some(obj) = self.in_register(&m.object) =>
                {
                    let mark = self.mark();
                    let key = self.value(&m.expression)?;
                    self.expr(&a.right, d)?;
                    self.set_keyed(d, obj, key);
                    self.release_to(mark);
                    return Ok(());
                }
                _ => {}
            }
        }
        let name = Self::identifier_ref(a.span.start, &a.left);
        let t = match t {
            // Nothing happens before it gets its value.
            SimpleAssignmentTarget::AssignmentTargetIdentifier(id) if a.operator == AssignmentOperator::Assign && Self::is_quiet(&a.right) => Target::Name(id.name.as_str(), id.span.start),
            t if a.operator == AssignmentOperator::Assign => self.target(t)?,
            t => self.target_for_update(t)?,
        };
        match a.operator {
            AssignmentOperator::Assign => {
                match name {
                    Some(n) => self.expr_named(&a.right, n, d)?,
                    None => self.expr(&a.right, d)?,
                }
                self.target_store(&t, d);
            }
            AssignmentOperator::LogicalOr | AssignmentOperator::LogicalAnd | AssignmentOperator::LogicalNullish => {
                let op = match a.operator {
                    AssignmentOperator::LogicalOr => LogicalOperator::Or,
                    AssignmentOperator::LogicalAnd => LogicalOperator::And,
                    _ => LogicalOperator::Coalesce,
                };
                self.target_load(&t, d);
                let mut end = Label::default();
                self.logical_skip(op, d, &mut end);
                match name {
                    Some(n) => self.expr_named(&a.right, n, d)?,
                    None => self.expr(&a.right, d)?,
                }
                self.target_store(&t, d);
                self.bind(&mut end);
            }
            op => {
                let op = Self::binary_op(Self::compound(op).expect("a compound assignment")).expect("every binary operator");
                self.target_load(&t, d);
                match (op, self.small_int(&a.right)) {
                    (Binary::Imm(_, imm), Some(i)) => self.op_n(imm, d, d, i.cast_unsigned()),
                    _ => {
                        let mark = self.mark();
                        let r = self.value(&a.right)?;
                        self.binary_into(op, d, d, r);
                        self.release_to(mark);
                    }
                }
                self.target_store(&t, d);
            }
        }
        self.target_release(&t);
        Ok(())
    }

    /// The name an anonymous function takes when it is assigned to `t`, in an assignment or a destructuring default
    /// that starts at `start`: the target's, if it is an identifier reference. A parenthesized identifier is none
    /// (IsIdentifierRef is false for it), so `(f) = function () {}` leaves the function unnamed. oxc drops those
    /// parentheses from assignment targets, and only the identifier's position after `start` still shows them.
    pub(super) fn identifier_ref(start: u32, t: &'a AssignmentTarget<'a>) -> Option<&'a str> {
        match t {
            AssignmentTarget::AssignmentTargetIdentifier(id) if id.span.start == start => Some(id.name.as_str()),
            _ => None,
        }
    }

    /// `x = e` / `x op= e` whose value is not used, `x` a variable in a register: computes straight into it. `false`
    /// when the assignment is not of that kind and nothing was emitted.
    fn assign_register(&mut self, a: &'a AssignmentExpression<'a>) -> Result<bool, Error> {
        let Some(oxc_ast::ast::SimpleAssignmentTarget::AssignmentTargetIdentifier(id)) = a.left.as_simple_assignment_target() else { return Ok(false) };
        let name = id.name.as_str();
        let Some(r) = self.register_of(name, id.span.start) else { return Ok(false) };
        if self.lookup(name).1 || self.is_self_name(name) {
            return Ok(false);
        }
        let mark = self.mark();
        match a.operator {
            AssignmentOperator::Assign => {
                let t = self.temp();
                match Self::identifier_ref(a.span.start, &a.left) {
                    Some(n) => self.expr_named(&a.right, n, t)?,
                    None => self.expr(&a.right, t)?,
                }
                self.store_dead(name, false, id.span.start, t);
            }
            op => match Self::compound(op).and_then(Self::binary_op) {
                Some(Binary::Imm(_, imm)) if let Some(i) = self.small_int(&a.right) => self.op_n(imm, r, r, i.cast_unsigned()),
                Some(op) if Self::cannot_assign(&a.right) || self.call_preserves_local(&a.right, r) => {
                    let v = self.value(&a.right)?;
                    self.binary_into(op, r, r, v);
                }
                _ => return Ok(false),
            },
        }
        self.release_to(mark);
        Ok(true)
    }

    /// A callee cannot reach an uncaptured local of this frame. Evaluating the
    /// callee and arguments still happens here and must leave the local intact.
    fn call_preserves_local(&mut self, rhs: &Expression<'_>, local: Reg) -> bool {
        if self.debug != super::DebugInfo::Omit || usize::from(local.0) < 2 + usize::from(self.frame().formals) {
            return false;
        }
        let Expression::CallExpression(c) = rhs.without_parentheses() else { return false };
        let callee = c.callee.without_parentheses();
        if callee.is_specific_id("eval") || !Self::cannot_assign(callee) {
            return false;
        }
        c.arguments.iter().all(|a| a.as_expression().is_some_and(|e| match e.without_parentheses() {
            Expression::ComputedMemberExpression(m) => Self::cannot_assign(&m.object) && Self::cannot_assign(&m.expression),
            e => Self::cannot_assign(e),
        }))
    }

    /// `d = ++x` / `x++` and the like; `discard` when the value is not used.
    fn update(&mut self, u: &'a UpdateExpression<'a>, discard: bool, d: Reg) -> Result<(), Error> {
        let step: i16 = match u.operator {
            UpdateOperator::Increment => 1,
            UpdateOperator::Decrement => -1,
        };
        let step = step.cast_unsigned();
        if let oxc_ast::ast::SimpleAssignmentTarget::AssignmentTargetIdentifier(id) = &u.argument
            && let Some(r) = self.register_of(id.name.as_str(), id.span.start)
            && !self.lookup(id.name.as_str()).1
            && !self.is_self_name(id.name.as_str())
        {
            if u.prefix || discard {
                self.op_n(Op::AddImm, r, r, step);
                if !discard {
                    self.mov(d, r);
                }
            } else {
                self.op(Op::ToNumeric, d, r, Reg(0));
                self.op_n(Op::AddImm, r, d, step);
            }
            return Ok(());
        }
        let t = self.target_for_update(&u.argument)?;
        self.target_load(&t, d);
        if u.prefix || discard {
            self.op_n(Op::AddImm, d, d, step);
            self.target_store(&t, d);
        } else {
            self.op(Op::ToNumeric, d, d, Reg(0));
            let v = self.temp();
            self.op_n(Op::AddImm, v, d, step);
            self.target_store(&t, v);
            self.release(v);
        }
        self.target_release(&t);
        Ok(())
    }

    fn static_member(&mut self, m: &'a StaticMemberExpression<'a>, d: Reg) -> Result<(), Error> {
        if m.property.name == "length"
            && let Some(given) = self.given_by(&m.object)
        {
            self.op_n(Op::ArgumentsLength, d, Reg(0), given);
            return Ok(());
        }
        let obj = match self.in_register(&m.object).filter(|_| !m.optional) {
            Some(obj) => obj,
            None => {
                self.expr(&m.object, d)?;
                self.optional(m.optional, m.span, d)?;
                d
            }
        };
        self.at(m.property.span.start);
        self.get_named(d, obj, m.property.name.as_str());
        Ok(())
    }

    fn computed_member(&mut self, m: &'a ComputedMemberExpression<'a>, d: Reg) -> Result<(), Error> {
        let mark = self.mark();
        if let Some(given) = self.given_by(&m.object) {
            let key = self.value(&m.expression)?;
            self.at(m.expression.span().start);
            self.op_n(Op::ArgumentsAt, d, key, given);
            self.release_to(mark);
            return Ok(());
        }
        let obj = match self.in_register(&m.object).filter(|_| !m.optional && Self::cannot_assign(&m.expression)) {
            Some(obj) => obj,
            None => {
                let obj = self.temp();
                self.expr(&m.object, obj)?;
                self.optional(m.optional, m.span, obj)?;
                obj
            }
        };
        let key = self.value(&m.expression)?;
        self.at(m.expression.span().start);
        self.op(Op::GetKeyed, d, obj, key);
        self.release_to(mark);
        Ok(())
    }

    /// `?.`: leaves the chain with `undefined` when `v` is nullish.
    pub(super) fn optional(&mut self, optional: bool, span: Span, v: Reg) -> Result<(), Error> {
        if optional {
            let Some(mut l) = self.chains.pop() else { return Err(self.unsupported(span, "`?.` outside an optional chain")) };
            self.branch_if(Op::JumpIfNullish, v, &mut l);
            self.chains.push(l);
        }
        Ok(())
    }

    fn array(&mut self, elements: &'a [ArrayExpressionElement<'a>], span: Span, d: Reg) -> Result<(), Error> {
        if elements.iter().any(|e| matches!(e, ArrayExpressionElement::SpreadElement(_))) {
            return self.spread_array(elements.iter().map(Element::from), d);
        }
        if elements.is_empty() {
            self.e().wide(Op::NewArrayEmpty, d, 0);
            return Ok(());
        }
        let boilerplate: Vec<Option<LiteralValue>> = elements
            .iter()
            .map(|e| match e {
                ArrayExpressionElement::Elision(_) => Some(LiteralValue::Hole),
                e => e.as_expression().and_then(Self::literal_value),
            })
            .collect();
        let shallow = boilerplate.iter().all(Option::is_some);
        let k = self.constant(Constant::Array(ArrayBoilerplate { elements: boilerplate.clone() }));
        self.op_k(Op::NewArray, d, k);
        if shallow {
            return Ok(());
        }
        let mut rest = Vec::new();
        for (i, _) in boilerplate.iter().enumerate().filter(|(_, b)| b.is_none()) {
            rest.push((i, elements[i].as_expression().ok_or_else(|| self.unsupported(span, "array element"))?));
        }
        self.fill(d, Self::long(span), &rest, &|c, i, e, d, temps| {
            let v = temps.offset(1);
            c.int(temps, i32::try_from(i).unwrap_or(i32::MAX));
            c.expr(e, v)?;
            c.op(Op::SetInArrayLiteral, v, d, temps);
            Ok(())
        })
    }

    /// Whether the literal at `span` may have too many constants for a function.
    fn long(span: Span) -> bool {
        /// With fewer bytes than this it cannot.
        const LONG: u32 = 1 << 17;
        span.size() >= LONG
    }

    /// Runs `set` for each of the `values` of the literal in `d`, with two temporary registers.
    ///
    /// A function has room for 65,536 constants, and there are scripts with megabytes of data in a single literal. So with `apart`,
    /// functions of their own fill in its data, some thousand constants each. As data has no effects, the order does not matter
    /// where each value goes to a place of its own.
    fn fill(&mut self, d: Reg, apart: bool, values: &[(usize, &'a Expression<'a>)], set: &Set<'_, 'a, Self>) -> Result<(), Error> {
        const MANY: usize = 1 << 12;
        /// Not worth a function.
        const FEW: usize = 64;
        let temps = self.temps(2);
        let (mut group, mut constants) = (Vec::new(), 0);
        for &(i, e) in values {
            match if apart { Self::constants_of_data(e, 0) } else { None } {
                None => set(self, i, e, d, temps)?,
                Some(n) => {
                    group.push((i, e));
                    constants += n + 1;
                }
            }
            if constants >= MANY {
                self.fill_apart(d, temps, &group, set)?;
                group.clear();
                constants = 0;
            }
        }
        if constants >= FEW {
            self.fill_apart(d, temps, &group, set)?;
        } else {
            group.into_iter().try_for_each(|(i, e)| set(self, i, e, d, temps))?;
        }
        self.release(temps);
        Ok(())
    }

    /// As [`Self::fill`] for `values` that are only data, in a function that gets the literal.
    fn fill_apart(&mut self, d: Reg, temp: Reg, values: &[(usize, &'a Expression<'a>)], set: &Set<'_, 'a, Self>) -> Result<(), Error> {
        let (index, strict) = (self.open_function(), self.strict_here());
        self.frames.push(Frame::new(index, "", Flavor { strict, ..Flavor::default() }, 1, strict, self.long));
        let temps = self.temps(2);
        values.iter().try_for_each(|&(i, e)| set(self, i, e, Reg::param(0), temps))?;
        self.undefined(temps);
        self.op(Op::Return, Reg(0), temps, Reg(0));
        let index = self.close_function(None)?;
        self.closure(temp, index);
        self.call_with(temp, temp, None, &[d]);
        Ok(())
    }

    /// At most how many constants `e` takes, if it is only data: literals in literals.
    fn constants_of_data(e: &Expression<'_>, depth: u32) -> Option<usize> {
        const DEEP: u32 = 200;
        match e {
            _ if depth > DEEP => None,
            Expression::ArrayExpression(a) => a.elements.iter().try_fold(1, |n, e| match e {
                ArrayExpressionElement::Elision(_) => Some(n),
                e => Some(n + Self::constants_of_data(e.as_expression()?, depth + 1)?),
            }),
            Expression::ObjectExpression(o) => o.properties.iter().try_fold(1, |n, p| match p {
                ObjectPropertyKind::ObjectProperty(p) if p.kind == PropertyKind::Init && !p.method && !p.computed => Some(n + 1 + Self::constants_of_data(&p.value, depth + 1)?),
                _ => None,
            }),
            Expression::UnaryExpression(u) => Self::literal_value(&u.argument).map(|_| 1),
            e => Self::literal_value(e).map(|_| 1),
        }
    }

    /// How many registers there have to be for [`Self::lay_amid`], if that can do it: one of `elements` is spread, and there are not many.
    pub(super) fn amid(elements: impl Iterator<Item = Element<'a>>) -> Option<u16> {
        let (mut all, mut spreads) = (0, 0);
        for e in elements {
            match e {
                Element::Value(_) => {}
                Element::Spread(_) => spreads += 1,
                Element::Hole => return None,
            }
            all += 1;
        }
        u16::try_from(all).ok().filter(|_| spreads == 1 && all <= Amid::MOST)
    }

    /// Evaluates `elements` into the registers from `base` on, and gives which of them is spread, as an [`Amid`].
    pub(super) fn lay_amid(&mut self, elements: impl Iterator<Item = Element<'a>>, base: Reg) -> Result<u16, Error> {
        let elements: Vec<Element<'a>> = elements.collect();
        let at = elements.iter().position(|e| matches!(e, Element::Spread(_))).expect("one is spread");
        // Else the others could change what it has.
        let own = !elements[at + 1..].iter().all(|e| matches!(e, Element::Value(e) if self.is_inert(e)));
        for (i, e) in (0..).zip(&elements) {
            let (Element::Value(e) | Element::Spread(e)) = e else { continue };
            self.expr(e, base.offset(i))?;
            if own && usize::from(i) == at {
                self.at_name(e.span().start);
                self.runtime(Runtime::ListAmid, base.offset(i), Amid { count: 1, after: 0, own: false }.bits());
            }
        }
        Ok(Amid { count: elements.len(), after: elements.len() - at - 1, own }.bits())
    }

    /// Whether evaluating `e` has no effect and nothing has one on it.
    pub(super) fn is_inert(&self, e: &Expression<'a>) -> bool {
        match e {
            Expression::Identifier(id) => self.register_of(id.name.as_str(), id.span.start).is_some(),
            Expression::NumericLiteral(_) | Expression::StringLiteral(_) | Expression::BooleanLiteral(_) | Expression::NullLiteral(_) | Expression::BigIntLiteral(_) => true,
            _ => false,
        }
    }

    /// `arr = [...elements]`, stepping the iterators of the spread elements.
    pub(super) fn spread_array(&mut self, elements: impl Iterator<Item = Element<'a>> + Clone, arr: Reg) -> Result<(), Error> {
        if let Some(count) = Self::amid(elements.clone()) {
            let base = self.temps(count);
            let name = elements.clone().find_map(|e| if let Element::Spread(e) = e { Some(e.span().start) } else { None });
            let amid = self.lay_amid(elements, base)?;
            self.at_name(name.unwrap_or(0));
            self.runtime(Runtime::ListAmid, base, amid);
            self.mov(arr, base);
            self.release(base);
            return Ok(());
        }
        let index = self.temp();
        let v = self.temp();
        self.e().wide(Op::NewArrayEmpty, arr, 0);
        self.int(index, 0);
        // A spread may add nothing after it.
        let mut hole_last = false;
        for e in elements {
            match e {
                Element::Value(e) => {
                    hole_last = false;
                    self.expr(e, v)?;
                    self.op(Op::SetInArrayLiteral, v, arr, index);
                    self.op_n(Op::AddImm, index, index, 1);
                }
                Element::Spread(e) => {
                    self.expr(e, v)?;
                    let args = self.temps(3);
                    self.mov(args, arr);
                    self.mov(args.offset(1), index);
                    self.mov(args.offset(2), v);
                    self.runtime(Runtime::AppendElements, args, 3);
                    let mut slow = Label::default();
                    self.branch_if(Op::JumpIfUndefined, args, &mut slow);
                    self.mov(index, args);
                    let mut end = Label::default();
                    self.jump(&mut end);
                    self.bind(&mut slow);
                    self.release(args);
                    self.at_name(e.span().start);
                    let iter = self.iterate(v);
                    let header = self.e().loop_header();
                    let mut done = Label::default();
                    self.iterator_next(iter, v);
                    self.branch_if(Op::JumpIfTrue, iter.offset(2), &mut done);
                    self.op(Op::SetInArrayLiteral, v, arr, index);
                    self.op_n(Op::AddImm, index, index, 1);
                    self.e().branch_back(Op::JumpLoop, 0, 0, header);
                    self.bind(&mut done);
                    self.bind(&mut end);
                    self.release(iter);
                }
                Element::Hole => {
                    hole_last = true;
                    self.op_n(Op::AddImm, index, index, 1);
                }
            }
        }
        if hole_last {
            self.set_named(index, arr, "length");
        }
        self.release(index);
        Ok(())
    }

    /// `d = delete e`.
    fn delete(&mut self, e: &'a Expression<'a>, d: Reg) -> Result<(), Error> {
        let e = e.without_parentheses();
        if let Some(m) = e.as_member_expression() {
            return self.delete_member(m, d);
        }
        match e {
            Expression::ChainExpression(c) if let Some(m) = c.expression.as_member_expression() => {
                self.chains.push(Label::default());
                self.delete_member(m, d)?;
                let mut nullish = self.chains.pop().expect("this chain");
                let mut end = Label::default();
                self.jump(&mut end);
                self.bind(&mut nullish);
                self.boolean(d, true);
                self.bind(&mut end);
            }
            Expression::Identifier(id) => match self.lookup(id.name.as_str()).0 {
                super::Place::Global(_) | super::Place::Lookup(_) => self.lookup_op(Op::DeleteLookup, d, id.name.as_str()),
                _ => self.boolean(d, false),
            },
            e => {
                self.effect(e)?;
                self.boolean(d, true);
            }
        }
        Ok(())
    }

    fn delete_member(&mut self, m: &'a MemberExpression<'a>, d: Reg) -> Result<(), Error> {
        let op = if self.strict_here() { Op::DeleteStrict } else { Op::DeleteSloppy };
        match m {
            MemberExpression::StaticMemberExpression(m) if matches!(m.object, Expression::Super(_)) => {
                self.load(THIS, d);
                self.runtime0(Runtime::ThrowUnsupportedSuperError);
            }
            MemberExpression::ComputedMemberExpression(m) if matches!(m.object, Expression::Super(_)) => {
                self.load(THIS, d);
                self.expr(&m.expression, d)?;
                self.runtime0(Runtime::ThrowUnsupportedSuperError);
            }
            MemberExpression::StaticMemberExpression(m) => {
                let obj = self.temp();
                self.expr(&m.object, obj)?;
                self.optional(m.optional, m.span, obj)?;
                let key = self.temp();
                self.string(key, m.property.name.as_str());
                self.op(op, d, obj, key);
                self.release(obj);
            }
            MemberExpression::ComputedMemberExpression(m) => {
                let obj = self.temp();
                self.expr(&m.object, obj)?;
                self.optional(m.optional, m.span, obj)?;
                let key = self.temp();
                self.expr(&m.expression, key)?;
                self.op(op, d, obj, key);
                self.release(obj);
            }
            MemberExpression::PrivateFieldExpression(p) => return Err(self.unsupported(p.span, "delete of a private field")),
        }
        Ok(())
    }

    /// `d = ` the object literal; methods calling `super` get a home object.
    fn object(&mut self, o: &'a ObjectExpression<'a>, d: Reg) -> Result<(), Error> {
        let text = self.src.text;
        let uses_super = o.properties.iter().any(|p| {
            matches!(p, ObjectPropertyKind::ObjectProperty(p)
                if (p.method || p.kind != PropertyKind::Init)
                    && (self.function_can_eval(p.value.span())
                        || text[p.span.start as usize..p.span.end as usize].contains("super")))
        });
        if !uses_super {
            return self.object_literal(o, false, d);
        }
        let decls = Decls::home_object(o.span);
        for decl in &decls.0 {
            self.tables.captured.insert(decl.key);
        }
        self.scoped(&decls, |c| c.object_literal(o, true, d))
    }

    #[expect(clippy::too_many_lines, reason = "one case per kind of property, as V8's VisitObjectLiteral")]
    fn object_literal(&mut self, o: &'a ObjectExpression<'a>, home: bool, d: Reg) -> Result<(), Error> {
        if o.properties.is_empty() {
            self.e().wide(Op::NewObjectEmpty, d, 0);
            return Ok(());
        }
        let mut properties = Vec::new();
        let mut in_boilerplate = 0;
        // The names that get values later, and so after the ones that are in the object from the start.
        let mut later = HashSet::default();
        let mut twice = false;
        for p in &o.properties {
            let ObjectPropertyKind::ObjectProperty(p) = p else { break };
            if p.computed || p.kind != PropertyKind::Init || p.method {
                break;
            }
            let Some(name) = self.static_name(&p.key, false) else { break };
            if name == "__proto__" && !p.shorthand {
                break;
            }
            let value = Self::literal_value(&p.value);
            if value.is_none() {
                twice |= !later.insert(name);
            } else if later.contains(name) {
                // It is to have this value in the end.
                break;
            }
            properties.push((name.into(), value));
            in_boilerplate += 1;
        }
        if properties.is_empty() {
            self.e().wide(Op::NewObjectEmpty, d, 0);
        } else {
            let k = self.constant(Constant::Object(ObjectBoilerplate { properties: properties.into() }));
            self.op_k(Op::NewObject, d, k);
        }
        if home {
            self.store(Hidden::HOME, true, d);
        }
        let rest: Vec<_> = o.properties[..in_boilerplate]
            .iter()
            .enumerate()
            .filter_map(|(i, p)| match p {
                ObjectPropertyKind::ObjectProperty(p) if Self::literal_value(&p.value).is_none() => Some((i, &p.value)),
                _ => None,
            })
            .collect();
        // The last value of a name is the one that counts, so then they have to come in order.
        self.fill(d, Self::long(o.span) && !twice, &rest, &|c, i, e, d, temps| {
            let ObjectPropertyKind::ObjectProperty(p) = &o.properties[i] else { return Ok(()) };
            let name = c.static_name(&p.key, false).unwrap_or_default();
            c.expr_named(e, name, temps)?;
            c.define_named(temps, d, name);
            Ok(())
        })?;
        let v = self.temp();
        for p in &o.properties[in_boilerplate..] {
            let p = match p {
                ObjectPropertyKind::ObjectProperty(p) => p,
                ObjectPropertyKind::SpreadProperty(sp) => {
                    let args = self.temps(2);
                    self.mov(args, d);
                    self.expr(&sp.argument, args.offset(1))?;
                    self.runtime(Runtime::InlineCopyDataProperties, args, 2);
                    self.release(args);
                    continue;
                }
            };
            let accessor = p.kind != PropertyKind::Init;
            if accessor || p.method {
                let mkind = match p.kind {
                    PropertyKind::Get => MethodDefinitionKind::Get,
                    PropertyKind::Set => MethodDefinitionKind::Set,
                    PropertyKind::Init => MethodDefinitionKind::Method,
                };
                let Expression::FunctionExpression(f) = &p.value else { return Err(self.unsupported(p.span, "method")) };
                let fname = self.method_name(&p.key, p.computed, mkind);
                let kind = match mkind {
                    MethodDefinitionKind::Get => Kind::Getter,
                    MethodDefinitionKind::Set => Kind::Setter,
                    _ => Kind::Method,
                };
                if home {
                    self.next_home = Some(Hidden::HOME);
                }
                self.next_source = Some(p.span);
                let n = self.method(fname, f, kind)?;
                if accessor {
                    // DefineAccessorPropertyUnchecked(object, key, getter, setter, attributes)
                    let args = self.temps(5);
                    self.mov(args, d);
                    self.property_key_into(&p.key, p.computed, args.offset(1))?;
                    let (get, set) = if mkind == MethodDefinitionKind::Get { (args.offset(2), args.offset(3)) } else { (args.offset(3), args.offset(2)) };
                    self.closure(get, n);
                    self.null(set);
                    // Whether the function gets its name from the key.
                    self.int(args.offset(4), i32::from(self.static_name(&p.key, p.computed).is_none()));
                    self.runtime(Runtime::DefineAccessorPropertyUnchecked, args, 5);
                    self.release(args);
                    continue;
                }
                self.closure(v, n);
            } else {
                match self.static_name(&p.key, p.computed) {
                    Some("__proto__") if !p.shorthand && !p.computed => {
                        let args = self.temps(2);
                        self.mov(args, d);
                        self.expr(&p.value, args.offset(1))?;
                        self.runtime(Runtime::InternalSetPrototype, args, 2);
                        self.release(args);
                        continue;
                    }
                    Some(n) => self.expr_named(&p.value, n, v)?,
                    None => {}
                }
            }
            match (self.static_name(&p.key, p.computed), p.computed) {
                (Some(name), false) if !p.method => self.define_named(v, d, name),
                _ => {
                    let key = self.temp();
                    if p.method || self.static_name(&p.key, p.computed).is_some() {
                        self.property_key_into(&p.key, p.computed, key)?;
                    } else {
                        self.property_key_into(&p.key, p.computed, key)?;
                        self.expr(&p.value, v)?;
                    }
                    let named = p.computed && (p.method || Self::anonymous_function(&p.value));
                    self.op(if named { Op::DefineInLiteralNamed } else { Op::DefineInLiteral }, v, d, key);
                    self.release(key);
                }
            }
        }
        self.release(v);
        Ok(())
    }
}
