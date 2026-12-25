//! The interpreter of the instruction set of Discussion #153: one arm per operation.
//!
//! Registers are read and written through the running frame's `base`. A call's window is the caller's topmost live
//! registers; the callee's frame starts at the window, and its result goes to the register the instruction names.

use alloc::vec::Vec;

use j8bytecode::{Arg, Constant, FeedbackKind, Fmt, Insn, Intrinsic, LiteralValue, NativeContextIndex, Op, Runtime};
use j8framework::{Accessor, BinaryOp, CompareOp, ContextKind, ContextShape, Env, Error, ErrorKind, FuncId, JsObject, Numbers, ObjectData, Property, Scope, ShapeId, Slot, UnaryOp, Value, ValueKind};

use crate::{Args, Budget, ExecutionData, Executor, Flow, Found, Halt, Loaded, State, ic, lookups, machine};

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
            Op::LoadConst => st.regs[d] = Self::pool_value(a, loaded, w.imm32() as usize),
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
                return Ok(self.back_edge(a, budget));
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
                    return Ok(self.back_edge(a, budget));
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
                if let Some(n) = st.regs[x].as_number()
                    && n.fract() == 0.0
                {
                    #[expect(clippy::cast_possible_truncation, reason = "a case index")]
                    let case = n as i64 - i64::from(w.d().cast_signed());
                    let Some(Constant::JumpTable(cases)) = loaded.bytecode().constants.get(k) else { unreachable!("a jump table") };
                    if let Some(&o) = usize::try_from(case).ok().and_then(|i| cases.get(i))
                        && o != u32::MAX
                    {
                        jump(st, i64::from(o));
                    }
                }
            }
            Op::Return => {
                // The check belongs to [[Construct]], after the body: no handler of this frame catches it.
                let v = match Self::constructed(a, st, loaded, st.regs[x]) {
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
            Op::GetTemplateObject => st.regs[d] = Self::template_object(a, loaded, f.func, w.imm32() as usize).into(),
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
            // ---- properties ----
            Op::GetNamed => {
                let obj = st.regs[x];
                let name = Self::name_at(loaded, k);
                st.regs[d] = self.get_named(a, prepared, f.insn, obj, name)?;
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
                            if let Some(closure) = s.closure() {
                                ic.note_called(closure.func);
                            }
                            a.call(s.into(), obj, &[v])?;
                        } else if !ic.is_new() && let Some(s) = self.lookups.setter(a.mc, ob, prepared.property_name(self, f.insn, name)) {
                            a.call(s.into(), obj, &[v])?;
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
                        let v = a.super_get(st.regs[x], key, st.regs[d])?;
                        if let (Some(above), None) = (above, known) {
                            let ic = ic::Ic::default();
                            ic.fill_get(a.mc, above, name);
                            self.lookups.keep(a, &ic, number);
                        }
                        v
                    }
                };
            }
            Op::GetKeyed if let Some(v) = Scope::private_field(st.regs[x], st.regs[y]) => st.regs[d] = v,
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
                        None => a.get_keyed(o, key)?,
                    },
                };
            }
            Op::SetKeyed | Op::SetKeyedSloppy if st.regs[x].as_object().is_some_and(|o| o.put_element(a.mc, st.regs[y], st.regs[d])) => {}
            Op::SetKeyed if a.set_private_field(st.regs[x], st.regs[y], st.regs[d]) => {}
            Op::SetKeyed | Op::SetKeyedSloppy if a.typed_set_number(st.regs[x], st.regs[y], st.regs[d]) => {
                if let Some(o) = st.regs[x].as_object() {
                    prepared.found_numbers(self, f.insn, o);
                }
            }
            Op::SetKeyed | Op::SetKeyedSloppy if self.lookups.set_keyed(a, st.regs[x], st.regs[y], st.regs[d]) => {}
            Op::SetKeyed | Op::SetKeyedSloppy => a.put_keyed(st.regs[x], st.regs[y], st.regs[d], op == Op::SetKeyed)?,
            Op::SetInArrayLiteral if st.regs[x].as_object().zip(st.regs[y].as_number()).is_some_and(|(o, i)| o.put_new_element(a.mc, i, st.regs[d])) => {}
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
                st.regs[d] = self.lookup_load(a, st.regs[x].as_context(), name, op == Op::LoadLookupTypeof)?;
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
                let made = Value::context(Env::context(n, Value::Undefined, parent, shape, extension).alloc(a.mc));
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
                let e = Env::context(n, Value::Undefined, st.regs[d].as_context(), shape, None).alloc(a.mc);
                Env::set(e, a.mc, 0, st.regs[x]);
                st.regs[d] = Value::context(e);
            }
            Op::NewWithContext => {
                let obj = st.regs[x].as_object();
                let shape = Some(self.with_shape());
                st.regs[d] = Value::context(Env::context(0, Value::Undefined, st.regs[d].as_context(), shape, obj).alloc(a.mc));
            }
            Op::ContextOf => st.regs[d] = st.regs[x].as_object().and_then(|o| o.closure()).and_then(|c| c.env).map_or(Value::Undefined, Value::context),
            Op::LoadNewTarget => st.regs[d] = f.new_target(&st.side),
            // ---- checks ----
            Op::CheckHole => {
                if matches!(st.regs[d].kind(), ValueKind::Uninit) {
                    return Err(Self::uninitialized(a, Self::name_at(loaded, w.imm32() as usize)));
                }
            }
            Op::CheckSuperCalled => {
                if matches!(st.regs[d].kind(), ValueKind::Uninit) {
                    return Err(a.throw(ErrorKind::Reference, "Must call super constructor in derived class before accessing 'this' or returning from derived constructor"));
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
            Op::TestUndefined => st.regs[d] = Value::Bool(matches!(st.regs[x].kind(), ValueKind::Undefined)),
            Op::TestUndetectable => st.regs[d] = Value::Bool(st.regs[x].is_nullish()),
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
                st.regs[d] = if matches!(v.kind(), ValueKind::Symbol(_)) { v } else { a.property_key(v)?.into() };
            }
            Op::ToObject => st.regs[d] = a.to_object(st.regs[x])?.into(),
            // ---- branches on JS values ----
            Op::JumpIfTrue => branch(st, a.to_boolean(st.regs[x])),
            Op::JumpIfFalse => branch(st, !a.to_boolean(st.regs[x])),
            Op::JumpIfUndefined => branch(st, matches!(st.regs[x].kind(), ValueKind::Undefined)),
            Op::JumpIfNotUndefined => branch(st, !matches!(st.regs[x].kind(), ValueKind::Undefined)),
            Op::JumpIfNull => branch(st, matches!(st.regs[x].kind(), ValueKind::Null)),
            Op::JumpIfNotNull => branch(st, !matches!(st.regs[x].kind(), ValueKind::Null)),
            Op::JumpIfNullish => branch(st, st.regs[x].is_nullish()),
            Op::JumpIfNotNullish => branch(st, !st.regs[x].is_nullish()),
            Op::JumpIfReceiver => branch(st, st.regs[x].as_object().is_some()),
            // ---- calls and construction ----
            Op::Call => {
                let (argc, win) = (usize::from(w.a()), y);
                let (callee, this) = (st.regs[win], st.regs[win + 1]);
                Self::record_call(prepared, f.insn, callee);
                return Self::served(budget, self.call_from(a, st, callee, this, Args::Regs { first: win + 2, count: argc }, win, d));
            }
            Op::CallNamed => {
                let (argc, win) = (usize::from(w.a()), y);
                let receiver = st.regs[win + 1];
                let name = Self::name_at(loaded, usize::from(w.d()));
                let callee = self.get_named(a, prepared, f.insn, receiver, name)?;
                st.regs[win] = callee;
                Self::record_call(prepared, f.insn, callee);
                return Self::served(budget, self.call_from(a, st, callee, receiver, Args::Regs { first: win + 2, count: argc }, win, win));
            }
            Op::CallGlobal => {
                let (argc, win) = (usize::from(w.a()), y);
                let name = Self::name_at(loaded, usize::from(w.d()));
                let callee = self.global_load(a, prepared.global_ic(f.insn), name, false)?;
                st.regs[win] = callee;
                st.regs[win + 1] = Value::Undefined;
                Self::record_call(prepared, f.insn, callee);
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
            Op::Construct | Op::ConstructSpread => {
                let (argc, win) = (usize::from(w.a()), y);
                let (callee, new_target) = (st.regs[win], st.regs[win + 1]);
                if op == Op::Construct {
                    Self::record_call(prepared, f.insn, callee);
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
                return Self::served(budget, self.construct_from(a, st, callee, args, new_target, win, d));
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
                    Runtime::ArraysArePlain => Some(a.arrays_are_plain().map_or(Value::Undefined, Value::Object)),
                    Runtime::TakeElements => {
                        let of = st.regs[win];
                        Some(a.take_elements(of, &mut st.regs[win + 1..win + argc]).into())
                    }
                    Runtime::StepEntry => Some(match a.step_entry(st.regs[win], st.regs[win + 1])? {
                        Some(Some(entry)) => {
                            st.regs[win + 1..win + 3].copy_from_slice(&entry);
                            Value::Bool(false)
                        }
                        Some(None) => Value::Bool(true),
                        None => Value::Undefined,
                    }),
                    Runtime::AppendElements => Some(a.append_elements(st.regs[win], st.regs[win + 1], st.regs[win + 2])),
                    _ => None,
                };
                if let Some(made) = made {
                    st.regs[win] = made;
                    // As for `Op::Add`.
                    return Self::served(budget, Ok(Flow::Next));
                }
                let args = st.regs[win..win + argc].to_vec();
                if rt == Runtime::LoadLookupSlotForCall {
                    let name = alloc::string::String::from(&**a.to_string(args.first().copied().unwrap_or_default())?);
                    let env = args.get(1).and_then(|c| c.as_context());
                    let (callee, receiver) = self.lookup_for_call(a, env, &name)?;
                    st.regs[win] = callee;
                    st.regs[win + 1] = receiver;
                } else {
                    st.regs[win] = self.runtime(a, loaded, rt, &args)?;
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
                if let Some(co) = st.regs[x].as_object().filter(|o| matches!(&o.borrow().kind, j8framework::ObjectKind::Coroutine(_))) {
                    let continuation = Self::coroutine(co, |c| c.frame.continuation);
                    st.f_mut().pc = continuation as usize;
                }
            }
            // ---- exceptions ----
            Op::Throw => return Err(a.throw_value(st.regs[x])),
            Op::ReThrow => return Err(a.rethrow(st.regs[x])),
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
    fn record_call(prepared: &ExecutionData, pc: usize, callee: Value<'_>) {
        if let Some(ic) = prepared.call_ic(pc) {
            ic.record(callee);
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

    fn back_edge<'scope>(&self, a: &mut Scope<'scope, '_>, budget: &mut Budget<'_>) -> Flow<'scope> {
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

    fn compare<'scope>(a: &mut Scope<'scope, '_>, op: CompareOp, l: Value<'scope>, r: Value<'scope>) -> Result<bool, Error> {
        match (l.as_number(), r.as_number()) {
            (Some(x), Some(y)) => Ok(op.numbers(x, y)),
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

    #[inline]
    fn get_named<'scope>(&self, a: &mut Scope<'scope, '_>, prepared: &ExecutionData, pc: usize, obj: Value<'scope>, name: &str) -> Result<Value<'scope>, Error> {
        match obj.as_object().and_then(|o| prepared.property_ic(pc).get(o)) {
            Some(v) => Ok(v),
            None => self.get_named_slowly(a, prepared, pc, obj, name),
        }
    }

    #[inline(never)]
    fn get_named_slowly<'scope>(&self, a: &mut Scope<'scope, '_>, prepared: &ExecutionData, pc: usize, obj: Value<'scope>, name: &str) -> Result<Value<'scope>, Error> {
        let ic = prepared.property_ic(pc);
        Ok(match obj.kind() {
            ValueKind::Object(ob) => {
                if let Some(v) = ic.export(ob, name) {
                    return Ok(v);
                }
                if let Some(n) = ic.number(ob) {
                    return Ok(n.into());
                }
                match ic.accessor(ob) {
                    Some(Accessor { get: Some(g), .. }) => self.get_by(a, Some(ic), g, ob)?,
                    Some(_) => Value::Undefined,
                    None if ic.absent(ob) => Value::Undefined,
                    None => match self.lookups.get(a, ic, ob, prepared.property_name(self, pc, name)) {
                        Some(lookups::Found::Value(v)) => v,
                        Some(lookups::Found::Getter(g)) => self.get_by(a, None, g, ob)?,
                        None => {
                            let v = a.get_named(obj, name)?;
                            self.lookups.note_slow(a.mc, ob);
                            ic.fill_get(a.mc, ob, name);
                            self.lookups.keep(a, ic, prepared.property_name(self, pc, name));
                            v
                        }
                    },
                }
            }
            ValueKind::String(s) if name == "length" => {
                ic.note_length();
                f64::from(u32::try_from(s.utf16_len()).unwrap_or(u32::MAX)).into()
            }
            ValueKind::String(_) => match ic.string_value(a.context.string_proto) {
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

    /// What `getter` gives for `o`, noted in the cache that led to it, if one did.
    fn get_by<'scope>(&self, a: &mut Scope<'scope, '_>, ic: Option<&ic::Ic>, getter: JsObject<'scope>, o: JsObject<'scope>) -> Result<Value<'scope>, Error> {
        if let Some(n) = getter.native().filter(|n| n.forward == j8framework::Forward::No) {
            return self.native_at(a, self.deeper(a)?, Value::Undefined, |a| (n.f)(a, o.into(), &[]));
        }
        if let Some(v) = self.given(a, getter, o) {
            if let Some(ic) = ic {
                self.note_given(ic, getter, o);
            }
            return Ok(v);
        }
        if let Some(native) = getter.native_closure() {
            return self.closure_at_getter(a, native, getter, o);
        }
        if let (Some(ic), Some(closure)) = (ic, getter.closure()) {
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

    fn template_object<'scope>(a: &Scope<'scope, '_>, loaded: &Loaded, func: FuncId, k: usize) -> j8framework::JsObject<'scope> {
        let key = (func.0, u32::try_from(k).unwrap_or(u32::MAX));
        if let Some(t) = a.context.templates.get().get(&key).copied() {
            return t;
        }
        let Some(Constant::Template(t)) = loaded.bytecode().constants.get(k) else { unreachable!("a template description") };
        let cooked: Vec<Value<'scope>> = t.cooked.iter().map(|c| c.as_ref().map_or(Value::Undefined, |s| a.string(s).into())).collect();
        let raw: Vec<Value<'scope>> = t.raw.iter().map(|s| a.string(s).into()).collect();
        let cooked = a.array(cooked);
        let raw = a.array(raw);
        let frozen = |v: Value<'scope>| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: false };
        cooked.define(a.mc, "raw", frozen(raw.into()));
        a.context.templates.update(a.mc, |m| {
            let mut m = m.clone();
            m.insert(key, cooked);
            m
        });
        cooked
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
/// saves registers for its caller: each would pay for what only its slow paths need.
#[cfg(tail_calls)]
macro_rules! threaded {
    ($(#[$meta:meta])* $vis:vis fn $name:ident [$($generics:tt)*] ($($args:tt)*) -> $ret:ty $body:block) => {
        $(#[$meta])* $vis extern "rust-preserve-none" fn $name<$($generics)*>($($args)*) -> $ret $body
    };
}
#[cfg(not(tail_calls))]
macro_rules! threaded {
    ($(#[$meta:meta])* $vis:vis fn $name:ident [$($generics:tt)*] ($($args:tt)*) -> $ret:ty $body:block) => {
        $(#[$meta])* $vis fn $name<$($generics)*>($($args)*) -> $ret $body
    };
}

/// One instruction's handler, chosen when the function is prepared (direct threading): `step_op` for its operation and
/// tier, or [`unsupported`]. The number is the collector's generation the loop loaded the code at, the slice is the code.
#[cfg(tail_calls)]
pub(crate) type Handler =
    for<'p, 'scope, 'x, 'b> extern "rust-preserve-none" fn(&Executor<'p>, &mut Scope<'scope, 'x>, &mut State<'scope>, &Loaded, &ExecutionData, Insn, &mut Budget<'b>, u64, &[Insn]) -> Result<Flow<'scope>, Error>;
#[cfg(not(tail_calls))]
pub(crate) type Handler =
    for<'p, 'scope, 'x, 'b> fn(&Executor<'p>, &mut Scope<'scope, 'x>, &mut State<'scope>, &Loaded, &ExecutionData, Insn, &mut Budget<'b>, u64, &[Insn]) -> Result<Flow<'scope>, Error>;

/// Jumps to the handler of the instruction that comes after one with this outcome, unless that is for [`Executor::run`] to find.
/// `turns`: whether it may be in another frame.
#[cfg(tail_calls)]
macro_rules! go_on {
    ($turns:block, $flow:ident, $exe:ident, $a:ident, $st:ident, $loaded:ident, $prepared:ident, $budget:ident, $generation:ident, $insns:ident) => {
        if $a.mc.generation() == $generation && (matches!($flow, Flow::Next) || (const $turns && matches!($flow, Flow::Turn) && $exe.goes_on($budget))) {
            let (loaded, prepared, insns) = if const $turns && matches!($flow, Flow::Turn) {
                // SAFETY: as in `Executor::run`: a frame's code lives until a collection, after which the generation is another.
                let loaded: &Loaded = unsafe { $st.f().loaded.get() };
                (loaded, loaded.prepared(), &loaded.bytecode().insns[..])
            } else {
                ($loaded, $prepared, $insns)
            };
            let f = $st.f_mut();
            let at = f.pc;
            if let (Some(&w), Some(h)) = (insns.get(at), prepared.handlers.get(at).map(|h| h.get().handler()))
                && !($exe.debug.is_some() && prepared.is_armed(at))
            {
                f.insn = at;
                f.pc = at + 1;
                $budget.tick -= 1;
                tail!(h($exe, $a, $st, loaded, prepared, w, $budget, $generation, insns));
            }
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

threaded! {
/// Runs one instruction; with tail calls (nightly) it then jumps straight to the next instruction's handler while the
/// frame and the code stay the same, so every handler ends in its own indirect jump. Anything else (another frame,
/// a collection, a breakpoint, the end of the code) goes back to [`Executor::run`].
#[cfg_attr(not(tail_calls), expect(unused_variables, reason = "the loop checks the generation"))]
fn handler['scope, const OP: u16, const RECORD: bool](
    exe: &Executor<'_>,
    a: &mut Scope<'scope, '_>,
    st: &mut State<'scope>,
    loaded: &Loaded,
    prepared: &ExecutionData,
    w: Insn,
    budget: &mut Budget<'_>,
    generation: u64,
    insns: &[Insn],
) -> Result<Flow<'scope>, Error> {
    let flow = exe.step_op::<OP, RECORD>(a, st, loaded, prepared, w, budget)?;
    #[cfg(tail_calls)]
    go_on!({ turns(OP) }, flow, exe, a, st, loaded, prepared, budget, generation, insns);
    Ok(flow)
}
}

threaded! {
/// The first instruction of an entry of the function's machine code: runs that instead of the instruction.
#[cfg_attr(not(tail_calls), expect(unused_variables, reason = "the loop checks the generation"))]
pub(crate) fn into_machine['scope](exe: &Executor<'_>, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, loaded: &Loaded, prepared: &ExecutionData, _: Insn, budget: &mut Budget<'_>, generation: u64, insns: &[Insn]) -> Result<Flow<'scope>, Error> {
    let flow = exe.run_machine(a, st, loaded, prepared, budget)?;
    #[cfg(tail_calls)]
    go_on!({ true }, flow, exe, a, st, loaded, prepared, budget, generation, insns);
    Ok(flow)
}
}

threaded! {
/// An instruction that has not run since the function began to be watched: from now on it has.
pub(crate) fn first_run['scope](exe: &Executor<'_>, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, loaded: &Loaded, prepared: &ExecutionData, w: Insn, budget: &mut Budget<'_>, generation: u64, insns: &[Insn]) -> Result<Flow<'scope>, Error> {
    let own = HandlerIndex::of(w, prepared.records.get());
    prepared.handlers[st.f().insn].set(own);
    let handler = own.handler();
    #[cfg(tail_calls)]
    tail!(handler(exe, a, st, loaded, prepared, w, budget, generation, insns));
    #[cfg(not(tail_calls))]
    handler(exe, a, st, loaded, prepared, w, budget, generation, insns)
}
}

threaded! {
/// An instruction the interpreter does not run: an invalid code, or an operation only compiled code has.
#[cold]
fn unsupported['scope](_: &Executor<'_>, a: &mut Scope<'scope, '_>, _: &mut State<'scope>, _: &Loaded, _: &ExecutionData, w: Insn, _: &mut Budget<'_>, _: u64, _: &[Insn]) -> Result<Flow<'scope>, Error> {
    Err(match w.op() {
        Some(op) => a.throw(ErrorKind::Syntax, &alloc::format!("{} is not supported by the interpreter", op.spec().mnemonic())),
        None => a.throw(ErrorKind::Syntax, "an invalid instruction"),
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
            JumpIfNotGe JumpIfNotLtImm JumpIfNotLeImm JumpIfNotGtImm JumpIfNotGeImm JumpTable Return Debugger Unreachable Abort NewClosure NewObject
            NewObjectEmpty NewArray NewArrayEmpty NewRegExp GetTemplateObject NewMappedArguments NewUnmappedArguments NewRestParameter GetNamed
            SetNamed SetNamedSloppy DefineNamed GetNamedSuper GetKeyed SetKeyed SetKeyedSloppy DefineKeyed DefineInLiteral SetInArrayLiteral
            DefineInLiteralNamed DefineKeyedNamed DeleteStrict DeleteSloppy In InstanceOf LoadGlobal LoadGlobalTypeof StoreGlobal StoreGlobalSloppy
            LoadLookup LoadLookupTypeof StoreLookupStrict StoreLookupSloppy StoreLookupHoisting InitializeLookupThis DeleteLookup LoadModule
            StoreModule LoadContext StoreContext ContextUp NewFunctionContext NewBlockContext NewCatchContext NewWithContext ContextOf LoadNewTarget
            CheckHole CheckSuperCalled CheckSuperNotCalled CheckSuperConstructor TypeOf TestTypeOf TestNull TestUndefined TestUndetectable ToBoolean
            LogicalNot ToNumber ToNumeric ToString ToName ToObject JumpIfTrue JumpIfFalse JumpIfUndefined JumpIfNotUndefined JumpIfNull JumpIfNotNull
            JumpIfNullish JumpIfNotNullish JumpIfReceiver Call CallNamed CallGlobal CallSpread Construct ConstructSpread ConstructForward
            FindConstructor CallRuntime CallIntrinsic CallJsRuntime GetIterator ForInEnumerate ForInPrepare ForInNext JumpIfForInDone SuspendGenerator
            IteratorNext IteratorStart IteratorReturn ResumeGenerator GeneratorSwitch Throw ReThrow SwapPendingMessage
        }
    };
}

macro_rules! handling {
    ($($op:ident)*) => {{
        let mut all = [unsupported as Handler; 2 * CODES + 2];
        $(
            all[Op::$op.code() as usize] = handler::<{ Op::$op.code() }, false>;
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
