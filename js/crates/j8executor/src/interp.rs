//! The interpreter of the instruction set of Discussion #153: one arm per operation.
//!
//! Registers are read and written through the running frame's `base`. A call's window is the caller's topmost live
//! registers; the callee's frame starts at the window, and its result goes to the register the instruction names.

use alloc::vec::Vec;

use j8bytecode::{Amid, Arg, Constant, FeedbackKind, Fmt, Insn, Intrinsic, LiteralValue, NativeContextIndex, Op, Runtime};
use j8framework::{Accessor, BinaryOp, CompareOp, ContextKind, ContextShape, Env, Error, ErrorKind, FuncId, Integrity, JsObject, Numbers, ObjectData, Property, Scope, ShapeId, Slot, UnaryOp, Value, ValueKind};

use crate::{Args, Budget, ExecutionData, Executor, Flow, Found, Frame, Halt, Loaded, State, ic, lookups, machine};

/// The kinds `istype` tests, by its immediate.
const TYPE_NAMES: [&str; 8] = ["number", "string", "symbol", "boolean", "bigint", "undefined", "function", "object"];

impl Executor<'_> {
    /// Runs one instruction of the running frame, operation `OP`; `f.insn` is its index and `f.pc` the next one.
    /// Monomorphised per operation (see [`HANDLERS`]): the `match` below folds to the one arm, and the operation's
    /// spec is a constant. `RECORD`: the instruction records its type history.
    #[expect(clippy::too_many_lines, reason = "one arm per operation")]
    #[expect(clippy::inline_always, reason = "one copy per instruction is the point: OP is a constant in each")]
    #[inline(always)]
    pub(crate) fn step_op<'scope, const OP: u16, const RECORD: bool>(
        &self,
        a: &mut Scope<'scope, '_>,
        st: &mut State<'scope>,
        loaded: &Loaded,
        prepared: &ExecutionData,
        w: Insn,
        budget: &mut Budget<'_>,
    ) -> Result<Flow<'scope>, Error> {
        let op = const { Self::op_of(OP) };
        let f = *st.f();
        let base = f.base;
        let (d, x, y) = (base + usize::from(w.d()), base + usize::from(w.a()), base + usize::from(w.b()));
        let k = usize::from(w.b());
        let jump = |st: &mut State<'scope>, off: i64| {
            let to = i64::try_from(f.insn).unwrap_or(i64::MAX) + off;
            st.f_mut().pc = usize::try_from(to).unwrap_or(usize::MAX);
        };
        // The type history (Discussion #153, 6a): the operand types now, the result type after the instruction.
        let history = RECORD && const { matches!(Self::op_of(OP).spec().feedback(), FeedbackKind::TypeHistory) };
        let branchy = const { matches!(Self::op_of(OP).spec().fmt(), Fmt::B) };
        let mut operands = 0;
        if history {
            // `B` names `a, b, off`; the others `d, a, b`.
            let [p, q, r] = const { Self::op_of(OP).spec().args() };
            let (first, second) = if branchy { (p, q) } else { (q, r) };
            let reg = |arg: Arg, i: usize| if arg == Arg::Reg { ic::TypeHistory::of(st.regs[i]) } else { 0 };
            operands = reg(first, x) | reg(second, y);
            prepared.type_history(f.insn).record(operands);
        }
        let branch = |st: &mut State<'scope>, take: bool| {
            if take {
                let to = i64::try_from(f.insn).unwrap_or(i64::MAX) + i64::from(w.off());
                st.f_mut().pc = usize::try_from(to).unwrap_or(usize::MAX);
            }
        };
        match op {
            // ---- moves and constants ----
            Op::Mov => st.regs[d] = st.regs[x],
            Op::LoadInt => st.regs[d] = Value::Number(f64::from(w.imm32().cast_signed())),
            Op::LoadConst => {
                let k = w.imm32() as usize;
                st.regs[d] = match prepared.strings.get(k).and_then(j8framework::KeptString::get) {
                    Some(text) => text.into(),
                    None => Self::pool_value(a, loaded, k),
                };
            }
            Op::LoadUndefined => st.regs[d] = Value::Undefined,
            Op::LoadNull => st.regs[d] = Value::Null,
            Op::LoadTrue => st.regs[d] = Value::Bool(true),
            Op::LoadFalse => st.regs[d] = Value::Bool(false),
            Op::LoadHole => st.regs[d] = Value::Uninit,
            // ---- arithmetic ----
            Op::Add => {
                let v = Self::binary(a, BinaryOp::Add, st.regs[x], st.regs[y])?;
                st.regs[d] = v;
                // A few additions of long texts take as much memory as a page: the collection that is due then does not wait for thousands of instructions.
                if v.as_number().is_none() {
                    return Self::served(budget, Ok(Flow::Next));
                }
            }
            Op::Sub => st.regs[d] = Self::binary(a, BinaryOp::Sub, st.regs[x], st.regs[y])?,
            Op::Mul => st.regs[d] = Self::binary(a, BinaryOp::Mul, st.regs[x], st.regs[y])?,
            Op::Div => st.regs[d] = Self::binary(a, BinaryOp::Div, st.regs[x], st.regs[y])?,
            Op::Mod => st.regs[d] = Self::binary(a, BinaryOp::Rem, st.regs[x], st.regs[y])?,
            Op::Exp => st.regs[d] = Self::binary(a, BinaryOp::Exp, st.regs[x], st.regs[y])?,
            Op::And => st.regs[d] = Self::binary(a, BinaryOp::BitAnd, st.regs[x], st.regs[y])?,
            Op::Or => st.regs[d] = Self::binary(a, BinaryOp::BitOr, st.regs[x], st.regs[y])?,
            Op::Xor => st.regs[d] = Self::binary(a, BinaryOp::BitXor, st.regs[x], st.regs[y])?,
            Op::Shl => st.regs[d] = Self::binary(a, BinaryOp::Shl, st.regs[x], st.regs[y])?,
            Op::Sar => st.regs[d] = Self::binary(a, BinaryOp::Shr, st.regs[x], st.regs[y])?,
            Op::Shr => st.regs[d] = Self::binary(a, BinaryOp::UShr, st.regs[x], st.regs[y])?,
            Op::AddImm => {
                let v = st.regs[x];
                let imm = w.imm16();
                st.regs[d] = match v.as_number() {
                    Some(n) => Value::Number(n + f64::from(imm)),
                    None => a.increment(v, i8::try_from(imm).map_err(|_| a.throw(ErrorKind::Range, "an increment out of range"))?)?,
                };
            }
            Op::AndImm => st.regs[d] = Self::binary(a, BinaryOp::BitAnd, st.regs[x], Value::Number(f64::from(w.imm16())))?,
            Op::OrImm => st.regs[d] = Self::binary(a, BinaryOp::BitOr, st.regs[x], Value::Number(f64::from(w.imm16())))?,
            Op::XorImm => st.regs[d] = Self::binary(a, BinaryOp::BitXor, st.regs[x], Value::Number(f64::from(w.imm16())))?,
            Op::ShlImm => st.regs[d] = Self::binary(a, BinaryOp::Shl, st.regs[x], Value::Number(f64::from(w.imm16())))?,
            Op::SarImm => st.regs[d] = Self::binary(a, BinaryOp::Shr, st.regs[x], Value::Number(f64::from(w.imm16())))?,
            Op::ShrImm => st.regs[d] = Self::binary(a, BinaryOp::UShr, st.regs[x], Value::Number(f64::from(w.imm16())))?,
            Op::Neg => {
                let v = st.regs[x];
                st.regs[d] = match v.as_number() {
                    Some(n) => Value::Number(-n),
                    None => a.unary(UnaryOp::Neg, v)?,
                };
            }
            Op::Not => st.regs[d] = a.unary(UnaryOp::BitNot, st.regs[x])?,
            // ---- comparisons ----
            Op::Seq => st.regs[d] = Value::Bool(Self::compare(a, CompareOp::StrictEq, st.regs[x], st.regs[y])?),
            Op::Sne => st.regs[d] = Value::Bool(!Self::compare(a, CompareOp::StrictEq, st.regs[x], st.regs[y])?),
            Op::LooseEq => st.regs[d] = Value::Bool(Self::compare(a, CompareOp::Eq, st.regs[x], st.regs[y])?),
            Op::Slt => st.regs[d] = Value::Bool(Self::compare(a, CompareOp::Lt, st.regs[x], st.regs[y])?),
            Op::Sle => st.regs[d] = Value::Bool(Self::compare(a, CompareOp::Le, st.regs[x], st.regs[y])?),
            Op::Sgt => st.regs[d] = Value::Bool(Self::compare(a, CompareOp::Gt, st.regs[x], st.regs[y])?),
            Op::Sge => st.regs[d] = Value::Bool(Self::compare(a, CompareOp::Ge, st.regs[x], st.regs[y])?),
            // ---- control flow ----
            Op::Jump => jump(st, i64::from(w.off())),
            Op::JumpLong => jump(st, i64::from(w.imm32().cast_signed())),
            Op::JumpLoop => {
                let n = Self::count_loop(prepared, f.insn);
                self.turned(loaded, prepared);
                jump(st, i64::from(w.off()));
                if self.tier.is_some() && self.tier_osr(a, st, budget, n, f.insn)? {
                    return Ok(Flow::Frame);
                }
                return Ok(self.back_edge(a, st, budget));
            }
            Op::LoopInc => {
                let v = Self::binary(a, BinaryOp::Add, st.regs[x], Value::Number(1.0))?;
                st.regs[x] = v;
                if Self::compare(a, CompareOp::Lt, v, st.regs[y])? {
                    let n = Self::count_loop(prepared, f.insn);
                    self.turned(loaded, prepared);
                    jump(st, i64::from(w.off()));
                    if self.tier.is_some() && self.tier_osr(a, st, budget, n, f.insn)? {
                        return Ok(Flow::Frame);
                    }
                    return Ok(self.back_edge(a, st, budget));
                }
            }
            Op::JumpIfEq => branch(st, Self::compare(a, CompareOp::StrictEq, st.regs[x], st.regs[y])?),
            Op::JumpIfNe => branch(st, !Self::compare(a, CompareOp::StrictEq, st.regs[x], st.regs[y])?),
            Op::JumpIfLt => branch(st, Self::compare(a, CompareOp::Lt, st.regs[x], st.regs[y])?),
            Op::JumpIfLe => branch(st, Self::compare(a, CompareOp::Le, st.regs[x], st.regs[y])?),
            Op::JumpIfGt => branch(st, Self::compare(a, CompareOp::Gt, st.regs[x], st.regs[y])?),
            Op::JumpIfGe => branch(st, Self::compare(a, CompareOp::Ge, st.regs[x], st.regs[y])?),
            Op::JumpIfEqImm => branch(st, Self::compare(a, CompareOp::StrictEq, st.regs[x], Self::imm(w))?),
            Op::JumpIfNeImm => branch(st, !Self::compare(a, CompareOp::StrictEq, st.regs[x], Self::imm(w))?),
            Op::JumpIfLtImm => branch(st, Self::compare(a, CompareOp::Lt, st.regs[x], Self::imm(w))?),
            Op::JumpIfLeImm => branch(st, Self::compare(a, CompareOp::Le, st.regs[x], Self::imm(w))?),
            Op::JumpIfGtImm => branch(st, Self::compare(a, CompareOp::Gt, st.regs[x], Self::imm(w))?),
            Op::JumpIfGeImm => branch(st, Self::compare(a, CompareOp::Ge, st.regs[x], Self::imm(w))?),
            Op::JumpIfNotLt => branch(st, !Self::compare(a, CompareOp::Lt, st.regs[x], st.regs[y])?),
            Op::JumpIfNotLe => branch(st, !Self::compare(a, CompareOp::Le, st.regs[x], st.regs[y])?),
            Op::JumpIfNotGt => branch(st, !Self::compare(a, CompareOp::Gt, st.regs[x], st.regs[y])?),
            Op::JumpIfNotGe => branch(st, !Self::compare(a, CompareOp::Ge, st.regs[x], st.regs[y])?),
            Op::JumpIfNotLtImm => branch(st, !Self::compare(a, CompareOp::Lt, st.regs[x], Self::imm(w))?),
            Op::JumpIfNotLeImm => branch(st, !Self::compare(a, CompareOp::Le, st.regs[x], Self::imm(w))?),
            Op::JumpIfNotGtImm => branch(st, !Self::compare(a, CompareOp::Gt, st.regs[x], Self::imm(w))?),
            Op::JumpIfNotGeImm => branch(st, !Self::compare(a, CompareOp::Ge, st.regs[x], Self::imm(w))?),
            Op::JumpTable => {
                #[expect(clippy::cast_possible_truncation, clippy::cast_precision_loss, reason = "a case index")]
                if let Some(n) = st.regs[x].as_number()
                    && n as i64 as f64 == n
                {
                    let case = (n as i64).saturating_sub(i64::from(w.d().cast_signed()));
                    let Some(Constant::JumpTable(cases)) = loaded.bytecode().constants.get(k) else { unreachable!("a jump table") };
                    if let Some(&o) = usize::try_from(case).ok().and_then(|i| cases.get(i))
                        && o != u32::MAX
                    {
                        jump(st, i64::from(o));
                    }
                }
            }
            Op::Return => {
                if !f.construct {
                    let v = st.regs[x];
                    return Ok(st.returned(v));
                }
                // The check belongs to [[Construct]], after the body: no handler of this frame catches it.
                let v = match self.constructed(a, st, loaded, st.regs[x]) {
                    Ok(v) => v,
                    Err(e) => {
                        st.pop_frame();
                        return Err(e);
                    }
                };
                return Ok(st.returned(v));
            }
            Op::Debugger => {
                if self.debug.is_some() {
                    self.debug_break(a, st, st.level(), true);
                }
            }
            Op::Unreachable | Op::Abort => return Err(a.throw(ErrorKind::Type, "unreachable code was reached")),
            // ---- literals and closures ----
            Op::NewClosure => {
                let env = st.regs[x].as_context();
                let made = self.create_closure(a, loaded, k, env).into();
                prepared.image(f.insn).note(a, made, env);
                st.regs[d] = made;
            }
            Op::NewClosureFar => {
                let env = st.regs[d].as_context();
                st.regs[d] = self.create_closure(a, loaded, w.imm32() as usize, env).into();
            }
            Op::NewObject | Op::NewObjectEmpty | Op::NewArray | Op::NewArrayEmpty => {
                let made = match op {
                    Op::NewObject => Self::object_literal(a, loaded, w.imm32() as usize).into(),
                    Op::NewObjectEmpty => a.object().into(),
                    Op::NewArray => Self::array_literal(a, loaded, w.imm32() as usize)?,
                    _ => a.array(Vec::new()).into(),
                };
                prepared.image(f.insn).note(a, made, None);
                st.regs[d] = made;
            }
            Op::NewRegExp => st.regs[d] = Self::regexp_literal(a, loaded, k, w.a())?,
            Op::GetTemplateObject => st.regs[d] = Self::template_object(a, loaded, f.func, w.imm32() as usize)?.into(),
            Op::NewMappedArguments => {
                let env = st.regs[x].as_context();
                st.regs[d] = self.arguments(a, st, env, false)?;
            }
            Op::NewUnmappedArguments => st.regs[d] = self.arguments(a, st, None, true)?,
            Op::NewRestParameter => {
                let formals = usize::from(loaded.bytecode().params);
                let rest = st.side.get(f.side + crate::Frame::ARGS + formals..).unwrap_or(&[]);
                st.regs[d] = a.array_from_slice(rest).into();
            }
            Op::ArgumentsLength => {
                let given = f.given(&st.side, i32::from(w.b().cast_signed()));
                st.regs[d] = (given.len() as f64).into();
            }
            Op::ArgumentsAt => {
                let (key, from) = (st.regs[x], i32::from(w.b().cast_signed()));
                st.regs[d] = match crate::Frame::given_at(f.given(&st.side, from), key) {
                    Some(v) => v,
                    None => {
                        let list = self.given_object(a, st, from)?;
                        a.get_keyed(list, key)?
                    }
                };
            }
            // ---- properties ----
            Op::GetNamed => {
                let obj = st.regs[x];
                st.regs[d] = self.get_named(a, loaded, prepared, f.insn, obj, k)?;
            }
            Op::SetNamed | Op::SetNamedSloppy => {
                let (obj, v) = (st.regs[x], st.regs[d]);
                let name = Self::name_at(loaded, k);
                let ic = prepared.property_ic(f.insn);
                match obj.kind() {
                    ValueKind::Object(ob) => {
                        if ob.is_array() && name == "length" && ob.shorten(a.mc, v) {
                            return Ok(Flow::Next);
                        }
                        if ic.set(a.mc, ob, v, true) {
                            if let Some(slot) = ic.written() {
                                self.lookups.keep_written(ob, slot, prepared.property_name(self, f.insn, name));
                            }
                        } else if let Some(Accessor { set: Some(s), .. }) = ic.accessor(ob) {
                            if let Some(closure) = s.closure().filter(|_| !a.is_elsewhere(s)) {
                                ic.note_called(closure.func);
                            }
                            a.call(s.into(), obj, &[v])?;
                        } else if !ic.is_new() && let Some(s) = self.lookups.setter(a.mc, ob, prepared.property_name(self, f.insn, name)) {
                            a.call(s.into(), obj, &[v])?;
                        } else if Scope::proxy_of(ob).is_some() {
                            ic.meets_proxy(true);
                            a.put_named(obj, name, v, op == Op::SetNamed)?;
                        } else if !self.lookups.set_for(a.mc, ic, ob, prepared.property_name(self, f.insn, name), v) {
                            let number = prepared.property_name(self, f.insn, name);
                            let before = ic::Before::from(ob);
                            a.put_named(obj, name, v, op == Op::SetNamed)?;
                            ic.fill_set(a.mc, ob, name, before, true);
                            self.lookups.keep_stored(a.mc, ic, ob, number);
                            if ic.accessor(ob).is_some() {
                                self.lookups.keep(a, ic, number);
                            }
                        }
                    }
                    _ => a.put_named(obj, name, v, op == Op::SetNamed)?,
                }
            }
            Op::DefineNamed => {
                let v = st.regs[d];
                let name = Self::name_at(loaded, k);
                if let Some(ob) = st.regs[x].as_object() {
                    let ic = prepared.property_ic(f.insn);
                    if !ic.set(a.mc, ob, v, false) {
                        let (before, kind, slot) = (ic::Before::from(ob), j8framework::Places::kind(&ob.get()), ob.props().len());
                        a.define(ob, name, Property::data(v))?;
                        ic.fill_set(a.mc, ob, name, before, false);
                        if let Some(kind) = kind.filter(|_| ob.is_plain() && ob.props().len() == slot + 1 && ob.props().position(name) == Some(slot)) {
                            self.lookups.keep_added(ob, kind, slot, prepared.property_name(self, f.insn, name), j8framework::Places::NAME_DEFINED);
                        }
                    }
                }
            }
            Op::GetNamedSuper => {
                let name = Self::name_at(loaded, k);
                let above = st.regs[x].as_object().filter(|home| home.is_plain()).and_then(|home| home.proto());
                let number = self.lookups.name(name);
                if let Some(above) = above {
                    self.lookups.share(above, number, name);
                }
                let known = above.and_then(|above| self.lookups.near(above, number).or_else(|| self.lookups.get(a, &ic::Ic::default(), above, number)));
                st.regs[d] = match known {
                    Some(lookups::Found::Value(v)) => v,
                    _ => {
                        let key = a.string(name).into();
                        let base = a.super_proto(st.regs[x])?;
                        let v = a.super_get(base, key, st.regs[d])?;
                        if let (Some(above), None) = (above, known) {
                            let ic = ic::Ic::default();
                            ic.fill_get(a.mc, above, name);
                            self.lookups.keep(a, &ic, number);
                        }
                        v
                    }
                };
            }
            Op::GetKeyed if let Some(v) = self.lookups.private(st.regs[x], st.regs[y]) => st.regs[d] = v,
            Op::GetKeyed => {
                let (o, key) = (st.regs[x], st.regs[y]);
                let number = o.as_object().zip(key.as_number()).and_then(|(o, i)| Scope::typed_number(o, i));
                st.regs[d] = match number {
                    Some(n) => {
                        if let Some(o) = o.as_object() {
                            prepared.found_numbers(self, f.insn, o);
                        }
                        Value::Number(n)
                    }
                    None => match self.lookups.get_keyed(a, o, key) {
                        Some(lookups::Found::Value(v)) => v,
                        Some(lookups::Found::Getter(g)) => a.call(g.into(), o, &[])?,
                        None => {
                            prepared.found_other(f.insn, o);
                            a.get_keyed(o, key)?
                        }
                    },
                };
            }
            Op::SetKeyed | Op::SetKeyedSloppy if st.regs[x].as_object().is_some_and(|o| o.put_element(a.mc, st.regs[y], st.regs[d])) => {}
            Op::SetKeyed if self.lookups.set_private(a.mc, st.regs[x], st.regs[y], st.regs[d]) => {}
            Op::SetKeyed | Op::SetKeyedSloppy if a.typed_set_number(st.regs[x], st.regs[y], st.regs[d]) => {
                if let Some(o) = st.regs[x].as_object() {
                    prepared.found_numbers(self, f.insn, o);
                }
            }
            Op::SetKeyed | Op::SetKeyedSloppy if self.lookups.set_keyed(a, st.regs[x], st.regs[y], st.regs[d]) => {}
            Op::SetKeyed | Op::SetKeyedSloppy => {
                prepared.found_other(f.insn, st.regs[x]);
                let before = self.lookups.before_keyed(a, st.regs[x], st.regs[y]);
                a.put_keyed(st.regs[x], st.regs[y], st.regs[d], op == Op::SetKeyed)?;
                if let Some(before) = before {
                    self.lookups.keep_keyed(a, st.regs[x], st.regs[y], before);
                }
            }
            Op::SetInArrayLiteral if st.regs[x].as_object().zip(st.regs[y].as_number()).is_some_and(|(o, i)| o.put_new_element(a.mc, i, st.regs[d])) => {}
            Op::DefineKeyed if self.lookups.add_private(a, st.regs[x], st.regs[y], st.regs[d]) => {}
            Op::DefineKeyed | Op::DefineInLiteral | Op::SetInArrayLiteral | Op::DefineInLiteralNamed | Op::DefineKeyedNamed => {
                let (v, key) = (st.regs[d], st.regs[y]);
                if matches!(op, Op::DefineInLiteralNamed | Op::DefineKeyedNamed)
                    && let Some(fo) = v.as_object()
                {
                    a.set_function_name(fo, key, None)?;
                }
                if let Some(ob) = st.regs[x].as_object() {
                    a.define_keyed(ob, key, Property::data(v))?;
                }
            }
            Op::DeleteStrict | Op::DeleteSloppy => {
                let ok = a.delete_keyed(st.regs[x], st.regs[y])?;
                if op == Op::DeleteStrict && !ok {
                    return Err(a.throw(ErrorKind::Type, "Cannot delete a non-configurable property"));
                }
                st.regs[d] = Value::Bool(ok);
            }
            Op::In if self.lookups.private(st.regs[y], st.regs[x]).is_some() => st.regs[d] = Value::Bool(true),
            Op::In => {
                st.regs[d] = Value::Bool(match self.lookups.has_keyed(a, st.regs[y], st.regs[x]) {
                    Some(has) => has,
                    None => a.has_keyed(st.regs[y], st.regs[x])?,
                });
            }
            Op::InstanceOf => st.regs[d] = Value::Bool(a.instance_of_kept(st.regs[x], st.regs[y], self.lookups.places())?),
            // ---- globals, lookup slots, modules ----
            Op::LoadGlobal | Op::LoadGlobalTypeof => {
                let name = Self::name_at(loaded, w.imm32() as usize);
                st.regs[d] = self.global_load(a, prepared.global_ic(f.insn), name, op == Op::LoadGlobalTypeof)?;
            }
            Op::StoreGlobal | Op::StoreGlobalSloppy => {
                let name = Self::name_at(loaded, w.imm32() as usize);
                self.global_store(a, prepared.global_ic(f.insn), name, st.regs[d], op == Op::StoreGlobal)?;
            }
            Op::LoadLookup | Op::LoadLookupTypeof => {
                let name = Self::name_at(loaded, k);
                st.regs[d] = self.lookup_load(a, st.regs[x].as_context(), name, op == Op::LoadLookupTypeof, loaded.strict)?;
            }
            Op::StoreLookupStrict | Op::StoreLookupSloppy => {
                let name = Self::name_at(loaded, k);
                self.lookup_store(a, st.regs[x].as_context(), name, st.regs[d], op == Op::StoreLookupStrict)?;
            }
            Op::StoreLookupHoisting => {
                let name = Self::name_at(loaded, k);
                let env = self.declaration_context(st.regs[x].as_context());
                self.lookup_store(a, env, name, st.regs[d], false)?;
            }
            Op::InitializeLookupThis => {
                let Found::Slot(c, i, _) = self.lexical_slot(st.regs[x].as_context(), "this") else {
                    return Err(a.throw(ErrorKind::Reference, "Missing derived constructor this binding"));
                };
                if !matches!(c.load(i).kind(), ValueKind::Uninit) {
                    return Err(a.throw(ErrorKind::Reference, "Super constructor may only be called once"));
                }
                Env::set(c, a.mc, i, st.regs[d]);
            }
            Op::DeleteLookup => {
                let name = Self::name_at(loaded, k);
                st.regs[d] = Value::Bool(match self.lookup(a, st.regs[x].as_context(), name)? {
                    Found::Slot(..) | Found::Import(_) => false,
                    Found::Object(o) | Found::With(o) => a.delete(Value::Object(o), name)?,
                    Found::Nothing => true,
                });
            }
            Op::LoadModule => {
                let cell = w.imm32().cast_signed();
                if cell >= 0 {
                    return Err(a.throw(ErrorKind::Reference, "module export cells are context slots"));
                }
                st.regs[d] = self.import_value(a, &prepared.module, loaded.base, u16::try_from(-1 - cell).unwrap_or(u16::MAX))?;
            }
            Op::StoreModule => return Err(a.throw(ErrorKind::Type, "Assignment to constant variable.")),
            // ---- contexts ----
            Op::LoadContext => {
                let e = Self::context(a, st.regs[x])?;
                st.regs[d] = e.load(Self::env_index(w.b()));
            }
            Op::StoreContext => {
                let e = Self::context(a, st.regs[x])?;
                Env::set(e, a.mc, Self::env_index(w.b()), st.regs[d]);
            }
            Op::ContextUp => {
                let mut e = Self::context(a, st.regs[x])?;
                for _ in 0..w.b() {
                    e = e.parent.ok_or_else(|| a.throw(ErrorKind::Reference, "no outer context"))?;
                }
                st.regs[d] = Value::context(e);
            }
            Op::NewFunctionContext => {
                let (shape, n) = loaded.scope_shape(k).map_or((None, 0), |(s, n)| (Some(s), n as usize));
                let extension = loaded.extension.then(|| ObjectData::default().alloc(a.mc));
                let parent = st.regs[x].as_context();
                let made = Value::context(Env::context(a.mc, n, Value::Undefined, parent, shape, extension).alloc(a.mc));
                prepared.image(f.insn).note(a, made, parent);
                st.regs[d] = made;
            }
            Op::NewBlockContext => {
                let parent = st.regs[x].as_context();
                let made = loaded.block_context(a, k, parent);
                prepared.image(f.insn).note(a, made, parent);
                st.regs[d] = made;
            }
            Op::NewCatchContext => {
                let (shape, n) = loaded.scope_shape(k).map_or((None, 1), |(s, n)| (Some(s), (n as usize).max(1)));
                let e = Env::context(a.mc, n, Value::Undefined, st.regs[d].as_context(), shape, None).alloc(a.mc);
                Env::set(e, a.mc, 0, st.regs[x]);
                st.regs[d] = Value::context(e);
            }
            Op::NewWithContext => {
                let obj = st.regs[x].as_object();
                let shape = Some(self.with_shape());
                st.regs[d] = Value::context(Env::context(a.mc, 0, Value::Undefined, st.regs[d].as_context(), shape, obj).alloc(a.mc));
            }
            Op::ContextOf => st.regs[d] = st.regs[x].as_object().and_then(|o| o.closure()).and_then(|c| c.env).map_or(Value::Undefined, Value::context),
            Op::LoadNewTarget => st.regs[d] = f.new_target(&st.side, &st.regs),
            // ---- checks ----
            Op::CheckHole => {
                if matches!(st.regs[d].kind(), ValueKind::Uninit) {
                    return Err(Self::uninitialized(a, Self::name_at(loaded, w.imm32() as usize)));
                }
            }
            Op::CheckSuperCalled => {
                if matches!(st.regs[d].kind(), ValueKind::Uninit) {
                    const MESSAGE: &str = "Must call super constructor in derived class before accessing 'this' or returning from derived constructor";
                    let returns = loaded.bytecode().insns.get(f.insn + 1).is_some_and(|w| w.op() == Some(Op::Return));
                    return Err(if returns { self.refuse(a, st, ErrorKind::Reference, MESSAGE) } else { a.throw(ErrorKind::Reference, MESSAGE) });
                }
            }
            Op::CheckSuperNotCalled => {
                if !matches!(st.regs[d].kind(), ValueKind::Uninit) {
                    return Err(a.throw(ErrorKind::Reference, "Super constructor may only be called once"));
                }
            }
            Op::CheckSuperConstructor => {
                let c = st.regs[d];
                if !a.is_constructor(c) {
                    let what = a.describe(c);
                    return Err(a.throw(ErrorKind::Type, &alloc::format!("Super constructor {what} of anonymous class is not a constructor")));
                }
                self.lookups.keep_fine(c, core::ptr::from_ref(prepared).addr(), f.insn as u32);
            }
            // ---- operators with JS semantics only ----
            Op::TypeOf => st.regs[d] = a.unary(UnaryOp::Typeof, st.regs[x])?,
            Op::TestTypeOf => {
                let t = a.type_of(st.regs[x]);
                st.regs[d] = Value::Bool(TYPE_NAMES.get(usize::from(w.b())).is_some_and(|want| *want == t));
            }
            Op::TestNull => st.regs[d] = Value::Bool(matches!(st.regs[x].kind(), ValueKind::Null)),
            Op::TestUndefined => st.regs[d] = Value::Bool(st.regs[x].is_undefined()),
            Op::TestUndetectable => st.regs[d] = Value::Bool(st.regs[x].is_undetectable()),
            Op::ToBoolean => st.regs[d] = Value::Bool(a.to_boolean(st.regs[x])),
            Op::LogicalNot => st.regs[d] = Value::Bool(!a.to_boolean(st.regs[x])),
            Op::ToNumber => {
                let v = st.regs[x];
                st.regs[d] = if v.is_number() { v } else { a.to_number(v)?.into() };
            }
            Op::ToNumeric => {
                let v = st.regs[x];
                st.regs[d] = if v.is_number() {
                    v
                } else {
                    match a.to_numeric(v)? {
                        j8framework::Numeric::Number(n) => n.into(),
                        j8framework::Numeric::BigInt(b) => Value::BigInt(b),
                    }
                };
            }
            // The parts of a template are only joined later, which a number is as good for as its text.
            Op::ToString => {
                let v = st.regs[x];
                st.regs[d] = if matches!(v.kind(), ValueKind::String(_) | ValueKind::Number(_)) { v } else { a.to_string(v)?.into() };
            }
            Op::ToName => {
                let v = st.regs[x];
                // Register 0 has the function itself: it stands for none.
                st.regs[d] = match v.kind() {
                    ValueKind::Symbol(_) => v,
                    ValueKind::Number(_) | ValueKind::String(_) if y != 0 => v,
                    _ if y != 0 && st.regs[y].is_nullish() => return Err(a.no_properties(st.regs[y], v)),
                    _ => a.to_property_key(v)?.into(),
                };
            }
            Op::ToObject => st.regs[d] = a.to_object(st.regs[x])?.into(),
            // ---- branches on JS values ----
            Op::JumpIfTrue => branch(st, a.to_boolean(st.regs[x])),
            Op::JumpIfFalse => branch(st, !a.to_boolean(st.regs[x])),
            Op::JumpIfUndefined => branch(st, st.regs[x].is_undefined()),
            Op::JumpIfNotUndefined => branch(st, !st.regs[x].is_undefined()),
            Op::JumpIfNull => branch(st, matches!(st.regs[x].kind(), ValueKind::Null)),
            Op::JumpIfNotNull => branch(st, !matches!(st.regs[x].kind(), ValueKind::Null)),
            Op::JumpIfNullish => branch(st, st.regs[x].is_nullish()),
            Op::JumpIfNotNullish => branch(st, !st.regs[x].is_nullish()),
            Op::JumpIfReceiver => branch(st, st.regs[x].as_object().is_some()),
            // ---- calls and construction ----
            Op::Call => {
                let (argc, win) = (usize::from(w.a()), y);
                let (callee, this) = (st.regs[win], st.regs[win + 1]);
                Self::record_call(a.mc.owner(), prepared, f.insn, callee, this);
                if let Some(v) = Self::quickly(a, st, callee, this, win + 2, argc) {
                    st.regs[d] = v;
                    return Self::served(budget, Ok(Flow::Next));
                }
                if self.call_in_place(a, st, callee, this, argc, win, d) {
                    return Ok(Flow::Turn);
                }
                return Self::served(budget, self.call_from(a, st, callee, this, Args::Regs { first: win + 2, count: argc }, win, d));
            }
            Op::CallNamed => {
                let (argc, win) = (usize::from(w.a()), y);
                let receiver = st.regs[win + 1];
                let callee = self.get_named(a, loaded, prepared, f.insn, receiver, usize::from(w.d()))?;
                st.regs[win] = callee;
                Self::record_call(a.mc.owner(), prepared, f.insn, callee, receiver);
                if let Some(v) = Self::quickly(a, st, callee, receiver, win + 2, argc) {
                    st.regs[win] = v;
                    return Self::served(budget, Ok(Flow::Next));
                }
                if self.call_in_place(a, st, callee, receiver, argc, win, win) {
                    return Ok(Flow::Turn);
                }
                return Self::served(budget, self.call_from(a, st, callee, receiver, Args::Regs { first: win + 2, count: argc }, win, win));
            }
            Op::CallGlobal => {
                let (argc, win) = (usize::from(w.a()), y);
                let name = Self::name_at(loaded, usize::from(w.d()));
                let callee = self.global_load(a, prepared.global_ic(f.insn), name, false)?;
                st.regs[win] = callee;
                st.regs[win + 1] = Value::Undefined;
                Self::record_call(a.mc.owner(), prepared, f.insn, callee, Value::Undefined);
                return Self::served(budget, self.call_from(a, st, callee, Value::Undefined, Args::Regs { first: win + 2, count: argc }, win, win));
            }
            Op::CallSpread => {
                let (argc, win) = (usize::from(w.a()), y);
                let (callee, this) = (st.regs[win], st.regs[win + 1]);
                if let Some(count) = Self::spread_in_place(a, &mut st.regs, win + 2, argc, usize::MAX) {
                    return Self::served(budget, self.call_from(a, st, callee, this, Args::Regs { first: win + 2, count }, win, d));
                }
                let args = Self::spread_args(a, st, win + 2, argc)?;
                return Self::served(budget, self.call_from(a, st, callee, this, Args::Values(&args), win, d));
            }
            Op::CallSpreadAmid => {
                let (amid, win) = (Amid::of(w.a()), y);
                let (callee, this) = (st.regs[win], st.regs[win + 1]);
                if let Some(count) = Self::spread_amid(a, &mut st.regs, win + 2, amid, usize::MAX) {
                    return Self::served(budget, self.call_from(a, st, callee, this, Args::Regs { first: win + 2, count }, win, d));
                }
                let args = Self::amid_args(a, st, win + 2, amid, || None)?;
                return Self::served(budget, self.call_from(a, st, callee, this, Args::Values(&args), win, d));
            }
            Op::CallArguments | Op::ApplyArguments => {
                let (argc, win) = (usize::from(w.a()), y);
                let applies = op == Op::ApplyArguments;
                if let Some(count) = Self::pass_on(a, &f, st, win, argc, applies, usize::MAX) {
                    let (callee, this) = (st.regs[win], st.regs[win + 1]);
                    return Self::served(budget, self.call_from(a, st, callee, this, Args::Regs { first: win + 2, count }, win, d));
                }
                let last = win + 1 + argc;
                let from = st.regs[last].as_number().unwrap_or_default();
                st.regs[last] = self.given_object(a, st, from as i32)?;
                let (callee, this) = (st.regs[win], st.regs[win + 1]);
                if applies {
                    return Self::served(budget, self.call_from(a, st, callee, this, Args::Regs { first: win + 2, count: argc }, win, d));
                }
                let args = Self::spread_args(a, st, win + 2, argc)?;
                return Self::served(budget, self.call_from(a, st, callee, this, Args::Values(&args), win, d));
            }
            Op::Construct | Op::ConstructSpread => {
                let (argc, win) = (usize::from(w.a()), y);
                let (class, new_target) = (st.regs[win], st.regs[win + 1]);
                let callee = self.maker(class);
                st.regs[win] = callee;
                if op == Op::Construct {
                    Self::record_call(a.mc.owner(), prepared, f.insn, callee, new_target);
                }
                let spread;
                let placed = if op == Op::ConstructSpread { Self::spread_in_place(a, &mut st.regs, win + 2, argc, usize::MAX) } else { None };
                let args = if let Some(count) = placed {
                    Args::Regs { first: win + 2, count }
                } else if op == Op::ConstructSpread {
                    spread = Self::spread_args(a, st, win + 2, argc)?;
                    Args::Values(&spread)
                } else {
                    Args::Regs { first: win + 2, count: argc }
                };
                let level = st.frames.len();
                let flow = self.construct_from(a, st, callee, args, new_target, win, d);
                if op == Op::Construct && let Some(f) = st.frames.get(level).filter(|f| flow.is_ok() && f.construct) {
                    let f = *f;
                    let of = callee.as_object().and_then(|o| o.closure()).map(|closure| self.code(&closure));
                    if let Some(of) = of && of.constructs_lean(of.prepared()) {
                        let made = Some(f.constructed(&st.side, &st.regs)).filter(|_| !of.derived);
                        prepared.image(st.frames[level - 1].insn).note_new(a, made, [class, new_target], callee);
                    }
                }
                return Self::served(budget, flow);
            }
            Op::ConstructArguments => {
                let (argc, win) = (usize::from(w.a()), y);
                let (callee, new_target) = (st.regs[win], st.regs[win + 1]);
                if let Some(count) = Self::pass_on(a, &f, st, win, argc, false, usize::MAX) {
                    return Self::served(budget, self.construct_from(a, st, self.maker(callee), Args::Regs { first: win + 2, count }, new_target, win, d));
                }
                let last = win + 1 + argc;
                let from = st.regs[last].as_number().unwrap_or_default();
                st.regs[last] = self.given_object(a, st, from as i32)?;
                let args = Self::spread_args(a, st, win + 2, argc)?;
                return Self::served(budget, self.construct_from(a, st, callee, Args::Values(&args), new_target, win, d));
            }
            Op::ConstructForward => {
                let win = y;
                let (callee, new_target) = (st.regs[win], st.regs[win + 1]);
                let args = f.args(&st.side);
                return Self::served(budget, self.construct_from(a, st, callee, Args::Values(&args), new_target, win, d));
            }
            Op::FindConstructor => {
                let parent = match st.regs[x].as_object() {
                    Some(fo) => a.get_prototype_of(fo)?.map_or(Value::Null, Value::Object),
                    None => Value::Null,
                };
                st.regs[d] = Value::Bool(false);
                st.regs[d + 1] = parent;
            }
            Op::CallRuntime => {
                let (argc, win) = (usize::from(w.a()), y);
                let rt = Runtime::from_u16(w.d()).ok_or_else(|| a.throw(ErrorKind::Type, "unknown runtime function"))?;
                let made = match rt {
                    Runtime::JoinTemplate => Some(a.join_template(&mut st.regs[win..win + argc])?),
                    Runtime::ArraysArePlain => Some(a.arrays_are_plain(&self.lookups.walk).map_or(Value::Undefined, Value::Object)),
                    Runtime::TakeElements => {
                        let of = st.regs[win];
                        Some(a.take_elements(of, &mut st.regs[win + 1..win + argc], &self.lookups.walk).into())
                    }
                    Runtime::StepEntry => Some(match a.step_entry(st.regs[win], st.regs[win + 1], &self.lookups.walk)? {
                        Some(Some(entry)) => {
                            st.regs[win + 1..win + 3].copy_from_slice(&entry);
                            Value::Bool(false)
                        }
                        Some(None) => Value::Bool(true),
                        None => Value::Undefined,
                    }),
                    Runtime::ListAmid => Some({
                        let amid = Amid::of(w.a());
                        if let Some(count) = Self::spread_amid(a, &mut st.regs, win, amid, usize::MAX) {
                            a.array_from_slice(&st.regs[win..win + count]).into()
                        } else {
                            let list = Self::amid_args(a, st, win, amid, || self.source_name(st, crate::naming::whole))?;
                            a.array_from_slice(&list).into()
                        }
                    }),
                    Runtime::AppendElements => Some(a.append_elements(st.regs[win], st.regs[win + 1], st.regs[win + 2])),
                    _ => None,
                };
                if let Some(made) = made {
                    st.regs[win] = made;
                    // As for `Op::Add`.
                    return Self::served(budget, Ok(Flow::Next));
                }
                // Most have few.
                let (mut few, many) = ([Value::Undefined; 4], (argc > 4).then(|| st.regs[win..win + argc].to_vec()));
                let args = match &many {
                    Some(many) => &many[..],
                    None => {
                        few[..argc].copy_from_slice(&st.regs[win..win + argc]);
                        &few[..argc]
                    }
                };
                if rt == Runtime::LoadLookupSlotForCall {
                    let name = alloc::string::String::from(&**a.to_string(args.first().copied().unwrap_or_default())?);
                    let env = args.get(1).and_then(|c| c.as_context());
                    let (callee, receiver) = self.lookup_for_call(a, env, &name, loaded.strict)?;
                    st.regs[win] = callee;
                    st.regs[win + 1] = receiver;
                } else {
                    st.regs[win] = self.runtime(a, loaded, rt, args)?;
                }
            }
            Op::CallIntrinsic => {
                let (argc, win) = (usize::from(w.a()), y);
                let i = u8::try_from(w.d()).ok().and_then(Intrinsic::from_u8).ok_or_else(|| a.throw(ErrorKind::Type, "unknown intrinsic"))?;
                let args = st.regs[win..win + argc].to_vec();
                st.regs[win] = if i == Intrinsic::GetImportMetaObject { self.import_meta(a, loaded.base)? } else { self.intrinsic(a, i, &args)? };
            }
            Op::CallJsRuntime => {
                let (argc, win) = (usize::from(w.a()), y);
                let list = st.regs[win..win + argc].to_vec();
                let arg = |i: usize| list.get(i).copied().unwrap_or_default();
                return match u8::try_from(w.d()).ok().and_then(NativeContextIndex::from_u8) {
                    Some(NativeContextIndex::ReflectApply) => {
                        let args = a.list_from_array_like(arg(2))?;
                        Self::served(budget, self.call_from(a, st, arg(0), arg(1), Args::Values(&args), win, win))
                    }
                    Some(NativeContextIndex::ReflectConstruct) => {
                        let args = a.list_from_array_like(arg(1))?;
                        let new_target = if list.len() > 2 { arg(2) } else { arg(0) };
                        Self::served(budget, self.construct_from(a, st, arg(0), Args::Values(&args), new_target, win, win))
                    }
                    _ => Err(a.throw(ErrorKind::Type, "unsupported native context function")),
                };
            }
            // ---- iteration and generators ----
            Op::GetIterator => st.regs[d] = self.iterator_of(a, st, st.regs[x])?,
            Op::IteratorStart => {
                if w.b() == 1 {
                    // Elements that are in registers.
                    if let Some(proto) = a.walks_parts(&self.lookups.walk) {
                        st.regs[d] = proto.into();
                        st.regs[d + 3] = Value::Number(0.0);
                    } else {
                        st.regs[d + 3] = Value::Undefined;
                    }
                    return Ok(Flow::Next);
                }
                let of = st.regs[x];
                let plain = a.walks_plainly(of, &self.lookups.walk);
                st.regs[d] = if plain { of } else { self.iterator_of(a, st, of)? };
                st.regs[d + 3] = if plain { Value::Number(0.0) } else { Value::Undefined };
            }
            Op::IteratorNext => {
                let step = match st.regs[x + 3].as_number() {
                    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "an index")]
                    Some(index) => {
                        let v = a.array_values_step(st.regs[x], index as usize)?;
                        st.regs[x + 3] = Value::Number(index + 1.0);
                        Some(v)
                    }
                    None => a.builtin_step(st.regs[x], st.regs[x + 1]).transpose()?,
                };
                match step {
                    Some(v) => {
                        st.regs[d] = v.unwrap_or_default();
                        st.regs[y] = v.is_none().into();
                    }
                    None => st.regs[y] = Value::Undefined,
                }
            }
            Op::IteratorReturn => {
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "an index")]
                let index = st.regs[x + 3].as_number().unwrap_or(0.0) as usize;
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a number of registers")]
                let parts = st.regs[x + 1].as_number().map_or(0, |count| count as usize);
                if parts > 0 && !a.none_returns() {
                    st.regs[x] = a.array(st.regs[x - parts..x].to_vec()).into();
                }
                let (iterator, method) = a.array_values_return(st.regs[x], index)?;
                if let Some(iterator) = iterator {
                    st.regs[x] = iterator;
                    st.regs[x + 3] = Value::Undefined;
                }
                st.regs[d] = method;
            }
            Op::ForInEnumerate => st.regs[d] = a.for_in_keys(st.regs[x])?.into(),
            Op::ForInPrepare => {
                let keys = st.regs[x];
                let len = keys.as_object().map_or(0, |k| k.elements().len());
                st.regs[d] = keys;
                st.regs[d + 1] = keys;
                st.regs[d + 2] = Value::Number(len as f64);
            }
            Op::ForInNext => {
                let receiver = st.regs[x];
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "an index")]
                let i = st.regs[y + 3].as_number().unwrap_or(0.0) as usize;
                let key = st.regs[y + 1].as_object().and_then(|keys| keys.elements().get(i)).unwrap_or_default();
                let still = self.lookups.has_own(a, receiver, key) || a.for_in_still(receiver, key)?;
                st.regs[d] = if still { key } else { Value::Undefined };
            }
            Op::JumpIfForInDone => {
                let (i, n) = (st.regs[x].as_number().unwrap_or(0.0), st.regs[y].as_number().unwrap_or(0.0));
                branch(st, i >= n);
            }
            Op::SuspendGenerator => {
                let Some(co) = st.regs[x].as_object() else { unreachable!("a generator object") };
                let live = usize::from(w.b());
                let saved = &st.regs[base..base + live];
                let continuation = u32::try_from(f.pc).unwrap_or(u32::MAX);
                Self::coroutine_mut(a, co, |c| {
                    c.frame.regs.clear();
                    c.frame.regs.extend_from_slice(saved);
                    c.frame.context = None;
                    c.frame.continuation = continuation;
                    c.state = j8framework::CoroutineState::Suspended;
                });
                let v = st.regs[d];
                return Ok(st.returned(v));
            }
            Op::ResumeGenerator => {
                let Some(co) = st.regs[x].as_object() else { unreachable!("a generator object") };
                let input = Self::coroutine(co, |c| {
                    let saved = &c.frame.regs;
                    st.regs[base..base + saved.len()].copy_from_slice(saved);
                    c.input
                });
                st.regs[d] = input;
            }
            Op::GeneratorSwitch => {
                if let Some(co) = st.regs[x].as_object().filter(|o| o.on_coroutine(|_| ()).is_some()) {
                    let continuation = Self::coroutine(co, |c| c.frame.continuation);
                    st.f_mut().pc = continuation as usize;
                }
            }
            // ---- exceptions ----
            Op::Throw => return Err(a.throw_value(st.regs[x])),
            Op::ReThrow => {
                let v = st.regs[x];
                // Something else was thrown and caught in between.
                if self.thrower_of(v).is_none() {
                    self.note_thrower(st, v);
                }
                return Err(a.rethrow(v));
            }
            Op::SwapPendingMessage => {
                let pending = core::mem::replace(&mut st.message, st.regs[x]);
                st.regs[d] = pending;
            }
            op => return Err(a.throw(ErrorKind::Syntax, &alloc::format!("{} is not supported by the interpreter", op.spec().mnemonic()))),
        }
        if history && !branchy {
            let result = ic::TypeHistory::of(st.regs[d]);
            let overflow = operands == ic::TypeHistory::INT32 && result == ic::TypeHistory::F64;
            prepared.type_history(f.insn).record(result | if overflow { ic::TypeHistory::OVERFLOW } else { 0 });
        }
        Ok(Flow::Next)
    }

    /// Call feedback (Discussion #153, 6d).
    #[inline]
    fn record_call(here: u16, prepared: &ExecutionData, pc: usize, callee: Value<'_>, this: Value<'_>) {
        if let Some(ic) = prepared.call_ic(pc) {
            ic.record(here, callee, this);
        }
    }

    /// A loop instruction took its back edge: the counter tier-up reads.
    #[inline]
    fn count_loop(prepared: &ExecutionData, pc: usize) -> u32 {
        let c = prepared.loop_counter(pc);
        let n = c.get().saturating_add(1);
        c.set(n);
        n
    }

    /// What [`Op::JumpLoop`] does while there is nothing to look at. False, and nothing done, if there is.
    #[expect(clippy::inline_always, reason = "see `Self::step_short`")]
    #[inline(always)]
    fn loop_short(&self, prepared: &ExecutionData, f: &mut Frame, w: Insn) -> bool {
        let goes = !prepared.heat.is_made() && self.stays_cold(prepared);
        if goes {
            Self::count_loop(prepared, f.insn);
            f.pc = f.insn.wrapping_add_signed(w.off().into());
        }
        goes
    }

    fn back_edge<'scope>(&self, a: &mut Scope<'scope, '_>, st: &State<'scope>, budget: &mut Budget<'_>) -> Flow<'scope> {
        if budget.tick <= 0 {
            self.sample(st);
        }
        match self.halts(a, budget) {
            Halt::Pause => Flow::Pause,
            Halt::Collected => Flow::Frame,
            Halt::Go => Flow::Next,
        }
    }

    fn binary<'scope>(a: &mut Scope<'scope, '_>, op: BinaryOp, l: Value<'scope>, r: Value<'scope>) -> Result<Value<'scope>, Error> {
        match (l.as_number(), r.as_number()) {
            (Some(x), Some(y)) => Ok(op.numbers(x, y).into()),
            _ => a.binary(op, l, r),
        }
    }

    /// Whether there is a short way for the operation: [`Self::step_short`].
    pub(crate) const fn is_short(op: Op) -> bool {
        matches!(
            op,
            Op::Mov
                | Op::LoadInt
                | Op::LoadConst
                | Op::LoadUndefined
                | Op::Sub
                | Op::AddImm
                | Op::Seq
                | Op::Sne
                | Op::LooseEq
                | Op::JumpIfEq
                | Op::JumpIfNe
                | Op::JumpIfLt
                | Op::JumpIfNotLt
                | Op::Slt
                | Op::Sle
                | Op::Sgt
                | Op::Sge
                | Op::Jump
                | Op::JumpIfLe
                | Op::JumpIfGt
                | Op::JumpIfGe
                | Op::JumpIfNotLe
                | Op::JumpIfNotGt
                | Op::JumpIfNotGe
                | Op::JumpIfEqImm
                | Op::JumpIfNeImm
                | Op::JumpIfLtImm
                | Op::JumpIfLeImm
                | Op::JumpIfGtImm
                | Op::JumpIfGeImm
                | Op::JumpIfNotLtImm
                | Op::JumpIfNotLeImm
                | Op::JumpIfNotGtImm
                | Op::JumpIfNotGeImm
                | Op::JumpIfTrue
                | Op::JumpIfFalse
                | Op::LogicalNot
                | Op::ContextOf
                | Op::ContextUp
                | Op::GetNamed
                | Op::SetNamed
                | Op::SetNamedSloppy
                | Op::DefineNamed
                | Op::GetKeyed
                | Op::LoadContext
                | Op::StoreContext
                | Op::LoadNull
                | Op::LoadTrue
                | Op::LoadFalse
                | Op::LoadHole
                | Op::Add
                | Op::Mul
                | Op::Div
                | Op::Mod
                | Op::Shl
                | Op::Sar
                | Op::Shr
                | Op::ShlImm
                | Op::SarImm
                | Op::ShrImm
                | Op::XorImm
                | Op::Neg
                | Op::And
                | Op::Or
                | Op::Xor
                | Op::AndImm
                | Op::OrImm
                | Op::Call
                | Op::CallNamed
                | Op::Return
                | Op::JumpLoop
                | Op::LoopInc
                | Op::TypeOf
                | Op::TestNull
                | Op::TestUndefined
                | Op::LoadGlobal
                | Op::LoadGlobalTypeof
                | Op::CheckHole
                | Op::JumpIfUndefined
                | Op::JumpIfNotUndefined
                | Op::JumpIfNull
                | Op::JumpIfNotNull
                | Op::JumpIfNullish
                | Op::JumpIfNotNullish
                | Op::JumpIfForInDone
        )
    }

    /// Does what the operation does in its most common case, which calls no function: a handler with nothing else has no registers to save. False, and
    /// nothing done, in all others. As with [`Self::step_op`] the operation is a constant in each copy.
    #[expect(clippy::inline_always, reason = "one copy per instruction is the point: OP is a constant in each")]
    #[inline(always)]
    fn step_short<'scope, const OP: u16>(a: &Scope<'scope, '_>, f: &mut Frame, regs: &Window<'scope>, prepared: &ExecutionData, w: Insn) -> bool {
        let insn = f.insn;
        let (x, y) = (w.a(), w.b());
        let branch = |f: &mut Frame, take: bool| {
            if take {
                // Before the first instruction is where there is none, as after the last.
                f.pc = insn.wrapping_add_signed(w.off().into());
            }
        };
        let numbers = |regs: &Window<'scope>| Some((regs.get(x).as_number()?, regs.get(y).as_number()?));
        let with_imm = |regs: &Window<'scope>| Some((regs.get(x).as_number()?, f64::from(w.b().cast_signed())));
        // What the operations on bits take a number for: the last bits of it, if it is whole and not too large.
        let whole = |v: Value<'scope>| v.as_number().and_then(|x| Some(x as i64).filter(|&i| i as f64 == x && i != i64::MAX).map(|i| i as i32));
        let bits = |regs: &Window<'scope>| Some((whole(regs.get(x))?, whole(regs.get(y))?));
        let bits_imm = |regs: &Window<'scope>| Some((whole(regs.get(x))?, i32::from(w.imm16())));
        let value = match const { Self::op_of(OP) } {
            Op::Mov => Some(regs.get(x)),
            Op::LoadInt => Some(Value::Number(f64::from(w.imm32().cast_signed()))),
            Op::LoadUndefined => Some(Value::Undefined),
            Op::LoadConst => prepared.strings.get(w.imm32() as usize).and_then(j8framework::KeptString::get).map(Value::from),
            Op::LoadNull => Some(Value::Null),
            Op::LoadTrue => Some(Value::Bool(true)),
            Op::LoadFalse => Some(Value::Bool(false)),
            Op::LoadHole => Some(Value::Uninit),
            Op::Add => numbers(regs).map(|(x, y)| Value::Number(x + y)),
            Op::Sub => numbers(regs).map(|(x, y)| Value::Number(x - y)),
            Op::Mul => numbers(regs).map(|(x, y)| Value::Number(x * y)),
            Op::Div => numbers(regs).map(|(x, y)| Value::Number(x / y)),
            Op::Mod => numbers(regs).map(|(x, y)| Value::Number(BinaryOp::Rem.numbers(x, y))),
            Op::Neg => regs.get(x).as_number().map(|x| Value::Number(-x)),
            // A wrapping shift uses the low five bits of the count. Non-integers
            // and operands outside the exact conversion fall back to step_op.
            Op::Shl => bits(regs).map(|(x, y)| Value::Number(x.wrapping_shl(y.cast_unsigned()).into())),
            Op::Sar => bits(regs).map(|(x, y)| Value::Number(x.wrapping_shr(y.cast_unsigned()).into())),
            Op::Shr => bits(regs).map(|(x, y)| Value::Number(x.cast_unsigned().wrapping_shr(y.cast_unsigned()).into())),
            Op::ShlImm => bits_imm(regs).map(|(x, y)| Value::Number(x.wrapping_shl(y.cast_unsigned()).into())),
            Op::SarImm => bits_imm(regs).map(|(x, y)| Value::Number(x.wrapping_shr(y.cast_unsigned()).into())),
            Op::ShrImm => bits_imm(regs).map(|(x, y)| Value::Number(x.cast_unsigned().wrapping_shr(y.cast_unsigned()).into())),
            Op::XorImm => bits_imm(regs).map(|(x, y)| Value::Number((x ^ y).into())),
            Op::And => bits(regs).map(|(x, y)| Value::Number((x & y).into())),
            Op::Or => bits(regs).map(|(x, y)| Value::Number((x | y).into())),
            Op::Xor => bits(regs).map(|(x, y)| Value::Number((x ^ y).into())),
            Op::AndImm => bits_imm(regs).map(|(x, y)| Value::Number((x & y).into())),
            Op::OrImm => bits_imm(regs).map(|(x, y)| Value::Number((x | y).into())),
            Op::AddImm => regs.get(x).as_number().map(|x| Value::Number(x + f64::from(w.imm16()))),
            Op::Seq => regs.get(x).plainly_equals(regs.get(y)).map(Value::Bool),
            Op::Sne => regs.get(x).plainly_equals(regs.get(y)).map(|is| Value::Bool(!is)),
            Op::LooseEq => {
                let (l, r) = (regs.get(x), regs.get(y));
                Self::nullish_equals(l, r).or_else(|| if l.same_type(r) { l.plainly_equals(r) } else { None }).map(Value::Bool)
            }
            Op::Slt => numbers(regs).map(|(x, y)| Value::Bool(x < y)),
            Op::Sle => numbers(regs).map(|(x, y)| Value::Bool(x <= y)),
            Op::Sgt => numbers(regs).map(|(x, y)| Value::Bool(x > y)),
            Op::Sge => numbers(regs).map(|(x, y)| Value::Bool(x >= y)),
            Op::TypeOf => a.known_type(regs.get(x)),
            Op::TestNull => Some(Value::Bool(matches!(regs.get(x).kind(), ValueKind::Null))),
            Op::TestUndefined => Some(Value::Bool(regs.get(x).is_undefined())),
            Op::LoadGlobal | Op::LoadGlobalTypeof => prepared.global_ic(insn).get_near(&a.context.script_scope),
            Op::LogicalNot => regs.get(x).plainly_true().map(|is| Value::Bool(!is)),
            Op::ContextOf => Some(regs.get(x).as_object().and_then(|o| o.closure()).and_then(|c| c.env).map_or(Value::Undefined, Value::context)),
            Op::ContextUp => (0..w.b()).try_fold(regs.get(x).as_context(), |e, _| Some(e?.parent)).flatten().map(Value::context),
            Op::GetNamed => {
                // SAFETY: it is the running instruction.
                let ic = unsafe { prepared.property_ic_here(insn) };
                let from = regs.get(x);
                match from.as_object() {
                    Some(o) => ic.get_near(o).or_else(|| if ic.met_list() { o.get().length_near().map(|n| Value::Number(n.into())) } else { None }),
                    None => from.as_string().and_then(|s| ic.text_near(&s, a.context.string_proto)),
                }
            }
            Op::GetKeyed => {
                let (from, at) = (regs.get(x), regs.get(y));
                at.as_number().and_then(|i| match from.as_object() {
                    Some(o) => o.get().element_near(i),
                    // `letter_near` takes a number with a fraction too.
                    None if (i as i64) as f64 == i => a.context.chars.get(usize::from(from.as_string()?.letter_near(i)?)).map(|&s| s.into()),
                    None => None,
                })
            }
            Op::LoadContext => regs.get(x).as_context().map(|e| e.load(Self::env_index(w.b()))),
            // These have no result.
            Op::CheckHole => return !matches!(regs.get(w.d()).kind(), ValueKind::Uninit),
            Op::SetNamed | Op::SetNamedSloppy => {
                // SAFETY: it is the running instruction.
                return regs.get(x).as_object().is_some_and(|o| unsafe { prepared.property_ic_here(insn) }.set_near::<true>(a.mc, o, regs.get(w.d())));
            }
            Op::DefineNamed => {
                // SAFETY: as above.
                return regs.get(x).as_object().is_some_and(|o| unsafe { prepared.property_ic_here(insn) }.set_near::<false>(a.mc, o, regs.get(w.d())));
            }
            Op::StoreContext => {
                let Some(e) = regs.get(x).as_context() else { return false };
                Env::set(e, a.mc, Self::env_index(w.b()), regs.get(w.d()));
                return true;
            }
            op => {
                let take = match op {
                    Op::JumpIfEq => regs.get(x).plainly_equals(regs.get(y)),
                    Op::JumpIfNe => regs.get(x).plainly_equals(regs.get(y)).map(|is| !is),
                    Op::Jump => Some(true),
                    Op::JumpIfTrue => regs.get(x).plainly_true(),
                    Op::JumpIfFalse => regs.get(x).plainly_true().map(|is| !is),
                    Op::JumpIfUndefined => Some(regs.get(x).is_undefined()),
                    Op::JumpIfNotUndefined => Some(!regs.get(x).is_undefined()),
                    Op::JumpIfNull => Some(matches!(regs.get(x).kind(), ValueKind::Null)),
                    Op::JumpIfNotNull => Some(!matches!(regs.get(x).kind(), ValueKind::Null)),
                    Op::JumpIfNullish => Some(regs.get(x).is_nullish()),
                    Op::JumpIfNotNullish => Some(!regs.get(x).is_nullish()),
                    Op::JumpIfLt => numbers(regs).map(|(x, y)| x < y),
                    Op::JumpIfLe => numbers(regs).map(|(x, y)| x <= y),
                    Op::JumpIfGt => numbers(regs).map(|(x, y)| x > y),
                    Op::JumpIfGe => numbers(regs).map(|(x, y)| x >= y),
                    Op::JumpIfForInDone => numbers(regs).map(|(i, n)| i >= n),
                    // Neither is so for what is not a number.
                    Op::JumpIfNotLt => numbers(regs).map(|(x, y)| !(x < y)),
                    Op::JumpIfNotLe => numbers(regs).map(|(x, y)| !(x <= y)),
                    Op::JumpIfNotGt => numbers(regs).map(|(x, y)| !(x > y)),
                    Op::JumpIfNotGe => numbers(regs).map(|(x, y)| !(x >= y)),
                    Op::JumpIfEqImm => with_imm(regs).map(|(x, y)| x == y),
                    Op::JumpIfNeImm => with_imm(regs).map(|(x, y)| x != y),
                    Op::JumpIfLtImm => with_imm(regs).map(|(x, y)| x < y),
                    Op::JumpIfLeImm => with_imm(regs).map(|(x, y)| x <= y),
                    Op::JumpIfGtImm => with_imm(regs).map(|(x, y)| x > y),
                    Op::JumpIfGeImm => with_imm(regs).map(|(x, y)| x >= y),
                    Op::JumpIfNotLtImm => with_imm(regs).map(|(x, y)| !(x < y)),
                    Op::JumpIfNotLeImm => with_imm(regs).map(|(x, y)| !(x <= y)),
                    Op::JumpIfNotGtImm => with_imm(regs).map(|(x, y)| !(x > y)),
                    Op::JumpIfNotGeImm => with_imm(regs).map(|(x, y)| !(x >= y)),
                    _ => None,
                };
                let Some(take) = take else { return false };
                branch(f, take);
                return true;
            }
        };
        let Some(v) = value else { return false };
        regs.set(w.d(), v);
        true
    }

    /// Whether [`Self::step_light`] knows the operation.
    pub(crate) const fn is_light(op: Op) -> bool {
        matches!(op, Op::GetNamed | Op::GetKeyed | Op::Add | Op::SetKeyed | Op::SetKeyedSloppy | Op::ForInNext)
    }

    /// What the operation gives in the case that comes next after that of [`Self::step_short`], which may call functions, but none that runs a script or
    /// throws. None, and nothing done, in all others. What has no result gives what is in its `d`.
    #[inline]
    fn step_light<'scope, const OP: u16>(&self, a: &Scope<'scope, '_>, insn: usize, regs: &Window<'scope>, prepared: &ExecutionData, w: Insn) -> Option<Value<'scope>> {
        let (x, y) = (regs.get(w.a()), regs.get(w.b()));
        match const { Self::op_of(OP) } {
            Op::GetNamed => {
                let ic = prepared.property_ic(insn);
                let Some(o) = x.as_object() else {
                    // An instruction that meets texts and objects by turns.
                    x.as_string()?;
                    return ic.string_value(a.context.string_proto).or_else(|| self.lookups.known_of_primitive(a, x, prepared.known_name(insn)));
                };
                // Mostly it is an object of another shape than the last one.
                if ic.knows(o)
                    && let Some(found) = self.lookups.near(o, prepared.known_name(insn))
                {
                    return found.value();
                }
                ic.get(o)
            }
            Op::GetKeyed if y.as_string().is_some() && x.as_object().is_some() => self.lookups.get_keyed(a, x, y)?.value(),
            Op::Add => a.add_texts(x, y),
            Op::SetKeyed | Op::SetKeyedSloppy => {
                let v = regs.get(w.d());
                (y.as_string().is_some() && self.lookups.set_keyed(a, x, y, v)).then_some(v)
            }
            Op::ForInNext => {
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "an index")]
                let i = regs.get(w.b() + 3).as_number()? as usize;
                let key = regs.get(w.b() + 1).as_object()?.elements().get(i)?;
                self.lookups.has_own(a, x, key).then_some(key)
            }
            _ => None,
        }
    }

    /// `==`, if one of them is null or undefined.
    #[expect(clippy::inline_always, reason = "as `step_short`")]
    #[inline(always)]
    fn nullish_equals(l: Value<'_>, r: Value<'_>) -> Option<bool> {
        (l.is_undetectable() || r.is_undetectable()).then(|| l.is_undetectable() == r.is_undetectable())
    }

    #[inline]
    fn compare<'scope>(a: &mut Scope<'scope, '_>, op: CompareOp, l: Value<'scope>, r: Value<'scope>) -> Result<bool, Error> {
        match (l.as_number(), r.as_number()) {
            (Some(x), Some(y)) => Ok(op.numbers(x, y)),
            _ if op == CompareOp::StrictEq => Ok(l.strictly_equals(r)),
            _ if op == CompareOp::Eq && let Some(equal) = Self::nullish_equals(l, r) => Ok(equal),
            _ if op == CompareOp::Eq && l.same_type(r) => Ok(l.strictly_equals(r)),
            _ => a.compare(op, l, r),
        }
    }

    /// The 16-bit immediate of a compare-and-branch, as a number.
    fn imm<'scope>(w: Insn) -> Value<'scope> {
        Value::Number(f64::from(w.b().cast_signed()))
    }

    fn context<'scope>(a: &Scope<'scope, '_>, v: Value<'scope>) -> Result<j8framework::JsEnv<'scope>, Error> {
        v.as_context().ok_or_else(|| a.throw(ErrorKind::Reference, "no context"))
    }

    fn with_shape(&self) -> ShapeId {
        self.with_shape.get().unwrap_or_else(|| {
            let id = ShapeId(u32::try_from(self.context_shapes.push(ContextShape { kind: ContextKind::With, names: alloc::boxed::Box::new([]) })).expect("fewer than 2^32 context shapes"));
            self.with_shape.set(Some(id));
            id
        })
    }

    /// The value of pool constant `k`; a constant that is not a JS value (a class, declarations…) is its own index.
    pub(crate) fn pool_value<'scope>(a: &Scope<'scope, '_>, loaded: &Loaded, k: usize) -> Value<'scope> {
        match loaded.bytecode().constants.get(k) {
            Some(Constant::String(s)) => a.constant_string(&loaded.prepared().strings[k], s).into(),
            Some(Constant::Utf16(u)) => a.constant_units(&loaded.prepared().strings[k], u).into(),
            Some(c @ (Constant::Number(_) | Constant::BigInt(_) | Constant::AsyncIteratorSymbol)) => Self::constant(a, c),
            _ => Value::Number(k as f64),
        }
    }

    /// The property with the name in constant `k`, for the instruction at `pc`.
    #[expect(clippy::inline_always, reason = "it is most of what the instructions do that have it")]
    #[inline(always)]
    fn get_named<'scope>(&self, a: &mut Scope<'scope, '_>, loaded: &Loaded, prepared: &ExecutionData, pc: usize, obj: Value<'scope>, k: usize) -> Result<Value<'scope>, Error> {
        if let Some(o) = obj.as_object()
            && let ic = prepared.property_ic(pc)
            && let Some(v) = ic.get(o).or_else(|| if ic.knows(o) { self.lookups.near(o, prepared.known_name(pc))?.value() } else { None })
        {
            return Ok(v);
        }
        if let ValueKind::String(_) = obj.kind()
            && let Some(v) = prepared.property_ic(pc).string_value(a.context.string_proto)
        {
            return Ok(v);
        }
        let name = Self::name_at(loaded, k);
        if let Some(o) = obj.as_object()
            && o.get().props().is_dict()
            && let Some(found) = self.lookups.in_dict(o, prepared.property_name(self, pc, name), || name)
        {
            return match found {
                lookups::Found::Value(v) => Ok(v),
                lookups::Found::Getter(g) => self.get_by(a, None, g, o),
            };
        }
        self.get_named_slowly(a, prepared, pc, obj, name)
    }

    #[inline(never)]
    fn get_named_slowly<'scope>(&self, a: &mut Scope<'scope, '_>, prepared: &ExecutionData, pc: usize, obj: Value<'scope>, name: &str) -> Result<Value<'scope>, Error> {
        let ic = prepared.property_ic(pc);
        Ok(match obj.kind() {
            ValueKind::Object(ob) => {
                // Of arrays there is nothing to keep, and compiled code knows this by itself.
                if let Some(n) = ob.array_length().filter(|_| name == "length") {
                    ic.meets_list();
                    return Ok(f64::from(n).into());
                }
                // Above all what a page gives of itself comes here, by getters that lie some prototypes above objects of many shapes.
                if ic.met_many() && let Some(found) = self.lookups.near(ob, prepared.property_name(self, pc, name)) {
                    return match found {
                        lookups::Found::Value(v) => Ok(v),
                        lookups::Found::Getter(g) => self.get_by(a, None, g, ob),
                    };
                }
                if !ob.is_plain() {
                    if let Some(front) = j8framework::Object::front(ob)
                        && let Some(found) = self.lookups.of_front(a, front, prepared.property_name(self, pc, name), name)
                    {
                        return match found {
                            lookups::Found::Value(v) => Ok(v),
                            lookups::Found::Getter(g) => self.get_by(a, None, g, ob),
                        };
                    }
                    if let Some(v) = ic.export(ob, name) {
                        return Ok(v);
                    }
                }
                if let Some(n) = ic.number(ob) {
                    return Ok(n.into());
                }
                match ic.accessor(ob) {
                    Some(Accessor { get: Some(g), .. }) => self.get_by(a, Some(ic), g, ob)?,
                    Some(_) => Value::Undefined,
                    None if ic.absent(ob) => {
                        self.lookups.keep_found(ic, ob, prepared.property_name(self, pc, name));
                        Value::Undefined
                    }
                    None if Scope::proxy_of(ob).is_some() => {
                        ic.meets_proxy(false);
                        a.get_named(obj, name)?
                    }
                    None => match self.lookups.get(a, ic, ob, prepared.property_name(self, pc, name)) {
                        Some(lookups::Found::Value(v)) => v,
                        Some(lookups::Found::Getter(g)) => self.get_by(a, None, g, ob)?,
                        None => {
                            // Most instructions come here once or twice, so what the cache then knows is not looked for again.
                            let first = if ic::Ic::is_all_there(ob, name) { None } else { Some(a.get_named(obj, name)?) };
                            self.lookups.note_slow(a.mc, ob);
                            ic.fill_get(a.mc, ob, name);
                            self.lookups.keep(a, ic, prepared.property_name(self, pc, name));
                            match (first, ic.accessor(ob)) {
                                (Some(v), _) => v,
                                (None, Some(Accessor { get: Some(g), .. })) => self.get_by(a, Some(ic), g, ob)?,
                                (None, Some(_)) => Value::Undefined,
                                (None, None) => match ic.get(ob) {
                                    Some(v) => v,
                                    None if ic.absent(ob) => Value::Undefined,
                                    None => a.get_named(obj, name)?,
                                },
                            }
                        }
                    },
                }
            }
            ValueKind::String(s) if name == "length" => {
                ic.note_length();
                f64::from(u32::try_from(s.utf16_len()).unwrap_or(u32::MAX)).into()
            }
            ValueKind::String(_) => match ic.string_value(a.context.string_proto).or_else(|| if ic.is_new() { None } else { self.lookups.of_primitive(a, obj, prepared.property_name(self, pc, name), name) }) {
                Some(v) => v,
                None => {
                    let v = a.get_named(obj, name)?;
                    ic.fill_primitive(a.mc, a.context.string_proto, name);
                    v
                }
            },
            _ => a.get_named(obj, name)?,
        })
    }

    /// What `getter` gives for `o`, if it is one of a page that only reads and needs no call.
    #[inline]
    pub(crate) fn quietly<'scope>(a: &Scope<'scope, '_>, getter: JsObject<'scope>, o: JsObject<'scope>) -> Option<Value<'scope>> {
        let quiet = getter.quiet()?;
        // One of another realm is called there.
        if getter.get().owner() == a.mc.owner() { quiet(getter, o) } else { None }
    }

    /// What `getter` gives for `o`, noted in the cache that led to it, if one did.
    fn get_by<'scope>(&self, a: &mut Scope<'scope, '_>, ic: Option<&ic::Ic>, getter: JsObject<'scope>, o: JsObject<'scope>) -> Result<Value<'scope>, Error> {
        if let Some(n) = getter.native().filter(|n| n.forward == j8framework::Forward::No) {
            return self.native_at(a, self.deeper(a)?, Value::Undefined, |a| a.at_home_of(getter, |a| (n.f)(a, o.into(), &[])));
        }
        if let Some(v) = self.given(a, getter, o) {
            if let Some(ic) = ic {
                self.note_given(ic, getter, o);
            }
            return Ok(v);
        }
        if let Some(native) = getter.native_closure() {
            if let Some(v) = Self::quietly(a, getter, o) {
                return Ok(v);
            }
            return self.closure_at_getter(a, native, getter, o);
        }
        if let (Some(ic), Some(closure)) = (ic, getter.closure().filter(|_| !a.is_elsewhere(getter))) {
            ic.note_called(closure.func);
        }
        a.call(getter.into(), o.into(), &[])
    }

    fn array_literal<'scope>(a: &mut Scope<'scope, '_>, loaded: &Loaded, k: usize) -> Result<Value<'scope>, Error> {
        let Some(Constant::Array(b)) = loaded.bytecode().constants.get(k) else { unreachable!("an array boilerplate") };
        if !b.elements.iter().any(|e| matches!(e, Some(LiteralValue::Hole))) {
            let mut items = b.elements.iter().zip(Self::literal_texts(loaded, k)).map(|(e, text)| e.as_ref().map_or(Value::Undefined, |v| Self::kept_literal(a, v, text)));
            let mut few = [Value::Undefined; 8];
            if b.elements.len() <= few.len() {
                few.iter_mut().zip(&mut items).for_each(|(to, v)| *to = v);
                return Ok(a.array_from_slice(&few[..b.elements.len()]).into());
            }
            return Ok(a.array(items.collect()).into());
        }
        let arr = a.array(Vec::new());
        for (i, e) in b.elements.iter().enumerate() {
            if let Some(v) = e.as_ref().filter(|e| **e != LiteralValue::Hole) {
                let v = Self::literal(a, v);
                a.define_keyed(arr, Value::Number(i as f64), Property::data(v))?;
            }
        }
        a.put_named(arr.into(), "length", Value::Number(b.elements.len() as f64), true)?;
        Ok(arr.into())
    }

    fn template_object<'scope>(a: &mut Scope<'scope, '_>, loaded: &Loaded, func: FuncId, k: usize) -> Result<j8framework::JsObject<'scope>, Error> {
        let key = (func.0, u32::try_from(k).unwrap_or(u32::MAX));
        if let Some(t) = a.context.templates.get().get(&key).copied() {
            return Ok(t);
        }
        let Some(Constant::Template(t)) = loaded.bytecode().constants.get(k) else { unreachable!("a template description") };
        let cooked: Vec<Value<'scope>> = t.cooked.iter().map(|c| c.as_ref().map_or(Value::Undefined, |s| a.string(s).into())).collect();
        let raw: Vec<Value<'scope>> = t.raw.iter().map(|s| a.string(s).into()).collect();
        let cooked = a.array(cooked);
        let raw = a.array(raw);
        let frozen = |v: Value<'scope>| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: false };
        a.set_integrity_level(raw, Integrity::Frozen)?;
        cooked.define(a.mc, "raw", frozen(raw.into()));
        // Google's scripts look at this to tell a template from a plain call.
        a.set_integrity_level(cooked, Integrity::Frozen)?;
        a.context.templates.update(a.mc, |m| {
            let mut m = m.clone();
            m.insert(key, cooked);
            m
        });
        Ok(cooked)
    }

    /// Has the elements of the last of the arguments `first…first + argc` take its place, and gives how many arguments there are then. None, and nothing is
    /// done, if that takes more than reading an array.
    pub(crate) fn spread_in_place<'scope>(a: &Scope<'scope, '_>, regs: &mut Vec<Value<'scope>>, first: usize, argc: usize, limit: usize) -> Option<usize> {
        let before = argc.checked_sub(1)?;
        let last = regs[first + before];
        if !a.iterates_plainly(last) {
            return None;
        }
        Some(before + Self::place_list(regs, first + before, last, limit)?)
    }

    /// Has the arguments of the running function `f` take the place of their number, the last of the `argc` arguments of the call in the window `win`, and
    /// with `applies` the call go to the function that it is for. Gives how many arguments there are then. None, and nothing is done, if someone could
    /// see that there is no list, or if registers from `limit` on would be used.
    pub(crate) fn pass_on<'scope>(a: &Scope<'scope, '_>, f: &crate::Frame, st: &mut State<'scope>, win: usize, argc: usize, applies: bool, limit: usize) -> Option<usize> {
        let last = win + 1 + argc;
        let given = f.given(&st.side, st.regs[last].as_number()? as i32);
        let to = if applies {
            let native = st.regs[win].as_object()?.native()?;
            let target = st.regs[win + 1];
            if native.forward != j8framework::Forward::Apply || !target.as_object()?.is_callable() {
                return None;
            }
            win + 2
        } else if a.walks_arrays() {
            last
        } else {
            return None;
        };
        let end = to + given.len();
        if end > limit {
            return None;
        }
        if applies {
            st.regs[win] = st.regs[win + 1];
            st.regs[win + 1] = st.regs[win + 2];
        }
        if st.regs.len() < end {
            st.regs.resize(end, Value::Undefined);
        }
        for (r, &v) in st.regs[to..end].iter_mut().zip(given) {
            *r = v;
        }
        Some(end - win - 2)
    }

    /// Has all arguments of the running function `f` be those of the call in the window `win`, and gives how many there are. None, and nothing is done, if
    /// registers from `limit` on would be used.
    pub(crate) fn forward<'scope>(f: &crate::Frame, st: &mut State<'scope>, win: usize, limit: usize) -> Option<usize> {
        let given = f.given(&st.side, 0);
        let (to, end) = (win + 2, win + 2 + given.len());
        if end > limit {
            return None;
        }
        if st.regs.len() < end {
            st.regs.resize(end, Value::Undefined);
        }
        st.regs[to..end].copy_from_slice(given);
        Some(given.len())
    }

    /// The object for the arguments that [`Op::ArgumentsLength`] is about, given its number.
    fn given_object<'scope>(&self, a: &mut Scope<'scope, '_>, st: &State<'scope>, from: i32) -> Result<Value<'scope>, Error> {
        if from < 0 {
            return self.arguments(a, st, None, from == -1);
        }
        Ok(a.array_from_slice(st.f().given(&st.side, from)).into())
    }

    /// As [`Self::spread_in_place`] for the one of the values from `first` on that `amid` says.
    pub(crate) fn spread_amid<'scope>(a: &Scope<'scope, '_>, regs: &mut Vec<Value<'scope>>, first: usize, amid: Amid, limit: usize) -> Option<usize> {
        let at = first + amid.count - amid.after - 1;
        let list = regs[at];
        if !amid.own && !a.iterates_plainly(list) {
            return None;
        }
        let n = list.as_object().filter(|o| o.is_array() && o.sparse_length() == 0)?.elements().len();
        let end = at + n + amid.after;
        if n > Self::LISTED || end > limit {
            return None;
        }
        if regs.len() < end {
            regs.resize(end, Value::Undefined);
        }
        regs.copy_within(at + 1..at + 1 + amid.after, at + n);
        Self::place_list(regs, at, list, end)?;
        Some(end - first)
    }

    /// The values that `amid` is for, from `first` on, with the elements of the one that is spread, which the source calls `name`.
    fn amid_args<'scope>(a: &mut Scope<'scope, '_>, st: &State<'scope>, first: usize, amid: Amid, name: impl FnOnce() -> Option<alloc::string::String>) -> Result<Vec<Value<'scope>>, Error> {
        let at = first + amid.count - amid.after - 1;
        let mut args = st.regs[first..at].to_vec();
        let after = st.regs[at + 1..first + amid.count].to_vec();
        match st.regs[at].as_object().filter(|_| amid.own) {
            Some(list) => list.elements().extend_into(&mut args),
            None => args.extend(a.to_list_or(st.regs[at], name)?),
        }
        args.extend(after);
        Ok(args)
    }

    /// The arguments `first…first + argc`, the last one spread.
    fn spread_args<'scope>(a: &mut Scope<'scope, '_>, st: &State<'scope>, first: usize, argc: usize) -> Result<Vec<Value<'scope>>, Error> {
        let mut args = st.regs[first..first + argc].to_vec();
        let last = args.pop().unwrap_or_default();
        args.extend(Self::spread(a, last)?);
        Ok(args)
    }
}

impl Executor<'_> {
    /// The operation of code `code`, at compile time.
    const fn op_of(code: u16) -> Op {
        match Op::from_code(code) {
            Some(op) => op,
            None => panic!("an operation code"),
        }
    }
}

/// `become`: a macro, as the feature gate is checked when the code is parsed, before `cfg` removes it.
#[cfg(tail_calls)]
macro_rules! tail {
    ($call:expr) => {
        become $call
    };
}

/// Declares a function that is called as handlers are. With tail calls all arguments of these are in registers, and none
/// saves registers for its caller: each would pay for what only its slow paths need. For Windows on ARM see `build.rs`.
#[cfg(preserve_none)]
macro_rules! threaded {
    ($(#[$meta:meta])* $vis:vis fn $name:ident [$($generics:tt)*] ($($args:tt)*) -> $ret:ty $body:block) => {
        $(#[$meta])* $vis extern "rust-preserve-none" fn $name<$($generics)*>($($args)*) -> $ret $body
    };
}
#[cfg(not(preserve_none))]
macro_rules! threaded {
    ($(#[$meta:meta])* $vis:vis fn $name:ident [$($generics:tt)*] ($($args:tt)*) -> $ret:ty $body:block) => {
        $(#[$meta])* $vis fn $name<$($generics)*>($($args)*) -> $ret $body
    };
}

/// What runs the instructions, beside the frame: what only the longer handlers need.
pub(crate) struct Core<'c, 'p, 'scope, 'x, 'b> {
    pub exe: &'c Executor<'p>,
    pub a: &'c mut Scope<'scope, 'x>,
    pub budget: &'c mut Budget<'b>,
    /// The collector's, that the loop loaded the code at.
    pub generation: u64,
    /// What machine code runs with, once some has.
    pub machine: Option<crate::machine::MachineCtx>,
}

/// The registers of the running frame. Whoever makes one says that they stay where they are, and all are there that the instructions of its function name,
/// as machine code has it too.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
pub(crate) struct Window<'scope>(core::ptr::NonNull<Value<'scope>>);

impl<'scope> Window<'scope> {
    #[expect(clippy::inline_always, reason = "it is one instruction")]
    #[inline(always)]
    pub(crate) fn get(&self, r: u16) -> Value<'scope> {
        // SAFETY: who made this.
        unsafe { self.0.add(r.into()).read() }
    }

    #[expect(clippy::inline_always, reason = "it is one instruction")]
    #[inline(always)]
    pub(crate) fn set(&self, r: u16, v: Value<'scope>) {
        // SAFETY: who made this.
        unsafe { self.0.add(r.into()).write(v) }
    }

    /// The `count` registers from `first` on. Nobody may write to them as long as this is used.
    #[inline]
    #[cfg(tail_calls)]
    pub(crate) fn list(&self, first: u16, count: u16) -> &[Value<'scope>] {
        // SAFETY: who made this.
        unsafe { core::slice::from_raw_parts(self.0.add(first.into()).as_ptr(), count.into()) }
    }
}

/// The running frame and its registers.
pub(crate) type Place<'scope> = (core::ptr::NonNull<Frame>, Window<'scope>);

impl<'scope> State<'scope> {
    /// Good until a frame is opened or left, or there are more registers.
    #[inline]
    pub(crate) fn place(&mut self) -> Place<'scope> {
        let f = self.frames.last_mut().expect("a running frame");
        let window = &mut self.regs[f.base..];
        debug_assert!(window.len() >= f.registers, "all registers of the frame");
        let first = core::ptr::NonNull::from(window).cast();
        (core::ptr::NonNull::from(f), Window(first))
    }

    /// As [`Self::place`], without asking whether there is one.
    ///
    /// # Safety
    /// There is a running frame, with all of its registers.
    #[expect(clippy::inline_always, reason = "see `Executor::step_short`")]
    #[inline(always)]
    #[cfg(tail_calls)]
    pub(crate) unsafe fn place_near(&mut self) -> Place<'scope> {
        debug_assert!(self.frames.last().is_some_and(|f| self.regs.len() >= f.base + f.registers), "a running frame");
        // SAFETY: the caller's.
        unsafe {
            let f = core::ptr::NonNull::from(self.frames.last_mut().unwrap_unchecked());
            let first = core::ptr::NonNull::new_unchecked(self.regs.as_mut_ptr().add(f.as_ref().base));
            (f, Window(first))
        }
    }
}

/// One instruction's handler, chosen when the function is prepared (direct threading): `step_op` for its operation and
/// tier, or [`unsupported`]. It gets the running frame and its registers, see [`State::place`], and the code.
#[cfg(preserve_none)]
pub(crate) type Handler = for<'c, 'p, 'scope, 'x, 'b> extern "rust-preserve-none" fn(
    &mut Core<'c, 'p, 'scope, 'x, 'b>,
    &mut State<'scope>,
    &ExecutionData,
    Insn,
    core::ptr::NonNull<Frame>,
    Window<'scope>,
    &[Insn],
) -> Result<Flow<'scope>, Error>;
#[cfg(not(preserve_none))]
pub(crate) type Handler =
    for<'c, 'p, 'scope, 'x, 'b> fn(&mut Core<'c, 'p, 'scope, 'x, 'b>, &mut State<'scope>, &ExecutionData, Insn, core::ptr::NonNull<Frame>, Window<'scope>, &[Insn]) -> Result<Flow<'scope>, Error>;

/// Jumps to the handler of the next instruction of the running frame `f`, unless there is none.
#[cfg(tail_calls)]
macro_rules! next_in {
    ($core:ident, $st:ident, $prepared:ident, $f:ident, $window:ident, $insns:ident) => {
        // SAFETY: it is the running frame, which nobody else looks at now.
        let frame = unsafe { &mut *$f.as_ptr() };
        let at = frame.pc;
        // With a debugger there are none: see `Executor::run`.
        if let Some(&w) = $insns.get(at) {
            debug_assert!(at < $prepared.handlers.len(), "one handler per instruction");
            debug_assert!($st.place() == ($f, $window), "the running frame");
            // SAFETY: `ExecutionData::new` makes one handler for each instruction of the code, and neither list ever changes its length.
            let h = unsafe { $prepared.handlers.get_unchecked(at) }.get().handler();
            frame.insn = at;
            frame.pc = at + 1;
            $core.budget.tick -= 1;
            tail!(h($core, $st, $prepared, w, $f, $window, $insns));
        }
    };
}

/// Jumps to the handler of the instruction that comes after one with this outcome, unless that is for [`Executor::run`] to find.
/// `turns`: whether it may be in another frame. `quiet`: whether nothing can have been collected, and [`Executor::runs_on`] if it is in another frame.
#[cfg(tail_calls)]
macro_rules! go_on {
    ($turns:block, $quiet:block, $flow:ident, $core:ident, $st:ident, $prepared:ident, $insns:ident) => {
        if (const $quiet || $core.a.mc.generation() == $core.generation) && (matches!($flow, Flow::Next) || (const $turns && matches!($flow, Flow::Turn) && (const $quiet || $core.exe.goes_on($core.a, $st, $core.budget)))) {
            let (f, window) = $st.place();
            let (prepared, insns) = if const $turns && matches!($flow, Flow::Turn) {
                // SAFETY: as in `Executor::run`: a frame's code lives until a collection, after which the generation is another.
                let loaded: &Loaded = unsafe { f.as_ref().loaded.get() };
                (loaded.prepared(), &loaded.bytecode().insns[..])
            } else {
                ($prepared, $insns)
            };
            next_in!($core, $st, prepared, f, window, insns);
        }
    };
}

/// Whether the instruction can go to another frame.
pub(crate) const fn turns(op: u16) -> bool {
    const TURNS: [Op; 5] = [Op::Return, Op::Call, Op::CallNamed, Op::CallGlobal, Op::Construct];
    let mut i = 0;
    while i < TURNS.len() {
        if TURNS[i].code() == op {
            return true;
        }
        i += 1;
    }
    false
}

/// Whether the instruction never makes anything, so that no collection can come of it.
pub(crate) const fn quiet(op: u16) -> bool {
    use Op::{ContextOf, ContextUp, Jump, JumpIfFalse, JumpIfNotNull, JumpIfNotNullish, JumpIfNotUndefined, JumpIfNull, JumpIfNullish, JumpIfTrue, JumpIfUndefined, LoadContext, LoadFalse, LoadHole, LoadInt, LoadNull, LoadTrue, LoadUndefined, LogicalNot, Mov, StoreContext, TestNull, TestUndefined, ToBoolean};
    const QUIET: [Op; 24] =
        [Mov, LoadInt, LoadUndefined, LoadNull, LoadTrue, LoadFalse, LoadHole, Jump, JumpIfTrue, JumpIfFalse, JumpIfUndefined, JumpIfNotUndefined, JumpIfNull, JumpIfNotNull, JumpIfNullish, JumpIfNotNullish, ToBoolean, LogicalNot, TestNull, TestUndefined, ContextOf, ContextUp, LoadContext, StoreContext];
    let mut i = 0;
    while i < QUIET.len() {
        if QUIET[i].code() == op {
            return true;
        }
        i += 1;
    }
    false
}

threaded! {
/// Runs one instruction; with tail calls (nightly) it then jumps straight to the next instruction's handler while the
/// frame and the code stay the same, so every handler ends in its own indirect jump. Anything else (another frame,
/// a collection, a breakpoint, the end of the code) goes back to [`Executor::run`].
#[cfg_attr(not(tail_calls), expect(unused_variables, reason = "the loop checks the generation"))]
#[inline(never)]
fn handler['c, 'p, 'scope, 'x, 'b, const OP: u16, const RECORD: bool](
    core: &mut Core<'c, 'p, 'scope, 'x, 'b>,
    st: &mut State<'scope>,
    prepared: &ExecutionData,
    w: Insn,
    f: core::ptr::NonNull<Frame>,
    _: Window<'scope>,
    insns: &[Insn],
) -> Result<Flow<'scope>, Error> {
    // SAFETY: a frame's code lives as long as the frame, or until a collection.
    let loaded: &Loaded = unsafe { f.as_ref().loaded.get() };
    let flow = core.exe.step_op::<OP, RECORD>(core.a, st, loaded, prepared, w, core.budget)?;
    #[cfg(tail_calls)]
    go_on!({ turns(OP) }, { quiet(OP) }, flow, core, st, prepared, insns);
    Ok(flow)
}
}

/// As [`handler`], with the short way first: what comes after it is a jump there, so that nothing here is saved for it.
#[cfg(tail_calls)]
threaded! {
fn short['c, 'p, 'scope, 'x, 'b, const OP: u16](
    core: &mut Core<'c, 'p, 'scope, 'x, 'b>,
    st: &mut State<'scope>,
    prepared: &ExecutionData,
    w: Insn,
    mut f: core::ptr::NonNull<Frame>,
    window: Window<'scope>,
    insns: &[Insn],
) -> Result<Flow<'scope>, Error> {
    if const { turns(OP) } {
        if core.exe.runs_on(core.budget) {
            // SAFETY: it is the running frame, which nobody else looks at before it is done.
            let frame = unsafe { f.as_ref() };
            let callee = match const { Executor::op_of(OP) } {
                Op::Call => Executor::callee_short::<false>(core.a, prepared, w, frame.insn, &window),
                Op::CallNamed => Executor::callee_short::<true>(core.a, prepared, w, frame.insn, &window),
                _ => None,
            };
            if let Some(native) = callee.and_then(|v| v.as_object()).and_then(|o| o.get().fast_native()) {
                let answered = match const { Executor::op_of(OP) } {
                    Op::Call => Executor::answer_short::<false>(prepared, w, frame, &window, native),
                    _ => Executor::answer_short::<true>(prepared, w, frame, &window, native),
                };
                if answered {
                    next_in!(core, st, prepared, f, window, insns);
                    return Ok(Flow::Next);
                }
                if native.quick.is_some() {
                    window.set(w.b(), callee.unwrap_or_default());
                    tail!(quick_call::<OP>(core, st, prepared, w, f, window, insns));
                }
                if native.forward == j8framework::Forward::No && native.twin.is_none() {
                    if const { OP == Op::CallNamed.code() } {
                        window.set(w.b(), callee.unwrap_or_default());
                    }
                    tail!(native_call::<OP>(core, st, prepared, w, f, window, insns));
                }
            } else {
                let done = match const { Executor::op_of(OP) } {
                    Op::Call => callee.is_some_and(|callee| core.exe.call_short::<false>(core.a, st, prepared, w, frame, &window, callee, core.budget)),
                    Op::CallNamed => callee.is_some_and(|callee| core.exe.call_short::<true>(core.a, st, prepared, w, frame, &window, callee, core.budget)),
                    _ => st.return_short(window.get(w.a())),
                };
                if done {
                    // SAFETY: there is a running frame, with all of its registers: `call_short` made it, or `return_short` found it.
                    let (f, window) = unsafe { st.place_near() };
                    // SAFETY: as in `Executor::run`: a frame's code lives until a collection, and there was none.
                    let loaded: &Loaded = unsafe { f.as_ref().loaded.get() };
                    if let Some(prepared) = loaded.prepared.get() {
                        debug_assert!(core::ptr::eq(&raw const *prepared.code, loaded.bytecode()), "it is made for that code");
                        let insns = &prepared.code.insns[..];
                        next_in!(core, st, prepared, f, window, insns);
                    }
                    return Ok(Flow::Turn);
                }
            }
        }
    } else if const { OP == Op::JumpLoop.code() } {
        // SAFETY: it is the running frame, which nobody else looks at now.
        if core.exe.runs_on(core.budget) && core.exe.loop_short(prepared, unsafe { f.as_mut() }, w) {
            next_in!(core, st, prepared, f, window, insns);
            return Ok(Flow::Next);
        }
    } else if const { OP == Op::LoopInc.code() } {
        if core.exe.runs_on(core.budget)
            && let Some(i) = window.get(w.a()).as_number()
            && let Some(limit) = window.get(w.b()).as_number()
        {
            let next = i + 1.0;
            // The comparison reads the limit after the update, so aliased
            // operands always exit. Commit only once the back edge is accepted.
            let taken = w.a() != w.b() && next < limit;
            // SAFETY: as for JumpLoop, this is still the running frame.
            if !taken || core.exe.loop_short(prepared, unsafe { f.as_mut() }, w) {
                window.set(w.a(), Value::Number(next));
                // Sample occasionally so other loops pay little for the check.
                if taken && prepared.heat.count.get() % 64 == 1 && !core.a.profiler.is_enabled() {
                    // SAFETY: loop_short only updated this frame's PC and the counters.
                    let at = unsafe { f.as_ref() }.insn;
                    core.exe.batch_counted(prepared, at, &window, core.budget);
                }
                next_in!(core, st, prepared, f, window, insns);
                return Ok(Flow::Next);
            }
        }
    // SAFETY: as above.
    } else if Executor::step_short::<OP>(core.a, unsafe { f.as_mut() }, &window, prepared, w) {
        next_in!(core, st, prepared, f, window, insns);
        return Ok(Flow::Next);
    }
    if const { Executor::is_light(Executor::op_of(OP)) } {
        tail!(light::<OP>(core, st, prepared, w, f, window, insns));
    }
    tail!(handler::<OP, false>(core, st, prepared, w, f, window, insns))
}
}

/// What comes after [`short`] for some operations: see [`Executor::step_light`].
#[cfg(tail_calls)]
threaded! {
#[inline(never)]
fn light['c, 'p, 'scope, 'x, 'b, const OP: u16](
    core: &mut Core<'c, 'p, 'scope, 'x, 'b>,
    st: &mut State<'scope>,
    prepared: &ExecutionData,
    w: Insn,
    f: core::ptr::NonNull<Frame>,
    window: Window<'scope>,
    insns: &[Insn],
) -> Result<Flow<'scope>, Error> {
    // SAFETY: it is the running frame, which nobody else looks at now.
    if let Some(v) = core.exe.step_light::<OP>(core.a, unsafe { f.as_ref() }.insn, &window, prepared, w) {
        window.set(w.d(), v);
        // As in `handler`: a text may make a collection due.
        if const { OP == Op::Add.code() } && core.budget.poll_soon() {
            return Ok(Flow::Frame);
        }
        if core.a.mc.generation() == core.generation {
            next_in!(core, st, prepared, f, window, insns);
        }
        return Ok(Flow::Next);
    }
    tail!(handler::<OP, false>(core, st, prepared, w, f, window, insns))
}
}

#[cfg(tail_calls)]
impl<'scope> Core<'_, '_, 'scope, '_, '_> {
    /// The next handler would read the length of a new, otherwise unobserved array.
    /// Other entries to that bytecode still execute the original property load.
    #[inline]
    fn consume_keys_length(&mut self, st: &mut State<'scope>, prepared: &ExecutionData, w: Insn, dest: u16, insns: &[Insn], window: &Window<'scope>) -> bool {
        let at = st.f().pc;
        let Some(&read) = insns.get(at) else { return false };
        if w.a() != 1 || read.op() != Some(Op::GetNamed) || read.d() != dest || read.a() != dest {
            return false;
        }
        if self.exe.meter.is_some() || self.budget.left.is_some() || self.budget.tick <= 1
            || self.budget.interrupted || self.budget.terminated
            || self.exe.debug.is_some() || self.exe.tier.is_some() || self.a.profiler.is_enabled()
            || self.generation != self.a.mc.generation() || prepared.records.get()
            || prepared.handlers[at].get() != HandlerIndex::of(read, false) || !prepared.property_ic(at).met_list()
            || !matches!(prepared.code.constants.get(usize::from(read.b())), Some(Constant::String(s)) if &**s == "length")
        {
            return false;
        }
        let callee = window.get(w.b());
        let Some(n) = self.a.cached_object_keys_length(callee, window.get(w.b() + 2)) else { return false };
        if self.budget.stop.is_set() {
            return false;
        }
        Executor::record_call(self.a.mc.owner(), prepared, st.f().insn, callee, window.get(w.b() + 1));
        window.set(dest, Value::Number(f64::from(n)));
        let frame = st.f_mut();
        frame.insn = at;
        frame.pc = at + 1;
        self.budget.tick -= 1;
        true
    }
}

/// A call of an engine's function with a quick way, which is in the first register of the window, by [`Op::Call`] or [`Op::CallNamed`]: that way. If it does
/// not answer it did nothing, and [`handler`] goes on.
#[cfg(tail_calls)]
threaded! {
#[inline(never)]
fn quick_call['c, 'p, 'scope, 'x, 'b, const OP: u16](
    core: &mut Core<'c, 'p, 'scope, 'x, 'b>,
    st: &mut State<'scope>,
    prepared: &ExecutionData,
    w: Insn,
    f: core::ptr::NonNull<Frame>,
    window: Window<'scope>,
    insns: &[Insn],
) -> Result<Flow<'scope>, Error> {
    let dest = if const { OP == Op::Call.code() } { w.d() } else { w.b() };
    if core.consume_keys_length(st, prepared, w, dest, insns, &window) {
        if core.budget.poll_soon() {
            return Ok(Flow::Frame);
        }
        next_in!(core, st, prepared, f, window, insns);
        return Ok(Flow::Next);
    }
    let (callee, this) = (window.get(w.b()), window.get(w.b() + 1));
    if let Some(native) = callee.as_object().filter(|&o| !core.a.is_elsewhere(o)).and_then(|o| o.get().fast_native())
        && let Some(quick) = native.quick
        && let Some(answer) = quick(core.a, this, window.list(w.b() + 2, w.a()))
    {
        // SAFETY: it is the running frame, which nobody else looks at now. The function ran no script and collected nothing.
        Executor::record_call(core.a.mc.owner(), prepared, unsafe { f.as_ref() }.insn, callee, this);
        window.set(dest, answer);
        // As `Executor::served`.
        if core.budget.poll_soon() {
            return Ok(Flow::Frame);
        }
        next_in!(core, st, prepared, f, window, insns);
        return Ok(Flow::Next);
    }
    tail!(handler::<OP, false>(core, st, prepared, w, f, window, insns))
}
}

/// Calls an ordinary native with the callee already in the window. Keep the full call
/// out of `short` so that calls of script functions still need no registers saved there.
#[cfg(tail_calls)]
threaded! {
#[inline(never)]
fn native_call['c, 'p, 'scope, 'x, 'b, const OP: u16](
    core: &mut Core<'c, 'p, 'scope, 'x, 'b>,
    st: &mut State<'scope>,
    prepared: &ExecutionData,
    w: Insn,
    f: core::ptr::NonNull<Frame>,
    window: Window<'scope>,
    insns: &[Insn],
) -> Result<Flow<'scope>, Error> {
    let (callee, this) = (window.get(w.b()), window.get(w.b() + 1));
    if let Some(o) = callee.as_object().filter(|&o| !core.a.is_elsewhere(o))
        && let Some(n) = o.native()
    {
        // Nothing ran since `short` checked these on this same object.
        debug_assert!(n.quick.is_none() && n.forward == j8framework::Forward::No && n.twin.is_none());
        let frame = st.f();
        let first = frame.base + usize::from(w.b()) + 2;
        let ret = frame.base + usize::from(if const { OP == Op::Call.code() } { w.d() } else { w.b() });
        Executor::record_call(core.a.mc.owner(), prepared, frame.insn, callee, this);
        let level = Executor::within(core.a, st.level() + 1)?;
        let args = &st.regs[first..first + usize::from(w.a())];
        let answer = core.exe.native_at(core.a, level, Value::Undefined, |a| a.at_home_of(o, |a| (n.f)(a, this, args)))?;
        st.regs[ret] = answer;
        let flow = Executor::served(core.budget, Ok(Flow::Next))?;
        go_on!({ false }, { false }, flow, core, st, prepared, insns);
        return Ok(flow);
    }
    tail!(handler::<OP, false>(core, st, prepared, w, f, window, insns))
}
}

/// The handler of an operation in code that records no type history.
#[cfg(tail_calls)]
const fn unrecorded<const OP: u16>() -> Handler {
    if Executor::is_short(Executor::op_of(OP)) {
        short::<OP>
    } else if Executor::is_light(Executor::op_of(OP)) {
        light::<OP>
    } else {
        handler::<OP, false>
    }
}

#[cfg(not(tail_calls))]
const fn unrecorded<const OP: u16>() -> Handler {
    handler::<OP, false>
}

threaded! {
/// The first instruction of an entry of the function's machine code: runs that instead of the instruction.
#[cfg_attr(not(tail_calls), expect(unused_variables, reason = "the loop checks the generation"))]
pub(crate) fn into_machine['c, 'p, 'scope, 'x, 'b](core: &mut Core<'c, 'p, 'scope, 'x, 'b>, st: &mut State<'scope>, prepared: &ExecutionData, _: Insn, f: core::ptr::NonNull<Frame>, _: Window<'scope>, insns: &[Insn]) -> Result<Flow<'scope>, Error> {
    // SAFETY: as in `handler`.
    let loaded: &Loaded = unsafe { f.as_ref().loaded.get() };
    let flow = core.exe.run_machine(core.a, st, loaded, prepared, core.budget, &mut core.machine)?;
    #[cfg(tail_calls)]
    go_on!({ true }, { false }, flow, core, st, prepared, insns);
    Ok(flow)
}
}

threaded! {
/// An instruction that has not run since the function began to be watched: from now on it has.
pub(crate) fn first_run['c, 'p, 'scope, 'x, 'b](core: &mut Core<'c, 'p, 'scope, 'x, 'b>, st: &mut State<'scope>, prepared: &ExecutionData, w: Insn, f: core::ptr::NonNull<Frame>, window: Window<'scope>, insns: &[Insn]) -> Result<Flow<'scope>, Error> {
    let own = HandlerIndex::of(w, prepared.records.get());
    prepared.handlers[st.f().insn].set(own);
    let handler = own.handler();
    #[cfg(tail_calls)]
    tail!(handler(core, st, prepared, w, f, window, insns));
    #[cfg(not(tail_calls))]
    handler(core, st, prepared, w, f, window, insns)
}
}

threaded! {
/// An instruction the interpreter does not run: an invalid code, or an operation only compiled code has.
#[cold]
fn unsupported['c, 'p, 'scope, 'x, 'b](core: &mut Core<'c, 'p, 'scope, 'x, 'b>, _: &mut State<'scope>, _: &ExecutionData, w: Insn, _: core::ptr::NonNull<Frame>, _: Window<'scope>, _: &[Insn]) -> Result<Flow<'scope>, Error> {
    Err(match w.op() {
        Some(op) => core.a.throw(ErrorKind::Syntax, &alloc::format!("{} is not supported by the interpreter", op.spec().mnemonic())),
        None => core.a.throw(ErrorKind::Syntax, "an invalid instruction"),
    })
}
}

pub(crate) const CODES: usize = 1 << 12;

/// The operations the interpreter runs, for the macro named.
macro_rules! operations {
    ($with:ident) => {
        $with! {
            Mov LoadInt LoadConst LoadUndefined LoadNull LoadTrue LoadFalse LoadHole Add Sub Mul Div Mod Exp And Or Xor Shl Sar Shr AddImm AndImm
            OrImm XorImm ShlImm SarImm ShrImm Neg Not Seq Sne LooseEq Slt Sle Sgt Sge Jump JumpLong JumpLoop LoopInc JumpIfEq JumpIfNe JumpIfLt
            JumpIfLe JumpIfGt JumpIfGe JumpIfEqImm JumpIfNeImm JumpIfLtImm JumpIfLeImm JumpIfGtImm JumpIfGeImm JumpIfNotLt JumpIfNotLe JumpIfNotGt
            JumpIfNotGe JumpIfNotLtImm JumpIfNotLeImm JumpIfNotGtImm JumpIfNotGeImm JumpTable Return Debugger Unreachable Abort NewClosure NewClosureFar NewObject
            NewObjectEmpty NewArray NewArrayEmpty NewRegExp GetTemplateObject NewMappedArguments NewUnmappedArguments NewRestParameter GetNamed
            SetNamed SetNamedSloppy DefineNamed GetNamedSuper GetKeyed SetKeyed SetKeyedSloppy DefineKeyed DefineInLiteral SetInArrayLiteral
            DefineInLiteralNamed DefineKeyedNamed DeleteStrict DeleteSloppy In InstanceOf LoadGlobal LoadGlobalTypeof StoreGlobal StoreGlobalSloppy
            LoadLookup LoadLookupTypeof StoreLookupStrict StoreLookupSloppy StoreLookupHoisting InitializeLookupThis DeleteLookup LoadModule
            StoreModule LoadContext StoreContext ContextUp NewFunctionContext NewBlockContext NewCatchContext NewWithContext ContextOf LoadNewTarget
            CheckHole CheckSuperCalled CheckSuperNotCalled CheckSuperConstructor TypeOf TestTypeOf TestNull TestUndefined TestUndetectable ToBoolean
            LogicalNot ToNumber ToNumeric ToString ToName ToObject JumpIfTrue JumpIfFalse JumpIfUndefined JumpIfNotUndefined JumpIfNull JumpIfNotNull
            JumpIfNullish JumpIfNotNullish JumpIfReceiver Call CallNamed CallGlobal CallSpread CallSpreadAmid CallArguments ApplyArguments ArgumentsLength ArgumentsAt Construct ConstructSpread ConstructArguments ConstructForward
            FindConstructor CallRuntime CallIntrinsic CallJsRuntime GetIterator ForInEnumerate ForInPrepare ForInNext JumpIfForInDone SuspendGenerator
            IteratorNext IteratorStart IteratorReturn ResumeGenerator GeneratorSwitch Throw ReThrow SwapPendingMessage
        }
    };
}

macro_rules! handling {
    ($($op:ident)*) => {{
        let mut all = [unsupported as Handler; 2 * CODES + 2];
        $(
            all[Op::$op.code() as usize] = unrecorded::<{ Op::$op.code() }>();
            all[CODES + Op::$op.code() as usize] = handler::<{ Op::$op.code() }, true>;
        )*
        all[2 * CODES] = into_machine;
        all[2 * CODES + 1] = first_run;
        all
    }};
}

macro_rules! stepping {
    ($($op:ident)*) => {{
        let mut steps = [machine::no_step as machine::Step; CODES];
        $(steps[Op::$op.code() as usize] = Executor::step_for::<{ Op::$op.code() }>();)*
        steps
    }};
}

/// All handlers: of raw instructions, by operation code, of those that record their type history, [`into_machine`] and [`first_run`].
static HANDLERS: [Handler; 2 * CODES + 2] = operations!(handling);

/// What machine code calls, by operation code.
pub(crate) const fn steps() -> [machine::Step; CODES] {
    operations!(stepping)
}

/// The place of a [`Handler`] in [`HANDLERS`]: a page has millions of instructions, and a pointer takes as much as one.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct HandlerIndex(u16);

impl HandlerIndex {
    /// The unrecorded closure environment load at function entry.
    pub const CONTEXT_OF: Self = Self(Op::ContextOf.code());

    /// Of [`into_machine`].
    pub const MACHINE: Self = Self(2 * CODES as u16);

    /// Of [`first_run`].
    pub const UNRUN: Self = Self(2 * CODES as u16 + 1);

    /// Of instruction `w`; `record`: a tier reads the type histories.
    pub fn of(w: Insn, record: bool) -> Self {
        let code = ((w.bits() >> 4) & 0xFFF) as u16;
        Self(if record { CODES as u16 + code } else { code })
    }

    #[inline]
    pub fn handler(self) -> Handler {
        // SAFETY: all there are, are below the number of handlers.
        unsafe { *HANDLERS.get_unchecked(usize::from(self.0)) }
    }
}
